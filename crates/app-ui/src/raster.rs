//! Draws egui shapes into a picture without a graphics card or a window, so that
//! it also works while the app is minimised.

use std::collections::HashMap;

use eframe::egui::epaint::{ColorImage, ImageData, Mesh, Primitive, Vertex};
use eframe::egui::{Color32, Context, LayerId, Painter, RawInput, Rect, TextureId, Vec2};

/// Red, green, blue. Colours are mixed the way egui does it on the screen.
type Pixel = [f32; 3];

/// What `draw` paints on black, as rows of red, green and blue.
pub fn paint(width: u32, height: u32, draw: impl Fn(&Painter)) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let size = Vec2::new(width as f32, height as f32);
    let screen = Rect::from_min_size(Default::default(), size);
    let context = Context::default();
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };
    let output = context.run_ui(input, |ui| {
        draw(&ui.ctx().layer_painter(LayerId::background()));
    });
    let mut textures: HashMap<TextureId, ColorImage> = HashMap::new();
    let mut changes = output.textures_delta;
    for (id, deltas) in &changes.set {
        for delta in deltas {
            let ImageData::Color(image) = &delta.image;
            match (delta.pos, textures.get_mut(id)) {
                (Some([left, top]), Some(whole)) => {
                    let ([w, h], row) = (image.resolution(), whole.width());
                    for y in 0..h {
                        let to = (top + y) * row + left;
                        let from = &image.pixels()[y * w..][..w];
                        whole.pixels_mut()[to..to + w].copy_from_slice(from);
                    }
                }
                _ => {
                    textures.insert(*id, ColorImage::clone(image));
                }
            }
        }
    }
    // Everything has been dealt with.
    changes.clear();
    let primitives = context.tessellate(output.shapes, 1.0);
    let mut pixels: Vec<Pixel> = vec![[0.0; 3]; w * h];
    // Each thread has its own rows, so none has to wait for another.
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let rows = h.div_ceil(threads.min(8));
    std::thread::scope(|scope| {
        for (i, band) in pixels.chunks_mut(rows * w).enumerate() {
            let (primitives, textures) = (&primitives, &textures);
            scope.spawn(move || {
                let mut band = Band {
                    top: i * rows,
                    width: w,
                    pixels: band,
                };
                for primitive in primitives {
                    if let Primitive::Mesh(mesh) = &primitive.primitive
                        && let Some(texture) = textures.get(&mesh.texture_id)
                    {
                        band.add(mesh, texture, primitive.clip_rect);
                    }
                }
            });
        }
    });
    let byte = |v: f32| (v * 255.0).round() as u8;
    pixels.into_iter().flatten().map(byte).collect()
}

/// Some rows of the picture.
struct Band<'a> {
    top: usize,
    width: usize,
    pixels: &'a mut [Pixel],
}

impl Band<'_> {
    fn add(&mut self, mesh: &Mesh, texture: &ColorImage, clip: Rect) {
        for corners in mesh.indices.as_chunks::<3>().0 {
            let corner = |i: usize| mesh.vertices[corners[i] as usize];
            self.triangle([corner(0), corner(1), corner(2)], texture, clip);
        }
    }

    /// Covers all pixels whose middle is inside. Triangles that share an edge
    /// never both cover a pixel, which would show as a bright line.
    fn triangle(&mut self, corners: [Vertex; 3], texture: &ColorImage, clip: Rect) {
        let [a, b, c] = corners;
        if !corners.iter().all(|v| v.pos.is_finite()) {
            return;
        }
        // Twice the area.
        let area = (b.pos - a.pos).rot90().dot(c.pos - a.pos);
        if area == 0.0 {
            return;
        }
        let ys = corners.map(|v| v.pos.y);
        let (lowest, highest) = (
            ys.into_iter().fold(f32::INFINITY, f32::min).max(clip.min.y),
            ys.into_iter()
                .fold(f32::NEG_INFINITY, f32::max)
                .min(clip.max.y),
        );
        // The first pixel whose middle is not before `v`.
        let first = |v: f32, end: usize| (v - 0.5).ceil().clamp(0.0, end as f32) as usize;
        let bottom = self.top + self.pixels.len() / self.width;
        let one_color = a.color == b.color && b.color == c.color;
        let one_place = a.uv == b.uv && b.uv == c.uv;
        for y in first(lowest, bottom).max(self.top)..first(highest, bottom) {
            let middle = y as f32 + 0.5;
            let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
            for (from, to) in [(a, b), (b, c), (c, a)] {
                // From top to bottom, so that neighbours get exactly the same.
                let (from, to) = if from.pos.y <= to.pos.y {
                    (from.pos, to.pos)
                } else {
                    (to.pos, from.pos)
                };
                if from.y <= middle && middle < to.y {
                    let x = from.x + (to.x - from.x) * ((middle - from.y) / (to.y - from.y));
                    (left, right) = (left.min(x), right.max(x));
                }
            }
            if left >= right {
                continue;
            }
            let from = first(left.max(clip.min.x), self.width);
            let to = first(right.min(clip.max.x), self.width);
            let row = (y - self.top) * self.width;
            for x in from..to {
                let p = eframe::egui::pos2(x as f32 + 0.5, middle);
                let part_b = (p - a.pos).rot90().dot(c.pos - a.pos) / area;
                let part_c = (b.pos - a.pos).rot90().dot(p - a.pos) / area;
                let parts = [1.0 - part_b - part_c, part_b, part_c];
                let color = if one_color {
                    parts_of(a.color)
                } else {
                    mix([a, b, c].map(|v| parts_of(v.color)), parts)
                };
                let uv = if one_place {
                    a.uv.to_vec2()
                } else {
                    a.uv.to_vec2() * parts[0]
                        + b.uv.to_vec2() * parts[1]
                        + c.uv.to_vec2() * parts[2]
                };
                let texel = texel(texture, uv);
                let source: [f32; 4] = std::array::from_fn(|i| color[i] * texel[i]);
                let pixel = &mut self.pixels[row + x];
                for (old, new) in pixel.iter_mut().zip(source) {
                    *old = (*old * (1.0 - source[3]) + new).clamp(0.0, 1.0);
                }
            }
        }
    }
}

