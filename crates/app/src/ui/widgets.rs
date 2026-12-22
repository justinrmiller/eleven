//! Interaction helpers for custom-painted controls, with accessibility labels so the UI is usable
//! with screen readers and testable with egui_kittest.

use egui::{Id, PointerButton, Rect, Response, Role, Sense, Ui, WidgetInfo, WidgetText};

/// A clickable region announced as a button called `label`.
pub fn button(ui: &Ui, id: Id, rect: Rect, label: &str) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    let label = label.to_owned();
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
    response
}

/// A two-state button announced with its `selected` state.
pub fn toggle(ui: &Ui, id: Id, rect: Rect, label: &str, on: bool) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    let label = label.to_owned();
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, on, &label));
    response
}

/// Whether the left button is held on this control, to draw it pressed. egui also reports the
/// other buttons as holding a control, but they don't click it.
#[must_use]
pub fn pressed(response: &Response) -> bool {
    response.is_pointer_button_down_on() && response.ctx.input(|i| i.pointer.primary_down())
}

/// Orientation of a [`slider`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Left (0) to right (1).
    Horizontal,
    /// Bottom (0) to top (1).
    Vertical,
}

/// Result of a slider interaction.
#[derive(Debug, Clone)]
pub struct SliderResponse {
    /// The underlying response.
    pub response: Response,
    /// The new normalised value while the left button is held, and on the frame it is released.
    pub value: Option<f32>,
    /// `true` on the frame the left button was released (commit seeks here). Escape ends a drag
    /// without a release.
    pub released: bool,
    /// The left button is held on the slider.
    pub pressed: bool,
}

impl SliderResponse {
    /// Shows `text` on hover and for as long as the slider is held: egui hides ordinary hover
    /// text during a drag, just when the value matters.
    pub fn value_tooltip(self, text: String) {
        if self.pressed {
            self.response.show_tooltip_text(text);
        } else {
            hover_text(self.response, text);
        }
    }
}

/// Shows `text` while the pointer rests on a widget.
///
/// Unlike [`Response::on_hover_text`], not once a dialog has opened over the widget: egui keeps
/// a tooltip up for as long as the pointer is within the widget's bounds, covered or not. Remove
/// once egui fixes this: see `AGENTS.md`.
pub fn hover_text(response: Response, text: impl Into<WidgetText>) -> Response {
    if response.hovered() {
        response.on_hover_text(text)
    } else {
        response
    }
}

/// A drag/click slider over `rect` with a knob of `knob` points along the axis.
///
/// `position` is the normalised value the knob is drawn at: a knob keeps its place under the
/// pointer when grabbed, while a press beside it brings its centre there. `display` is the value
/// announced to assistive technology.
#[allow(clippy::too_many_arguments)]
pub fn slider(
    ui: &Ui,
    id: Id,
    rect: Rect,
    label: &str,
    axis: Axis,
    knob: f32,
    position: f32,
    display: f64,
) -> SliderResponse {
    let response = ui.interact(rect, id, Sense::click_and_drag());
    let label = label.to_owned();
    response.widget_info(|| WidgetInfo::slider(true, display, &label));
    let pressed = pressed(&response);
    // `clicked` is only ever the left button.
    let released = response.drag_stopped_by(PointerButton::Primary) || response.clicked();
    let value = response
        .interact_pointer_pos()
        .filter(|_| pressed || released)
        .map(|pos| {
            // Distance of the pointer from the slider's zero end, and the knob centre's range.
            let along = match axis {
                Axis::Horizontal => pos.x - rect.left(),
                Axis::Vertical => rect.bottom() - pos.y,
            };
            let length = match axis {
                Axis::Horizontal => rect.width(),
                Axis::Vertical => rect.height(),
            };
            let travel = (length - knob).max(1.0);
            let grab_id = id.with("grab");
            if ui.input(|i| i.pointer.primary_pressed()) {
                let off_centre = along - (knob / 2.0 + position * travel);
                let on_knob = off_centre.abs() <= knob / 2.0;
                let grab = if on_knob { off_centre } else { 0.0 };
                ui.data_mut(|d| d.insert_temp(grab_id, grab));
            }
            let grab = ui.data(|d| d.get_temp::<f32>(grab_id)).unwrap_or(0.0);
            ((along - grab - knob / 2.0) / travel).clamp(0.0, 1.0)
        });
    SliderResponse {
        response,
        value,
        released,
        pressed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn buttons_and_toggles_are_labelled() {
        let mut clicks = 0;
        let mut harness = Harness::new_ui(|ui| {
            let r = Rect::from_min_size(pos2(10.0, 10.0), vec2(40.0, 20.0));
            if button(ui, Id::unique("b"), r, "Press me").clicked() {
                clicks += 1;
            }
            let r2 = Rect::from_min_size(pos2(60.0, 10.0), vec2(40.0, 20.0));
            toggle(ui, Id::unique("t"), r2, "Switch", true);
        });
        harness.get_by_label("Press me").click();
        harness.run();
        assert!(harness.query_by_label("Switch").is_some());
        drop(harness);
        assert_eq!(clicks, 1);
    }

    #[test]
    fn horizontal_slider_maps_pointer_to_value() {
        let mut got = None;
        let mut harness = Harness::new_ui(|ui| {
            let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(110.0, 10.0));
            let s = slider(
                ui,
                Id::unique("s"),
                r,
                "Level",
                Axis::Horizontal,
                10.0,
                0.0,
                0.0,
            );
            if let Some(v) = s.value {
                got = Some(v);
            }
        });
        harness.get_by_label("Level").click();
        harness.run();
        drop(harness);
        assert!((got.unwrap() - 0.5).abs() < 0.01, "{got:?}");
    }

    #[test]
    fn vertical_slider_is_bottom_up() {
        let mut got = None;
        let mut harness = Harness::new_ui(|ui| {
            let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(10.0, 50.0));
            let s = slider(
                ui,
                Id::unique("v"),
                r,
                "Gain",
                Axis::Vertical,
                10.0,
                0.0,
                0.0,
            );
            if let Some(v) = s.value {
                got = Some(v);
            }
        });
        harness.get_by_label("Gain").click();
        harness.run();
        drop(harness);
        assert!((got.unwrap() - 0.5).abs() < 0.01);
    }
}
