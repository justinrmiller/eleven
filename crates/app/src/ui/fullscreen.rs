//! The full-screen visualizer: taking the window to full screen and back, and what it shows there.
//!
//! The player's own window goes full screen, rather than a second one opening on top of it. A
//! second window would be drawn as part of the player's, and a player that is covered may not be
//! drawn: on Wayland, compositors can stop asking a covered window for frames.

use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align2, Color32, Context, CursorIcon, Event, FontId, Id, Key, Painter, Rect, Sense, Ui, Vec2,
    ViewportCommand, WidgetInfo, pos2, vec2,
};

use super::actions::Action;
use super::look::{Look, VisColors};
use crate::controller::Controller;

/// How long the title and the pointer stay after the mouse moved or the title changed, in seconds.
pub const TITLE_SECS: f64 = 2.5;
/// How long the title takes to fade out after that.
const FADE_SECS: f64 = 0.5;
/// How long the window's size has to stay the same, after leaving full screen, before it is taken
/// to be the final one.
pub const SETTLE_SECS: f64 = 1.0;
/// Rows of a bar, one for each colour of the palette.
const ROWS: usize = 16;

/// Where the window is between the player and full screen.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Phase {
    /// The player is showing.
    #[default]
    Off,
    /// Full screen, or on the way there: `confirmed` once the window system said so.
    On { confirmed: bool },
    /// On the way back. The window has had this size since then.
    Leaving { size: Vec2, since: f64 },
}

/// The state of the full-screen visualizer.
#[derive(Debug, Default)]
pub struct FullScreen {
    phase: Phase,
    /// The title last seen, and when it changed or the mouse moved.
    title: String,
    woken_at: f64,
}

impl FullScreen {
    /// Whether the visualizer has the window, rather than the player.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Off
    }

    /// Goes to full screen, or back. `player` is the size of the player.
    pub fn toggle(&mut self, ctx: &Context, player: Vec2) {
        if let Phase::On { .. } = self.phase {
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
            self.start_leaving(ctx);
            return;
        }
        for command in [
            // The window may have grown for the menu. It comes back at the size that it has now.
            ViewportCommand::InnerSize(player),
            // Some window managers refuse full screen to a window with a fixed size.
            ViewportCommand::Resizable(true),
            ViewportCommand::MinInnerSize(Vec2::ZERO),
            ViewportCommand::MaxInnerSize(Vec2::INFINITY),
            ViewportCommand::Fullscreen(true),
        ] {
            ctx.send_viewport_cmd(command);
        }
        self.phase = Phase::On { confirmed: false };
        self.woken_at = ctx.input(|i| i.time);
    }

    fn start_leaving(&mut self, ctx: &Context) {
        self.phase = Phase::Leaving {
            size: ctx.content_rect().size(),
            since: ctx.input(|i| i.time),
        };
    }

    /// Follows what the window system does; call it once per frame. Returns whether the
    /// visualizer still has the window. Once it doesn't, the player has to set the window's size.
    pub fn follow(&mut self, ctx: &Context, player: Vec2) -> bool {
        let reported = ctx.input(|i| i.viewport().fullscreen);
        match &mut self.phase {
            Phase::Off => {}
            Phase::On { confirmed } => match reported {
                Some(true) => *confirmed = true,
                // Not by us: with the window's green button on macOS, for example.
                Some(false) if *confirmed => self.start_leaving(ctx),
                _ => {}
            },
            Phase::Leaving { size, since } => {
                // The report alone is not enough. On macOS it says that full screen is over while
                // the window is still shrinking, and setting sizes then would get in the way.
                let (now, current) = (ctx.input(|i| i.time), ctx.content_rect().size());
                if (current - *size).length() > 0.5 {
                    (*size, *since) = (current, now);
                }
                let is_player = (current - player).abs().max_elem() < 1.0;
                if reported != Some(true) && (is_player || now - *since >= SETTLE_SECS) {
                    ctx.send_viewport_cmd(ViewportCommand::Resizable(false));
                    self.phase = Phase::Off;
                }
            }
        }
        self.is_active()
    }

    /// How visible the title is, `0.0..=1.0`.
    fn title_opacity(&self, now: f64) -> f32 {
        let fading = (now - self.woken_at - TITLE_SECS) / FADE_SECS;
        (1.0 - fading).clamp(0.0, 1.0) as f32
    }

    /// Draws the visualizer over the whole window, and handles the mouse.
    pub fn show(&mut self, ui: &Ui, ctl: &Controller, look: &dyn Look) -> Vec<Action> {
        let mut actions = Vec::new();
        let ctx = ui.ctx();
        let screen = ui.max_rect();
        let response = ui.interact(screen, Id::unique("full_screen"), Sense::click());
        response.widget_info(|| {
            WidgetInfo::labeled(egui::Role::Button, true, "Full-screen visualizer")
        });
        if response.double_clicked() && matches!(self.phase, Phase::On { .. }) {
            actions.push(Action::ToggleFullScreen);
        }

        let painter = ui.painter();
        let colors = look.vis_colors();
        painter.rect_filled(screen, 0.0, colors.background);
        let (levels, peaks) = ctl.spectrum();
        spectrum_bars(painter, screen, levels, peaks, &colors);

        let (now, moved) = ctx.input(|i| {
            let moved = |e: &Event| matches!(e, Event::PointerMoved(_) | Event::MouseMoved(_));
            (i.time, i.events.iter().any(moved))
        });
        let title = ctl.title_text();
        if moved || title != self.title {
            self.woken_at = now;
            self.title = title;
        }
        let opacity = self.title_opacity(now);
        if opacity > 0.0 {
            draw_title(painter, screen, &self.title, opacity);
        } else {
            ctx.set_cursor_icon(CursorIcon::None);
        }
        if opacity > 0.0 && opacity < 1.0 {
            ctx.request_repaint();
        }
        actions
    }
}

