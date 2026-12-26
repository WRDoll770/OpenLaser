//! What screen readers and programs that operate the window learn about it.

use std::collections::HashMap;

use eframe::egui::accesskit::{NodeId, Rect};
use eframe::egui::{Context, FullOutput, Plugin};

/// egui tells the place of a control even if it is scrolled out of sight. Whoever
/// asks what lies under the mouse then gets that control instead of the visible one,
/// and a click meant for the timeline would show a shape. So a control only takes the
/// space where it can be seen.
pub struct OnlyVisible;

impl Plugin for OnlyVisible {
    fn debug_name(&self) -> &'static str {
        "only visible"
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut FullOutput) {
        let Some(update) = &mut output.platform_output.accesskit_update else {
            return;
        };
        let visible: HashMap<NodeId, _> = ctx.viewport(|viewport| {
            // This pass has just ended.
            let layers = viewport.prev_pass.widgets.layers();
            let widgets = layers.flat_map(|(_, widgets)| widgets);
            widgets
                .map(|w| (w.id.accesskit_id(), w.interact_rect))
                .collect()
        });
        for (id, node) in &mut update.nodes {
            if let Some(rect) = visible.get(id) {
                let (from, to) = (rect.min, rect.max.max(rect.min));
                node.set_bounds(Rect {
                    x0: from.x.into(),
                    y0: from.y.into(),
                    x1: to.x.into(),
                    y1: to.y.into(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core_model::{Command, Shape};
    use eframe::egui::Vec2;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;
    use crate::ui::App;
    use crate::ui::tests::harness;

    #[test]
    fn shapes_scrolled_out_of_sight_cannot_be_hit() {
        let mut h = harness();
        h.ctx.add_plugin(OnlyVisible);
        h.set_size(Vec2::new(1280.0, 800.0));
        let paths = h.state().session.project().shapes.values().next();
        let paths = paths.unwrap().paths.clone();
        let shapes: Vec<_> = (0..40)
            .map(|i| Shape::new(format!("A {i:02}"), paths.clone()))
            .collect();
        let ids: Vec<_> = shapes.iter().map(|s| s.id).collect();
        let put = shapes.into_iter().map(Command::PutShape).collect();
        h.state_mut().session.execute(Command::Batch(put));
        h.run_steps(3);
        let place = |h: &Harness<'_, App>, i: usize| h.get_by_label(&format!("A {i:02}")).rect();
        let first = place(&h, 0).center();
        let step = place(&h, 1).center() - first;
        let (mut seen, mut hidden) = (0, 0);
        for (i, id) in ids.into_iter().enumerate() {
            let is_seen = place(&h, i).is_positive();
            if is_seen {
                seen += 1;
            } else {
                hidden += 1;
            }
            // Neither can the mouse, where the list would go on under the timeline.
            let at = first + step * i as f32;
            h.drag_at(at);
            h.run_steps(1);
            h.drop_at(at);
            h.run_steps(2);
            assert_eq!(h.state().session.is_live(id), is_seen, "{i} {at:?}");
        }
        assert!(seen > 3 && hidden > 3, "{seen} {hidden}");
    }
}
