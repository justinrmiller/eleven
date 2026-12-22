//! The equaliser section: on/off, presets, response graph, preamp and ten band sliders.

use egui::{Id, Popup, PopupCloseBehavior, Pos2, Response, ScrollArea, TextWrapMode, Ui};
use eleven_core::eq::{BAND_LABELS, BANDS, EqPreset, MAX_GAIN_DB};

use super::UiState;
use super::actions::Action;
use super::layout::eq as l;
use super::look::{Look, TitleButton, TitleKind, Toggle};
use super::main_window::drag_area;
use super::widgets::{self, Axis};
use crate::controller::Controller;

/// Width of the presets menu. Fixed, so that the menu opens in its final place.
const MENU_WIDTH: f32 = 200.0;
/// Height the presets menu needs besides its list of presets.
const MENU_REST: f32 = 145.0;
/// Knob height of the vertical sliders.
const KNOB: f32 = 11.0;

fn db_to_unit(db: f32) -> f32 {
    (db + MAX_GAIN_DB) / (2.0 * MAX_GAIN_DB)
}

fn unit_to_db(v: f32) -> f32 {
    // Snap to whole dB near zero so the "flat" position is easy to hit.
    let db = v * 2.0 * MAX_GAIN_DB - MAX_GAIN_DB;
    if db.abs() < 0.75 {
        0.0
    } else {
        (db * 2.0).round() / 2.0
    }
}

/// Accessible name of a band slider, e.g. `"1K Hz"`.
#[must_use]
pub fn band_label(i: usize) -> String {
    format!("{} Hz", BAND_LABELS[i])
}

/// A titled list of presets. Returns the one that was clicked.
fn preset_list<'a>(ui: &mut Ui, title: &str, presets: &'a [EqPreset]) -> Option<&'a EqPreset> {
    // There is no limit on saved presets: scroll the list to keep the whole menu in view.
    let height = ui.ctx().content_rect().height();
    ui.label(title);
    ScrollArea::vertical()
        .max_height((height - MENU_REST).max(48.0))
        .show(ui, |ui| {
            let mut clicked = None;
            for preset in presets {
                if ui.button(&preset.name).clicked() {
                    clicked = Some(preset);
                }
            }
            clicked
        })
        .inner
}

/// The menus of the Presets button.
fn presets_menus(button: &Response, ctl: &mut Controller, st: &mut UiState) {
    // The entries close the menu themselves, so that a click on the scroll bar doesn't.
    let menu = || Popup::menu(button).close_behavior(PopupCloseBehavior::CloseOnClickOutside);
    let load = menu().get_id();
    let delete = load.with("delete");
    menu().show(|ui| presets_menu(ui, ctl, st, delete));
    // Not a submenu: there is no room for one beside the menu, so it would cover it. This one
    // takes its place, as only one menu can be open.
    menu().id(delete).open_memory(None).show(|ui| {
        limit_width(ui);
        let user = ctl.config().eq_presets.clone();
        if let Some(preset) = preset_list(ui, "Delete preset", &user) {
            ctl.delete_preset(&preset.name);
            ui.close();
        }
        ui.separator();
        if ui.button("Back").clicked() {
            Popup::open_id(ui.ctx(), load);
        }
    });
}

/// Shortens long names of presets, to keep the menu in the window (275 points wide).
fn limit_width(ui: &mut Ui) {
    ui.set_width(MENU_WIDTH);
    ui.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
}

/// The contents of the presets menu. `delete` is the menu to delete presets.
fn presets_menu(ui: &mut Ui, ctl: &mut Controller, st: &mut UiState, delete: Id) {
    limit_width(ui);
    if let Some(preset) = preset_list(ui, "Load preset", &ctl.presets()) {
        ctl.apply_preset(preset);
        ui.close();
    }
    ui.separator();
    if ui.button("Save preset...").clicked() {
        st.preset_name = Some(String::new());
        ui.close();
    }
    if !ctl.config().eq_presets.is_empty() && ui.button("Delete preset...").clicked() {
        Popup::open_id(ui.ctx(), delete);
    }
    if let Some(name) = ctl.auto_preset_name()
        && ui
            .button(format!("Save auto-preset for \"{name}\""))
            .clicked()
    {
        ctl.save_auto_preset();
        ui.close();
    }
    if ui.button("Reset to flat").clicked() {
        ctl.reset_eq();
        ui.close();
    }
}