/// Whether an action works in full screen. The others need the player: they open a dialog, or
/// change something that can't be seen.
#[must_use]
pub fn allows(action: Action) -> bool {
    matches!(
        action,
        Action::ToggleFullScreen
            | Action::Previous
            | Action::Play
            | Action::Pause
            | Action::Stop
            | Action::Next
            | Action::SeekBack
            | Action::SeekForward
            | Action::VolumeUp
            | Action::VolumeDown
            | Action::ToggleShuffle
            | Action::ToggleRepeat
            | Action::Quit
    )
}

/// What a key does in full screen, on top of the shortcuts that [`allows`] lets through.
#[must_use]
pub fn shortcut(key: Key) -> Option<Action> {
    (key == Key::Escape).then_some(Action::ToggleFullScreen)
}

/// The track's title and how to leave, in the bottom left corner.
fn draw_title(painter: &Painter, screen: Rect, title: &str, opacity: f32) {
    let size = (screen.height() / 32.0).clamp(12.0, 40.0);
    let margin = size;
    let mut job = LayoutJob::simple_singleline(
        title.to_owned(),
        FontId::proportional(size),
        Color32::WHITE.gamma_multiply(opacity),
    );
    job.wrap = TextWrapping::truncate_at_width((screen.width() - 2.0 * margin).max(0.0));
    let title = painter.layout_job(job);
    let hint_at = screen.left_bottom() + vec2(margin, -margin);
    let title_at = hint_at - vec2(0.0, 0.9 * size + title.size().y);
    painter.galley(title_at, title, Color32::WHITE);
    painter.text(
        hint_at,
        Align2::LEFT_BOTTOM,
        "F or Esc: back to the player",
        FontId::proportional(0.6 * size),
        Color32::from_gray(170).gamma_multiply(opacity),
    );
}

/// Spectrum bars with peak markers, standing on their own reflection.
fn spectrum_bars(p: &Painter, screen: Rect, levels: &[f32], peaks: &[f32], colors: &VisColors) {
    let area = screen.shrink2(vec2(0.04 * screen.width(), 0.0));
    let floor = screen.top() + 0.72 * screen.height();
    let height = 0.62 * screen.height();
    let reflected = 0.35;
    let row_height = height / ROWS as f32;
    let step = area.width() / levels.len().max(1) as f32;
    let (width, lit_height) = (0.82 * step, 0.8 * row_height);
    for (i, (&level, &peak)) in levels.iter().zip(peaks).enumerate() {
        let x = area.left() + i as f32 * step + (step - width) / 2.0;
        // From `low` to `high` above the floor, and mirrored and squashed below it.
        let block = |low: f32, high: f32, color: Color32| {
            let above = Rect::from_min_max(pos2(x, floor - high), pos2(x + width, floor - low));
            p.rect_filled(above, 0.0, color);
            let fade = 0.3 * (1.0 - low / height).max(0.0);
            let below = Rect::from_min_max(
                pos2(x, floor + reflected * low),
                pos2(x + width, floor + reflected * high),
            );
            p.rect_filled(below, 0.0, color.gamma_multiply(fade));
        };
        let top = level.clamp(0.0, 1.0) * height;
        for (row, &color) in colors.bars.iter().enumerate() {
            let low = row as f32 * row_height;
            if low >= top {
                break;
            }
            block(low, top.min(low + lit_height), color);
        }
        if peak > 0.01 {
            let low = peak.min(1.0) * height;
            block(low, low + 0.2 * row_height, colors.peak);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_fades() {
        let state = FullScreen {
            woken_at: 10.0,
            ..FullScreen::default()
        };
        let opacity = |after: f64| state.title_opacity(10.0 + after);
        assert!((opacity(0.0) - 1.0).abs() < f32::EPSILON);
        assert!((opacity(TITLE_SECS) - 1.0).abs() < f32::EPSILON);
        assert!((opacity(TITLE_SECS + FADE_SECS / 2.0) - 0.5).abs() < 0.01);
        assert!(opacity(TITLE_SECS + FADE_SECS).abs() < f32::EPSILON);
    }

    #[test]
    fn only_what_makes_sense_without_the_player_works() {
        assert!(allows(Action::Pause) && allows(Action::Quit));
        assert!(allows(Action::ToggleFullScreen));
        assert!(!allows(Action::JumpToFile) && !allows(Action::RemoveSelected));
        assert!(!allows(Action::ToggleDoubleSize));
        assert_eq!(shortcut(Key::Escape), Some(Action::ToggleFullScreen));
        assert_eq!(shortcut(Key::A), None);
    }
}
