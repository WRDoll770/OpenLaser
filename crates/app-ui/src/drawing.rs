//! Canvas for drawing shapes by hand.

use core_model::{Color, Point, Shape, StrokeSmoothing};
use eframe::egui::{Color32, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};

struct DrawnStroke {
    /// Kept as drawn, so that smoothing can still be changed afterwards.
    raw: Vec<Point>,
    color: Color,
}

pub struct Drawing {
    pub name: String,
    pub color: [f32; 3],
    /// Shown on the lasers while drawing.
    pub live: bool,
    smoothing: StrokeSmoothing,
    strokes: Vec<DrawnStroke>,
    current: Vec<Point>,
}

impl Drawing {
    pub fn new(name: String) -> Self {
        Self {
            name,
            color: [0.1, 1.0, 0.2],
            live: false,
            smoothing: StrokeSmoothing::default(),
            strokes: Vec::new(),
            current: Vec::new(),
        }
    }

    pub fn smoothing(&self) -> StrokeSmoothing {
        self.smoothing
    }

    pub fn set_smoothing(&mut self, smoothing: StrokeSmoothing) {
        self.smoothing = smoothing;
    }

    pub fn is_empty(&self) -> bool {
        self.strokes.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.strokes.len() >= Shape::MAX_PATHS
    }

    pub fn undo_stroke(&mut self) {
        self.strokes.pop();
    }

    pub fn clear(&mut self) {
        self.strokes.clear();
    }

    /// The finished strokes as a shape, `None` while there are none.
    pub fn shape(&self) -> Option<Shape> {
        let paths: Vec<_> = self
            .strokes
            .iter()
            .filter_map(|s| self.smoothing.apply(&s.raw, s.color))
            .collect();
        (!paths.is_empty()).then(|| Shape::new(self.name.trim(), paths))
    }

    /// Returns true when a stroke was finished.
    pub fn canvas(&mut self, ui: &mut Ui) -> bool {
        let side = ui.available_width().min(ui.available_height()).max(200.0);
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click_and_drag());
        let to_field = |p: Pos2| {
            let v = (p - rect.center()) / (side / 2.0);
            Point::new(v.x.clamp(-1.0, 1.0), (-v.y).clamp(-1.0, 1.0))
        };
        let mut finished = false;
        if !self.is_full() {
            if response.drag_started() {
                // The drag is only recognised after a few pixels.
                self.current.clear();
                self.current
                    .extend(ui.input(|i| i.pointer.press_origin()).map(to_field));
            }
            if response.dragged() {
                self.current
                    .extend(response.interact_pointer_pos().map(to_field));
            }
            if response.clicked() {
                self.current = response
                    .interact_pointer_pos()
                    .map(to_field)
                    .into_iter()
                    .collect();
            }
            if (response.drag_stopped() || response.clicked()) && !self.current.is_empty() {
                let [r, g, b] = self.color;
                self.strokes.push(DrawnStroke {
                    raw: std::mem::take(&mut self.current),
                    color: Color::new(r, g, b),
                });
                finished = true;
            }
        }
        self.paint(ui.painter(), rect);
        finished
    }

    fn paint(&self, painter: &Painter, rect: Rect) {
        let painter = painter.with_clip_rect(rect);
        painter.rect_filled(rect, 4.0, Color32::BLACK);
        let faint = Stroke::new(1.0, Color32::from_gray(35));
        painter.line_segment([rect.center_top(), rect.center_bottom()], faint);
        painter.line_segment([rect.left_center(), rect.right_center()], faint);
        let place = |p: &Point| {
            rect.center() + Vec2::new(p.x * rect.width() / 2.0, -p.y * rect.height() / 2.0)
        };
        for stroke in &self.strokes {
            if let Some(path) = self.smoothing.apply(&stroke.raw, stroke.color) {
                crate::preview::draw_path(&painter, &path, 2.0, place);
            }
        }
        let raw: Vec<_> = self.current.iter().map(place).collect();
        painter.line(raw, Stroke::new(1.5, Color32::from_gray(200)));
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0, Color32::from_gray(90)),
            StrokeKind::Inside,
        );
    }
}