fn parts_of(color: Color32) -> [f32; 4] {
    color.to_array().map(|v| f32::from(v) / 255.0)
}

fn mix(colors: [[f32; 4]; 3], parts: [f32; 3]) -> [f32; 4] {
    std::array::from_fn(|i| {
        let [a, b, c] = colors.map(|color| color[i]);
        a * parts[0] + b * parts[1] + c * parts[2]
    })
}

/// Text is drawn at its own size, so the nearest texel is the right one.
fn texel(texture: &ColorImage, uv: Vec2) -> [f32; 4] {
    let [w, h] = texture.resolution();
    let at = |v: f32, size: usize| ((v * size as f32).max(0.0) as usize).min(size - 1);
    parts_of(texture.pixels()[at(uv.y, h) * w + at(uv.x, w)])
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Align2, FontId, Shape, Stroke, pos2};

    use super::*;

    fn at(picture: &[u8], x: usize, y: usize) -> [u8; 3] {
        let i = (y * 100 + x) * 3;
        [picture[i], picture[i + 1], picture[i + 2]]
    }

    #[test]
    fn shapes_and_text_are_painted_in_place() {
        let picture = paint(100, 60, |painter| {
            let red = Rect::from_min_max(pos2(10.0, 10.0), pos2(30.0, 50.0));
            painter.rect_filled(red, 0.0, Color32::RED);
            painter.line_segment(
                [pos2(50.0, 0.0), pos2(50.0, 60.0)],
                Stroke::new(4.0, Color32::GREEN),
            );
            let font = FontId::proportional(20.0);
            let place = pos2(80.0, 30.0);
            painter.text(place, Align2::CENTER_CENTER, "MM", font, Color32::BLUE);
        });
        assert_eq!(picture.len(), 100 * 60 * 3);
        assert_eq!(at(&picture, 20, 30), [255, 0, 0]);
        assert_eq!(at(&picture, 40, 30), [0, 0, 0]);
        assert_eq!(at(&picture, 50, 30), [0, 255, 0]);
        let blue = (60..100).flat_map(|x| (0..60).map(move |y| (x, y)));
        let blue = blue.filter(|(x, y)| at(&picture, *x, *y)[2] > 200).count();
        assert!((40..600).contains(&blue), "{blue} pixels of text");
    }

    #[test]
    fn neighbours_leave_no_gap_and_no_bright_seam() {
        let light = Color32::from_rgba_premultiplied(40, 40, 40, 0);
        let picture = paint(100, 60, |painter| {
            let mut mesh = Mesh::default();
            let middle = pos2(50.3, 30.7);
            mesh.colored_vertex(middle, light);
            for i in 0..=24 {
                let angle = std::f32::consts::TAU * i as f32 / 24.0;
                mesh.colored_vertex(middle + Vec2::angled(angle) * 25.0, light);
                if i > 0 {
                    mesh.add_triangle(0, i, i + 1);
                }
            }
            painter.add(Shape::mesh(mesh));
        });
        for (x, y) in (34..67).flat_map(|x| (15..47).map(move |y| (x, y))) {
            assert_eq!(at(&picture, x, y), [40; 3], "{x} {y}");
        }
    }
}
