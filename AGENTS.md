# Notes for agents

## Workarounds to remove once upstream fixes land

When you upgrade `eframe` / `egui` / `egui-winit`, check each item below. If the upstream fix
is in, delete the workaround, its test and its entry here.

### macOS: eframe keeps a restored window "minimized" (eframe 0.37.0, still in 0.38.1)

**Symptom without the workaround:** on macOS, after the minimize button in eleven's own title
bar and a restore from the Dock, the window stays frozen and ignores clicks while playback
carries on. The native title bar's minimize button is not affected: it never sets the flag.

**Cause:**
- `ViewportCommand::Minimized(true)` sets `ViewportInfo::minimized = Some(true)` (egui-winit,
  `process_viewport_command`).
- On macOS, `egui_winit::update_viewport_info` reads the real minimized state only when the
  window is created. It skips it at runtime because of a deadlock
  ([egui#3494](https://github.com/emilk/egui/issues/3494)), so nothing ever clears the flag.
- eframe (0.37 and 0.38) runs only `App::logic`, with no UI pass and no input, for viewports
  whose `ViewportInfo::visible()` is false. That check includes `minimized`
  (`run_ui_and_paint` in `eframe/src/native/glow_integration.rs`).

**Upstream:** reported as [egui#8246](https://github.com/emilk/egui/issues/8246).
[egui PR #9336](https://github.com/emilk/egui/pull/9336) (open on 2026-12-20) fixes it in
eframe: an `on_window_occluded` helper resets `minimized` to `Some(false)` when winit reports
`WindowEvent::Occluded(false)`. Once an eframe release includes that PR, the fix has landed.

**Workaround:** `ElevenApp::clear_stale_minimized` in `crates/app/src/ui/mod.rs`, called from
`tick`, with `UiState::minimized_lost_focus` set by `Action::Minimize`. After eleven
minimizes the window, it waits for the window to lose focus and regain it (restored), then
sends `ViewportCommand::Minimized(false)` to clear the stale flag. Test:
`restoring_a_minimized_window_brings_the_ui_back` in `crates/app/tests/ui.rs`.

**How to tell whether a new release fixes it:**
1. Check whether PR #9336 is merged and in the release. Otherwise read the new source: does
   eframe's `WindowEvent::Occluded` handling reset `minimized`, does `egui-winit`'s
   `update_viewport_info` refresh `viewport_info.minimized` on macOS at runtime, or does winit
   report minimize/restore some other way that updates the flag?
2. Read the new eframe `run_ui_and_paint`: does it still skip the UI when
   `info.visible()` is false because of `minimized`?
3. Search the egui changelog and issues for "minimized" together with "macOS".
4. Confirm on a Mac: comment out the `clear_stale_minimized` call, run the app, click the
   minimize button in eleven's title bar, restore the window from the Dock, and check that it
   redraws and responds to clicks.

If the fix has landed, remove `clear_stale_minimized`, the `minimized_lost_focus` field, the
extra line in the `Action::Minimize` arm, the test above, and this section.

### Moving the window leaves the mouse button "held" (egui 0.38.1)

**Symptom without the workaround:** after the window is moved by its title bar, tooltips and
hovering stop working until the next click, and that click may not do what it should. Seen on
X11 with Openbox; upstream reports also cover Wayland.

**Cause:** `ViewportCommand::StartDrag` hands the pointer to the window system, which keeps the
button release for itself. egui never gets it, so `PointerState` still has the button down and
the title bar still counts as dragged.

**Upstream:** [egui#7959](https://github.com/emilk/egui/issues/7959) (open on 2026-12-22).

**Workaround:** `drag_area` in `crates/app/src/ui/main_window.rs` calls `Context::stop_dragging`
and resets `InputState::pointer` right after sending `StartDrag`. Where the release does arrive,
it has no effect. Test: `hovering_works_after_moving_the_window` in `crates/app/tests/ui.rs`.

**How to tell whether a new release fixes it:** check whether #7959 is closed, then comment out
the two calls, run the app, move the window by its title bar and hover over the volume slider
without clicking. If the tooltip shows, remove the two calls, the test and this section. Keep
`drag_started_by(PointerButton::Primary)`: that is a separate fix.
