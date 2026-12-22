//! The equaliser section: on/off, presets, response graph, preamp and ten band sliders.

use egui::{Id, Pos2, ScrollArea, TextWrapMode, Ui};
use eleven_core::eq::{BAND_LABELS, BANDS, MAX_GAIN_DB};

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

/// The presets popup.
fn presets_menu(ui: &mut Ui, ctl: &mut Controller, st: &mut UiState) {
    // The window is 275 points wide and there is no limit on saved presets or the length of
    // names: scroll the lists and shorten long names to keep the whole menu in view.
    ui.set_width(MENU_WIDTH);
    ui.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
    let height = ui.ctx().content_rect().height();
    ui.label("Load preset");
    ScrollArea::vertical()
        .max_height((height - MENU_REST).max(48.0))
        .show(ui, |ui| {
            for preset in ctl.presets() {
                if ui.button(&preset.name).clicked() {
                    ctl.apply_preset(&preset);
                    ui.close();
                }
            }
        });
    ui.separator();
    if ui.button("Save preset...").clicked() {
        st.preset_name = Some(String::new());
        ui.close();
    }
    let user: Vec<String> = ctl
        .config()
        .eq_presets
        .iter()
        .map(|p| p.name.clone())
        .collect();
    if !user.is_empty() {
        ui.menu_button("Delete preset", |ui| {
            ui.set_width(MENU_WIDTH);
            ui.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
            ScrollArea::vertical()
                .max_height(height - 24.0)
                .show(ui, |ui| {
                    for name in user {
                        if ui.button(&name).clicked() {
                            ctl.delete_preset(&name);
                            ui.close();
                        }
                    }
                });
        });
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
    egui::Popup::menu(&presets).show(|ui| presets_menu(ui, ctl, st));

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