/// Draws and handles the equaliser section at `origin`.
pub fn show(
    ui: &mut Ui,
    ctl: &mut Controller,
    st: &mut UiState,
    look: &dyn Look,
    origin: Pos2,
) -> Vec<Action> {
    let mut actions = Vec::new();
    let painter = ui.painter().clone();
    look.eq_background(&painter, origin);
    look.title_bar(&painter, l::title_bar(origin), TitleKind::Equalizer, true);
    drag_area(ui, Id::unique("eq_title"), l::title_bar(origin));
    let close = widgets::button(
        ui,
        Id::unique("eq_close"),
        l::close(origin),
        "Close equalizer",
    );
    look.title_button(
        &painter,
        l::close(origin),
        TitleButton::Close,
        widgets::pressed(&close),
    );
    if close.clicked() {
        actions.push(Action::ToggleEqualizer);
    }

    let enabled = ctl.config().equalizer.enabled;
    let on = widgets::toggle(
        ui,
        Id::unique("eq_on"),
        l::on(origin),
        "Equalizer on",
        enabled,
    );
    look.toggle(
        &painter,
        l::on(origin),
        Toggle::EqOn,
        enabled,
        widgets::pressed(&on),
    );
    if on.clicked() {
        ctl.set_eq_enabled(!enabled);
    }

    let auto = ctl.config().eq_auto;
    let auto_resp = widgets::toggle(
        ui,
        Id::unique("eq_auto"),
        l::auto(origin),
        "Equalizer auto",
        auto,
    );
    look.toggle(
        &painter,
        l::auto(origin),
        Toggle::EqAuto,
        auto,
        widgets::pressed(&auto_resp),
    );
    let hint = "AUTO: load the preset saved for each track (Presets > Save auto-preset)";
    if widgets::hover_text(auto_resp, hint).clicked() {
        ctl.set_eq_auto(!auto);
    }

    look.eq_graph(&painter, l::graph(origin), &ctl.config().equalizer);

    let presets = widgets::button(ui, Id::unique("eq_presets"), l::presets(origin), "Presets");
    look.text_button(
        &painter,
        l::presets(origin),
        "PRESETS",
        widgets::pressed(&presets),
    );
    presets_menus(&presets, ctl, st);

    // Preamp.
    let pre = ctl.config().equalizer.preamp_db;
    let s = widgets::slider(
        ui,
        Id::unique("preamp"),
        l::preamp(origin),
        "Preamp",
        Axis::Vertical,
        KNOB,
        db_to_unit(pre),
        f64::from(pre),
    );
    if let Some(v) = s.value {
        ctl.set_preamp(unit_to_db(v));
    }
    if s.response.double_clicked() {
        ctl.set_preamp(0.0);
    }
    let pressed = s.pressed;
    s.value_tooltip(format!(
        "Preamp {:+.1} dB",
        ctl.config().equalizer.preamp_db
    ));
    look.eq_slider(
        &painter,
        l::preamp(origin),
        ctl.config().equalizer.preamp_db,
        pressed,
    );

    // Bands.
    for i in 0..BANDS {
        let rect = l::band(origin, i);
        let db = ctl.config().equalizer.bands_db[i];
        let label = band_label(i);
        let s = widgets::slider(
            ui,
            Id::unique(("band", i)),
            rect,
            &label,
            Axis::Vertical,
            KNOB,
            db_to_unit(db),
            f64::from(db),
        );
        if let Some(v) = s.value {
            ctl.set_eq_band(i, unit_to_db(v));
        }
        if s.response.double_clicked() {
            ctl.set_eq_band(i, 0.0);
        }
        let pressed = s.pressed;
        let db = ctl.config().equalizer.bands_db[i];
        s.value_tooltip(format!("{label}: {db:+.1} dB (double-click to reset)"));
        look.eq_slider(&painter, rect, db, pressed);
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_db_mapping() {
        assert!((unit_to_db(1.0) - 12.0).abs() < f32::EPSILON);
        assert!((unit_to_db(0.0) + 12.0).abs() < f32::EPSILON);
        assert!(unit_to_db(0.51).abs() < f32::EPSILON, "snaps to flat");
        assert!((unit_to_db(0.75) - 6.0).abs() < f32::EPSILON);
        assert!((db_to_unit(0.0) - 0.5).abs() < f32::EPSILON);
        assert_eq!(band_label(4), "1K Hz");
    }
}
