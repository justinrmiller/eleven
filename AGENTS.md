# Notes for agents

## Workarounds to remove once upstream fixes land

These patches make up for bugs in the libraries. When you upgrade one of them, check its rows. If
the upstream fix is in, delete the workaround and see whether its test still passes; keep the test
if it checks what users see, then delete the entry here. All states are as of 2026-12-22.

When you add a workaround, add a row here, put "see `AGENTS.md`" in the comment at the code (so
that `grep -rn AGENTS.md crates scripts` finds every one), and write a test that fails without it.

Don't write issues or comments for symphonia: its `CONTRIBUTING.md` rules out AI for communications
and asks to disclose any use of AI. Give the user the facts instead.

| Library | Patch | Where | Upstream |
| --- | --- | --- | --- |
| eframe 0.38.1 | [Stale minimized flag on macOS](#macos-eframe-keeps-a-restored-window-minimized-eframe-0370-still-in-0381) | `ui/mod.rs`, `clear_stale_minimized` | Fix open: egui PR #9336 |
| egui 0.38.1 | [Mouse button held after moving the window](#moving-the-window-leaves-the-mouse-button-held-egui-0381) | `ui/main_window.rs`, `drag_area` | Open: egui#7959 |
| egui 0.38.1 | [Tooltips stay when a dialog covers them](#tooltips-stay-when-a-dialog-covers-them-egui-0381) | `ui/widgets.rs`, `hover_text` | Not reported |
| symphonia 0.6.1 | [Seeking in FLAC, MP4, ADPCM WAV and Matroska](#seeking-and-mp3-length-in-symphonia-061) | `decoder.rs`, `seek_to` | Per format, see the section |
| symphonia 0.6.1 | [MP3s cut short](#seeking-and-mp3-length-in-symphonia-061) | `decoder.rs`, `MpegLength` | Open: Symphonia#638 |
| symphonia 0.6.1, lofty 0.26 | [Crashes on damaged files](#crashes-on-damaged-files-symphonia-061-lofty-0260) | `decoder.rs`, `catch_crash`; `metadata.rs`, `scan` | Keep |
| souvlaki 0.9.3 | [Crash without D-Bus](#media-keys-crash-without-d-bus-souvlaki-093) | `media_keys.rs`, `session_bus_available` | Not looked up |
| dasp_sample 0.11 (via cpal) | [24-bit peaks wrap around](#24-bit-peaks-wrap-around-dasp_sample-0110) | `cpal_out.rs`, `to_device` | Not looked up |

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
the two calls, run the app, move the window by its title bar and hover over the balance slider
without clicking. If the tooltip shows, remove the two calls, the test and this section. Keep
`drag_started_by(PointerButton::Primary)`: that is a separate fix.

### Tooltips stay when a dialog covers them (egui 0.38.1)

**Symptom without the workaround:** a tooltip that is showing when a dialog opens over its control
stays on top of the dialog until the pointer leaves the control's area.

**Cause:** `Tooltip::should_show_tooltip` keeps an open tooltip for as long as the pointer is within
the widget's rectangle. It does not ask whether something else covers the widget, although
`Response::hovered` is already false. egui's main branch did the same on 2026-12-22 (74e4dac).

**Upstream:** not reported; a search of egui's issues and pull requests found nothing.

**Workaround:** `hover_text` in `crates/app/src/ui/widgets.rs` adds the tooltip only while the
control is hovered. Test: `tooltips_go_when_a_dialog_opens_over_them` in `crates/app/tests/ui.rs`.

**How to tell whether a new release fixes it:** make `hover_text` call `on_hover_text` always. If
the test passes, replace `hover_text` with `on_hover_text`.

### Seeking and MP3 length in symphonia (0.6.1)

The workarounds are in `crates/audio/src/decoder.rs`, the tests in `crates/audio/tests/decode.rs`
unless noted. Each one is independent of the others: remove the ones whose fix is in. Without the
FLAC, MP4, WAV and Matroska ones, `seek_to` needs only `format.seek`, and `path`, `peeked`,
`seek_format`, `reopen` and `read_up_to` can go.

| Without the workaround | Workaround | Upstream | Test |
| --- | --- | --- | --- |
| FLAC: after seeking back to the first packet of a short file, or to a point of a dense seek table, 0.1 s plays and then the old position goes on. | `seek_to` opens the file again before every FLAC seek. | [#564](https://github.com/pdeljanov/Symphonia/issues/564), fix in [PR #640](https://github.com/pdeljanov/Symphonia/pull/640) (both open) | `compressed_fixtures_seek_and_continue` |
| MP4/M4A: once the file has been read to its end (up to a second before it is heard), seeking ends in a decode error. | `seek_format` reads a packet to see where the seek landed; if that fails, `reopen` and seek again. | [PR #536](https://github.com/pdeljanov/Symphonia/pull/536) (open) | `compressed_fixtures_seek_and_continue` |
| WAV with ADPCM audio: every seek except to 0 lands about a thousand times too far, usually at the end of the track. | As above, then `read_up_to` when the second seek fails too. | Not reported | `adpcm_wavs_can_seek` |
| Matroska/WebM: seeks land in the wrong place in files whose cues have relative positions (ffmpeg writes those). | As above. | [#568](https://github.com/pdeljanov/Symphonia/issues/568), fix in [PR #662](https://github.com/pdeljanov/Symphonia/pull/662) (both open) | `compressed_fixtures_seek_and_continue` |
| Matroska/WebM: seeks land up to a packet (0.1 s) late when blocks have no duration. | None; `SEEK_SLACK_SECS` allows for it. | Not reported | |
| MP3: silence after the length in the header, or after a guessed length without one. Files made by joining MP3s lose all but the first part. | `MpegLength::keep_audio_past_the_end` | [#638](https://github.com/pdeljanov/Symphonia/issues/638) (open). Its fix, [PR #669](https://github.com/pdeljanov/Symphonia/pull/669), does not cover joined files. | `joined_mp3s_play_to_the_end`, and one in `decoder.rs` |

### Crashes on damaged files (symphonia 0.6.1, lofty 0.26.0)

**Symptom without the guards:** a panic in symphonia ends the audio thread, and nothing plays until
a restart. A panic in lofty ends a tag reader thread, and tags stop loading.

**Guards:** `catch_crash` and `Decoder::guarded` in `crates/audio/src/decoder.rs`, `scan` in
`crates/audio/src/metadata.rs`. Tests: `a_crash_while_opening_is_an_error` and
`a_decoder_that_crashed_fails_from_then_on` in `crates/audio/tests/decode.rs`,
`a_crashing_tag_parser_does_not_stop_the_scanner` in `metadata.rs`.

**Keep these** even when a known crash is fixed: they are for the next one. A known crash in 0.6.1 is
a damaged Vorbis header with a codeword length of 33 (fixed on symphonia's main branch by
[PR #589](https://github.com/pdeljanov/Symphonia/pull/589)).

### Media keys crash without D-Bus (souvlaki 0.9.3)

**Symptom without the workaround:** on Linux without a D-Bus session bus, souvlaki's thread panics
at startup (`run_service` is unwrapped in `src/platform/mpris/zbus.rs`) and `attach` still succeeds.

**Workaround:** `session_bus_available` in `crates/app/src/media_keys.rs` looks for the bus first.
No test: it depends on the session.

**How to tell whether a new release fixes it:** look for that `unwrap` in souvlaki's source. If
creating or attaching the controls returns an error instead, remove the check: `create` already
falls back to no media keys on an error.

### 24-bit peaks wrap around (dasp_sample 0.11.0)

**Symptom without the workaround:** on devices that take 24-bit samples, audio at or beyond full
scale comes out with the opposite sign, as loud pops.

**Cause:** the conversion from `f32` to `I24` and `U24` does not limit its input. The ones to 8, 16
and 32 bits do.

**Workaround:** `to_device` in `crates/audio/src/output/cpal_out.rs` limits every sample first.
Test: `peaks_beyond_full_scale_do_not_wrap_around` in the same file.

**How to tell whether a new release fixes it:** remove the `clamp` and run the test.
