//! Pictures of the venue for AI assistants, so that they can compare what they
//! have built with a photo. Sends nothing to the lasers.

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use core_model::{InterfaceId, PlacedLaser, RoomZone};
use eframe::egui::{Rect, Vec2};
use laser_engine::{LaserPoint, still_frame};
use mcp_server::{PICTURE, Picture, View};
use serde_json::{Value, json};

use crate::raster;
use crate::session::Session;
use crate::space::{Lens, VIEWS, Venue};

impl Session {
    /// Answers by itself, as soon as the picture is drawn.
    pub(crate) fn draw_scene(&self, order: Picture, answer: Sender<Result<Value, String>>) {
        let project = self.project();
        let mut lasers: Vec<_> = project.lasers.values().cloned().collect();
        lasers.sort_by_cached_key(|l| (l.name.to_lowercase(), l.id));
        let mut frames: BTreeMap<InterfaceId, Vec<LaserPoint>> = BTreeMap::new();
        let used: std::collections::BTreeSet<_> =
            lasers.iter().filter_map(|l| l.interface).collect();
        for id in used {
            let Some(config) = project.interfaces.get(&id) else {
                continue;
            };
            let points = match &order.looks {
                None => self.control().rig.engine.preview(id).to_vec(),
                Some(looks) => {
                    let here = |ids: &Option<Vec<_>>| ids.as_ref().is_none_or(|i| i.contains(&id));
                    let looks = looks.iter().filter(|l| here(&l.interface_ids));
                    let shapes = looks.filter_map(|look| {
                        Some((project.shapes.get(&look.shape_id)?, &look.effects))
                    });
                    still_frame(
                        config,
                        &project.blocked_area(id),
                        &shapes.collect::<Vec<_>>(),
                        order.beat,
                    )
                }
            };
            frames.insert(id, points);
        }
        let zones: Vec<_> = project.room_zones.values().cloned().collect();
        std::thread::spawn(move || {
            // It may have given up waiting.
            let _ = answer.send(draw(&order, &lasers, &frames, &zones));
        });
    }
}

fn draw(
    order: &Picture,
    lasers: &[PlacedLaser],
    frames: &BTreeMap<InterfaceId, Vec<LaserPoint>>,
    zones: &[RoomZone],
) -> Result<Value, String> {
    let size = Vec2::new(order.width as f32, order.height as f32);
    let rect = Rect::from_min_size(Default::default(), size);
    let lens = match &order.camera {
        Some(camera) => Lens::looking(
            camera.position.into(),
            camera.look_at.into(),
            camera.field_of_view,
            rect,
        ),
        None => {
            let index = match order.view {
                View::Angled => 0,
                View::Audience => 1,
                View::Side => 2,
                View::Top => 3,
                View::Sky => 4,
            };
            VIEWS[index].1.lens(rect)
        }
    };
    let venue = Venue {
        lasers,
        frames,
        dimmed: false,
        zones,
        labels: order.labels,
    };
    let pixels = raster::paint(order.width, order.height, |painter| {
        if order.labels {
            venue.draw_floor(painter, &lens);
            venue.draw_zones(painter, &lens, |_| false);
        }
        venue.draw_light(painter, &lens);
        if order.labels {
            venue.draw_housings(painter, &lens, |_| false);
        }
    });
    let png = png(order.width, order.height, &pixels).map_err(|e| e.to_string())?;
    let line = |laser: &PlacedLaser| {
        let place = lens.point(laser.position.into());
        let place = place.filter(|p| rect.contains(*p));
        let frame = laser.interface.and_then(|id| frames.get(&id));
        json!({
            "id": laser.id,
            "name": laser.name,
            "pixel": place.map(|p| json!({"x": p.x.round(), "y": p.y.round()})),
            "lit": frame.is_some_and(|f| f.iter().any(|p| p.color.is_lit())),
        })
    };
    Ok(json!({
        PICTURE: BASE64_STANDARD.encode(png),
        "width": order.width,
        "height": order.height,
        // Null as pixel: outside of the picture.
        "lasers": lasers.iter().map(line).collect::<Vec<_>>(),
    }))
}

fn png(width: u32, height: u32, pixels: &[u8]) -> Result<Vec<u8>, png::EncodingError> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(pixels)?;
    writer.finish()?;
    Ok(file)
}
