//! The full-screen visualizers. Each one draws the audio analysis in the colours of the look.
//!
//! [`shapes`] has the ones made of lines and polygons, [`pixels`] the ones that compute a small
//! picture, which is then stretched over the screen.

pub mod pixels;
pub mod shapes;

use egui::{Color32, Painter, Rect, Rgba};
use eleven_core::{FullScreenVis, VisAnalysis};

use super::look::VisColors;

/// What a visualizer draws.
#[derive(Debug, Clone, Copy)]
pub struct Scene<'a> {
    /// The audio.
    pub audio: &'a VisAnalysis,
    /// The colours of the look.
    pub colors: &'a VisColors,
    /// Seconds since the last frame, 0 to stand still.
    pub dt: f32,
}

/// A full-screen visualizer. The background is already filled when it draws.
pub trait Visualizer: std::fmt::Debug {
    /// Moves on by `scene.dt` and draws over `screen`.
    fn draw(&mut self, painter: &Painter, screen: Rect, scene: &Scene<'_>);
}

/// Creates a visualizer.
#[must_use]
pub fn create(which: FullScreenVis) -> Box<dyn Visualizer> {
    match which {
        FullScreenVis::Bars => Box::new(shapes::Bars),
        FullScreenVis::Oscilloscope => Box::new(shapes::Oscilloscope::default()),
        FullScreenVis::Radial => Box::new(shapes::Radial::default()),
        FullScreenVis::PhasePortrait => Box::new(shapes::PhasePortrait::default()),
        FullScreenVis::Starfield => Box::new(shapes::Starfield::default()),
        FullScreenVis::Ridges => Box::new(shapes::Ridges::default()),
        FullScreenVis::Swarm => Box::new(shapes::Swarm::default()),
        FullScreenVis::Fire => Box::new(pixels::Fire::default()),
        FullScreenVis::Tunnel => Box::new(pixels::Tunnel::default()),
        FullScreenVis::Warp => Box::new(pixels::Warp::default()),
    }
}

/// Counts out steps of a fixed length, so that a picture moves alike at any frame rate.
#[derive(Debug, Default)]
struct Steps {
    left: f32,
}

impl Steps {
    /// How many steps are due after `dt` seconds. A slow computer skips some rather than falling
    /// further behind.
    fn due(&mut self, dt: f32, per_second: f32) -> usize {
        self.left += dt * per_second;
        let due = self.left.floor();
        self.left -= due;
        (due as usize).min(4)
    }
}

/// The colour at `t` (`0.0..=1.0`) of a gradient through `stops`, which have rising positions.
fn gradient(stops: &[(f32, Color32)], t: f32) -> Color32 {
    let after = stops.partition_point(|&(at, _)| at < t);
    if after == 0 {
        return stops[0].1;
    }
    let Some(&(end, color)) = stops.get(after) else {
        return stops[stops.len() - 1].1;
    };
    let (start, before) = stops[after - 1];
    before.lerp_to_gamma(color, (t - start) / (end - start).max(f32::EPSILON))
}

/// The colour of a level: that of the bars at this height.
fn level_color(colors: &VisColors, level: f32) -> Color32 {
    let last = colors.bars.len() - 1;
    let place = level.clamp(0.0, 1.0) * last as f32;
    let low = (place as usize).min(last);
    colors.bars[low].lerp_to_gamma(colors.bars[(low + 1).min(last)], place.fract())
}

/// 256 colours from silence to full level: the background, the bars from bottom to top, and the
/// peak colour.
fn level_palette(colors: &VisColors) -> Vec<Color32> {
    let mut stops = vec![(0.0, colors.background)];
    for (i, &color) in colors.bars.iter().enumerate() {
        // The lowest levels stay dark.
        let at = 0.35 + 0.55 * i as f32 / 15.0;
        stops.push((at, color));
    }
    stops.push((1.0, colors.peak));
    palette(&stops)
}

fn palette(stops: &[(f32, Color32)]) -> Vec<Color32> {
    (0..=255_u8)
        .map(|i| gradient(stops, f32::from(i) / 255.0))
        .collect()
}

/// `color` as light that adds to what is below it.
fn glow(color: Color32, strength: f32) -> Color32 {
    let light = Rgba::from(color) * strength.max(0.0);
    let [r, g, b, _] = Color32::from(light).to_array();
    Color32::from_rgba_premultiplied(r, g, b, 0)
}

/// How far to go from one value towards another in `dt` seconds, at `rate` per second.
fn approach(rate: f32, dt: f32) -> f32 {
    1.0 - (-rate * dt).exp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::builtin::Builtin;
    use crate::ui::look::Look as _;
    use egui::{Context, Pos2, RawInput, Shape, Vec2, vec2};

    const SIZES: [Vec2; 5] = [
        vec2(1.0, 1.0),
        vec2(14.0, 300.0),
        vec2(275.0, 116.0),
        vec2(3840.0, 2160.0),
        vec2(1080.0, 1920.0),
    ];

    /// Something like music, `at` seconds in.
    fn music(audio: &mut VisAnalysis, at: f32) {
        let samples: Vec<f32> = (0..4_096)
            .map(|i| {
                let t = at + i as f32 / 44_100.0;
                let tone = |f: f32| (std::f32::consts::TAU * f * t).sin();
                let drum = (-8.0 * (t % 0.5)).exp() * tone(60.0);
                0.4 * drum + 0.2 * tone(330.0) + 0.1 * tone(2_500.0) + 0.05 * tone(9_000.0)
            })
            .collect();
        audio.update(&samples, 44_100, 1.0 / 60.0);
    }

    /// Draws a frame. Returns the number of vertices, after checking all of them.
    fn draw(ctx: &Context, vis: &mut dyn Visualizer, size: Vec2, scene: &Scene<'_>) -> usize {
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        let input = RawInput {
            screen_rect: Some(screen),
            ..RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| vis.draw(ui.painter(), screen, scene));
        output.textures_delta.clear();
        for shape in &output.shapes {
            let bounds = shape.shape.visual_bounding_rect();
            if !matches!(shape.shape, Shape::Noop) && bounds != Rect::NOTHING {
                assert!(bounds.is_finite(), "{bounds:?}");
            }
        }
        let meshes = ctx.tessellate(output.shapes, 1.0);
        meshes
            .iter()
            .map(|m| match &m.primitive {
                egui::epaint::Primitive::Mesh(mesh) => {
                    assert!(mesh.is_valid());
                    assert!(mesh.vertices.iter().all(|v| v.pos.is_finite()));
                    mesh.vertices.len()
                }
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn all_draw_music_and_silence_at_any_size() {
        let colors = Builtin.vis_colors();
        for which in FullScreenVis::ALL {
            let ctx = Context::default();
            println!("{which:?}");
            let mut vis = create(which);
            for size in SIZES {
                let mut audio = VisAnalysis::default();
                for frame in 0..12 {
                    // Long, short and no time between frames.
                    let dt = [1.0 / 60.0, 0.1, 0.0][frame % 3];
                    if frame > 2 {
                        music(&mut audio, frame as f32 / 10.0);
                    }
                    let scene = Scene {
                        audio: &audio,
                        colors: &colors,
                        dt,
                    };
                    let vertices = draw(&ctx, vis.as_mut(), size, &scene);
                    assert!(vertices < 120_000, "{which:?}: {vertices} vertices");
                    if size.x > 1000.0 && frame > 2 {
                        assert!(vertices > 0, "{which:?} draws nothing");
                    }
                }
            }
        }
    }

    /// Frame times: `cargo test --release -p eleven --lib drawing_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn drawing_time() {
        let colors = Builtin.vis_colors();
        for which in FullScreenVis::ALL {
            let ctx = Context::default();
            let mut vis = create(which);
            let mut audio = VisAnalysis::default();
            let (mut total, mut worst, mut vertices) = (0.0, 0.0_f64, 0);
            for frame in 0..240 {
                music(&mut audio, frame as f32 / 60.0);
                let scene = Scene {
                    audio: &audio,
                    colors: &colors,
                    dt: 1.0 / 60.0,
                };
                let start = std::time::Instant::now();
                vertices = draw(&ctx, vis.as_mut(), vec2(3840.0, 2160.0), &scene);
                let ms = start.elapsed().as_secs_f64() * 1e3;
                total += ms;
                worst = worst.max(ms);
            }
            let mean = total / 240.0;
            println!("{which:?}: mean {mean:.2} ms, worst {worst:.2} ms, {vertices} vertices");
        }
    }

    #[test]
    fn steps_do_not_depend_on_the_frame_rate() {
        let count = |fps: u16| {
            let mut steps = Steps::default();
            let dt = 1.0 / f32::from(fps);
            (0..fps).map(|_| steps.due(dt, 60.0)).sum::<usize>()
        };
        for fps in [30, 60, 144] {
            assert!((59..=60).contains(&count(fps)), "{fps}: {}", count(fps));
        }
        assert_eq!(Steps::default().due(5.0, 60.0), 4, "it does not catch up");
    }

    #[test]
    fn gradients_reach_their_ends() {
        let stops = [(0.2, Color32::BLACK), (0.8, Color32::WHITE)];
        assert_eq!(gradient(&stops, 0.0), Color32::BLACK);
        assert_eq!(gradient(&stops, 1.0), Color32::WHITE);
        let middle = gradient(&stops, 0.5);
        assert!((120..136).contains(&middle.r()), "{middle:?}");
        let colors = Builtin.vis_colors();
        let palette = level_palette(&colors);
        assert_eq!((palette[0], palette[255]), (colors.background, colors.peak));
        assert_eq!(level_color(&colors, 1.0), colors.bars[15]);
        assert_eq!(level_color(&colors, -1.0), colors.bars[0]);
    }
}
