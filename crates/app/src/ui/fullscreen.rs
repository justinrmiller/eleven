//! The full-screen visualizer: taking the window to full screen and back, and what it shows there.
//!
//! The player's own window goes full screen, rather than a second one opening on top of it. A
//! second window would be drawn as part of the player's, and a player that is covered may not be
//! drawn: on Wayland, compositors can stop asking a covered window for frames.

use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align2, Color32, Context, CursorIcon, Event, FontId, Id, Key, Modifiers, Painter, Rect, Sense,
    Ui, Vec2, ViewportCommand, WidgetInfo, vec2,
};

use super::actions::Action;
use super::look::Look;
use super::visualizers::{self, Scene, Visualizer};
use crate::controller::Controller;
use eleven_core::{FullScreenVis, PlaybackState};

/// How long the title and the pointer stay after the mouse moved or the title changed, in seconds.
pub const TITLE_SECS: f64 = 2.5;
/// How long the title takes to fade out after that.
const FADE_SECS: f64 = 0.5;
/// How long the window's size has to stay the same, after leaving full screen, before it is taken
/// to be the final one.
pub const SETTLE_SECS: f64 = 1.0;
/// How long the picture goes on moving after the sound has faded out, in seconds: until trails and
/// flames are gone.
pub const STILL_AFTER_SECS: f32 = 4.0;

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
    /// The visualizer on show.
    running: Option<(FullScreenVis, Box<dyn Visualizer>)>,
    /// For how long there has been no sound.
    quiet_secs: f32,
}

impl FullScreen {
    /// Whether the visualizer has the window, rather than the player.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.phase != Phase::Off
    }

    /// Whether the picture is moving, and needs drawing at the full rate.
    #[must_use]
    pub fn is_moving(&self) -> bool {
        self.is_active() && self.quiet_secs < STILL_AFTER_SECS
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
        self.quiet_secs = 0.0;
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
                    self.running = None;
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
        let (now, dt, moved) = ctx.input(|i| {
            let moved = |e: &Event| matches!(e, Event::PointerMoved(_) | Event::MouseMoved(_));
            (
                i.time,
                i.stable_dt.clamp(0.0, 0.1),
                i.events.iter().any(moved),
            )
        });
        let which = ctl.config().full_screen_vis;
        if self
            .running
            .as_ref()
            .is_none_or(|(shown, _)| *shown != which)
        {
            self.running = Some((which, visualizers::create(which)));
            self.woken_at = now;
            self.quiet_secs = 0.0;
        }
        if let (Some((_, visualizer)), Some(audio)) = (&mut self.running, ctl.full_vis()) {
            let silent = ctl.state() != PlaybackState::Playing && audio.is_silent();
            self.quiet_secs = if silent { self.quiet_secs + dt } else { 0.0 };
            let still = self.quiet_secs >= STILL_AFTER_SECS;
            let scene = Scene {
                audio,
                colors: &colors,
                dt: if still { 0.0 } else { dt },
            };
            visualizer.draw(painter, screen, &scene);
        }

        let title = ctl.title_text();
        if moved || title != self.title {
            self.woken_at = now;
            self.title = title;
        }
        let opacity = self.title_opacity(now);
        if opacity > 0.0 {
            draw_title(painter, screen, &self.title, which, opacity);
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
            | Action::ShowVisualizer(_)
            | Action::NextVisualizer
            | Action::PreviousVisualizer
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
pub fn shortcut(key: Key, modifiers: Modifiers) -> Option<Action> {
    if key == Key::Space && modifiers == Modifiers::SHIFT {
        return Some(Action::PreviousVisualizer);
    }
    if modifiers.any() {
        return None;
    }
    let number = match key {
        Key::Escape => return Some(Action::ToggleFullScreen),
        Key::Space => return Some(Action::NextVisualizer),
        Key::Num1 => 0,
        Key::Num2 => 1,
        Key::Num3 => 2,
        Key::Num4 => 3,
        Key::Num5 => 4,
        Key::Num6 => 5,
        Key::Num7 => 6,
        Key::Num8 => 7,
        Key::Num9 => 8,
        Key::Num0 => 9,
        _ => return None,
    };
    Some(Action::ShowVisualizer(FullScreenVis::ALL[number]))
}

/// The track's title, the visualizer's name and the keys, in the bottom left corner.
fn draw_title(painter: &Painter, screen: Rect, title: &str, which: FullScreenVis, opacity: f32) {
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
        format!(
            "{}   |   1-0, Space: change   |   F or Esc: back to the player",
            which.label()
        ),
        FontId::proportional(0.6 * size),
        Color32::from_gray(170).gamma_multiply(opacity),
    );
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
    }

    #[test]
    fn keys() {
        let plain = |key| shortcut(key, Modifiers::NONE);
        assert_eq!(plain(Key::Escape), Some(Action::ToggleFullScreen));
        assert_eq!(plain(Key::Space), Some(Action::NextVisualizer));
        assert_eq!(
            shortcut(Key::Space, Modifiers::SHIFT),
            Some(Action::PreviousVisualizer)
        );
        let show = Action::ShowVisualizer;
        assert_eq!(plain(Key::Num1), Some(show(FullScreenVis::Bars)));
        assert_eq!(plain(Key::Num0), Some(show(FullScreenVis::Warp)));
        assert_eq!(plain(Key::A), None);
        assert_eq!(shortcut(Key::Num1, Modifiers::ALT), None);
    }
}
