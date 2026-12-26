//! Visualizers that compute a small picture, which is stretched over the screen. It is small to
//! be quick, and soft for it.

use std::f32::consts::TAU;
use std::fmt;

use egui::{Color32, ColorImage, Painter, Rect, TextureHandle, TextureOptions, pos2, vec2};
use eleven_core::vis::BANDS;

use super::{Scene, Visualizer, approach, level_palette, palette};

/// A texture that is drawn over the screen.
#[derive(Default)]
struct Canvas {
    texture: Option<TextureHandle>,
}

impl fmt::Debug for Canvas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let size = self.texture.as_ref().map(TextureHandle::resolution);
        f.debug_struct("Canvas").field("size", &size).finish()
    }
}

const WHOLE: Rect = Rect {
    min: pos2(0.0, 0.0),
    max: pos2(1.0, 1.0),
};

impl Canvas {
    fn draw(&mut self, p: &Painter, screen: Rect, size: [usize; 2], pixels: Vec<Color32>) {
        let image = ColorImage::new(size, pixels);
        let options = TextureOptions::LINEAR;
        let texture = match &mut self.texture {
            Some(texture) => {
                texture.set(image, options);
                texture
            }
            none => none.insert(p.ctx().load_texture("visualizer", image, options)),
        };
        p.image(texture.id(), screen, WHOLE, Color32::WHITE);
    }
}

/// The size of a picture of about `pixels` pixels in the shape of the screen.
fn picture_size(screen: Rect, pixels: f32) -> [usize; 2] {
    let shape = (screen.width() / screen.height().max(1.0)).clamp(0.25, 4.0);
    let width = (pixels * shape).sqrt().round();
    [width as usize, (width / shape).round() as usize]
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

/// The spectrum's history as colours: time from left to right, and frequency upwards.
#[derive(Debug, Default)]
pub struct Waterfall {
    canvas: Canvas,
    /// The columns go round: the next one replaces the oldest.
    next: usize,
    steps: Steps,
}

impl Waterfall {
    const COLUMNS: usize = 480;
    const PER_SECOND: f32 = 48.0;
}

impl Visualizer for Waterfall {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        let options = TextureOptions::LINEAR;
        let texture = self.canvas.texture.get_or_insert_with(|| {
            let empty = ColorImage::filled([Self::COLUMNS, BANDS], scene.colors.background);
            p.ctx().load_texture("waterfall", empty, options)
        });
        let due = self.steps.due(scene.dt, Self::PER_SECOND);
        if due > 0 {
            let palette = level_palette(scene.colors);
            let colors = scene.audio.levels().iter().rev();
            let column: Vec<Color32> = colors
                .map(|&l| palette[(l.powf(1.7) * 255.0) as usize])
                .collect();
            for _ in 0..due {
                let image = ColorImage::new([1, BANDS], column.clone());
                texture.set_partial([self.next, 0], image, options);
                self.next = (self.next + 1) % Self::COLUMNS;
            }
        }
        // The oldest columns, up to the end of the texture, and then the ones from its start.
        // Half a column off the edges, where the other side would shine through.
        let columns = Self::COLUMNS as f32;
        let width = screen.width() / (columns - 1.0);
        let left = screen.left() - self.steps.left * width;
        let split = columns - self.next as f32;
        for (from, to, first) in [(0.0, split, self.next as f32), (split, columns, 0.0)] {
            if to <= from {
                continue;
            }
            let at = Rect::from_min_max(
                pos2(left + from * width, screen.top()),
                pos2(left + to * width, screen.bottom()),
            );
            let uv = Rect::from_min_max(
                pos2((first + 0.5) / columns, 0.0),
                pos2((first + to - from - 0.5) / columns, 1.0),
            );
            p.image(texture.id(), at, uv, Color32::WHITE);
        }
    }
}

/// Flames that the spectrum feeds, in the way of old demos and DOOM: every pixel takes the heat
/// from below, a little cooler. Cool spots that rise with the flames split them into tongues.
#[derive(Debug, Default)]
pub struct Fire {
    canvas: Canvas,
    size: [usize; 2],
    /// Rows from top to bottom. The last one is the fuel.
    heat: Vec<f32>,
    /// How much each spot cools, `0.0..=1.0`: a smooth random picture that scrolls.
    cool: Vec<f32>,
    scrolled: usize,
    /// The fuel for each column, which follows the music without jumping.
    fuel: Vec<f32>,
    steps: Steps,
}

impl Fire {
    /// Random dots, blurred to spots, and spread over the whole range. It repeats at the edges.
    fn cool_spots([w, h]: [usize; 2]) -> Vec<f32> {
        let mut random = fastrand::Rng::with_seed(1993);
        let mut spots: Vec<f32> = (0..w * h).map(|_| random.f32()).collect();
        for _ in 0..14 {
            let from = spots.clone();
            for y in 0..h {
                for x in 0..w {
                    let at = |x: usize, y: usize| from[(y % h) * w + x % w];
                    let around = at(x + 1, y) + at(x + w - 1, y) + at(x, y + 1) + at(x, y + h - 1);
                    spots[y * w + x] = 0.2 * (at(x, y) + around);
                }
            }
        }
        let low = spots.iter().copied().fold(f32::MAX, f32::min);
        let high = spots.iter().copied().fold(f32::MIN, f32::max);
        let range = (high - low).max(f32::EPSILON);
        spots.iter().map(|s| (s - low) / range).collect()
    }

    fn step(&mut self, scene: &Scene<'_>) {
        let [w, h] = self.size;
        self.scrolled = (self.scrolled + 1) % (2 * h);
        for (x, fuel) in self.fuel.iter_mut().enumerate() {
            // The bass in the middle.
            let across = ((x as f32 + 0.5) / w as f32 * 2.0 - 1.0).abs();
            let wanted = 0.25 * scene.audio.beat() + 1.15 * scene.audio.level_at(across);
            *fuel += (wanted - *fuel) * if wanted > *fuel { 0.12 } else { 0.03 };
            for row in [h - 1, h - 2] {
                self.heat[row * w + x] = *fuel;
            }
        }
        // Full heat reaches most of the way up.
        let cooling = 1.0 / (0.75 * h as f32);
        for y in 0..h - 2 {
            // A little slower than the flames, or the same ones would always be cool.
            let cool = &self.cool[(y + self.scrolled / 2) % h * w..][..w];
            for (x, cool) in cool.iter().enumerate() {
                let below = (y + 1) * w;
                let sides =
                    self.heat[below + x.saturating_sub(1)] + self.heat[below + (x + 1).min(w - 1)];
                let middle = self.heat[below + x] + self.heat[below + w + x];
                let cooler = 0.25 * (sides + middle) - cooling * 5.0 * cool.powi(3);
                self.heat[y * w + x] = cooler.max(0.0);
            }
        }
    }
}

impl Visualizer for Fire {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        let size = picture_size(screen, 60_000.0);
        if size != self.size {
            self.size = size;
            self.heat = vec![0.0; size[0] * size[1]];
            self.cool = Self::cool_spots(size);
            self.fuel = vec![0.0; size[0]];
        }
        for _ in 0..self.steps.due(scene.dt, 90.0) {
            self.step(scene);
        }
        // From the top of the bars, red in most skins, down to the middle and then to white.
        let colors = scene.colors;
        let palette = palette(&[
            (0.0, colors.background),
            (0.30, colors.bars[15].lerp_to_gamma(colors.background, 0.45)),
            (0.50, colors.bars[15]),
            (0.72, colors.bars[12]),
            (0.88, colors.bars[10]),
            (1.0, Color32::WHITE),
        ]);
        let color = |&heat: &f32| palette[(heat.min(1.0) * 255.0) as usize];
        let pixels = self.heat.iter().map(color).collect();
        self.canvas.draw(p, screen, size, pixels);
    }
}

/// Where a pixel of the tunnel's picture looks.
#[derive(Debug, Clone, Copy)]
struct View {
    /// Around, `0.0..1.0`.
    angle: f32,
    /// Distance along the tunnel.
    depth: f32,
    /// How much of the light arrives.
    light: f32,
}

/// Flying through a tunnel with the spectrum on its walls.
#[derive(Debug, Default)]
pub struct Tunnel {
    canvas: Canvas,
    size: [usize; 2],
    views: Vec<View>,
    way: f32,
    twist: f32,
    speed: f32,
}

impl Tunnel {
    fn views([w, h]: [usize; 2]) -> Vec<View> {
        let half = w.min(h) as f32 / 2.0;
        let mut views = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let from = vec2(
                    x as f32 + 0.5 - w as f32 / 2.0,
                    y as f32 + 0.5 - h as f32 / 2.0,
                ) / half;
                let radius = from.length().max(0.02);
                views.push(View {
                    angle: (from.angle() / TAU).rem_euclid(1.0),
                    depth: 2.6 / radius,
                    light: ((radius - 0.1) * 1.6).clamp(0.0, 1.0),
                });
            }
        }
        views
    }
}

/// A smooth stripe pattern: 1 in the middle of each stripe, and 0 between two.
fn stripe(at: f32) -> f32 {
    let off = (at.rem_euclid(1.0) - 0.5).abs() * 2.0;
    let t = ((0.8 - off) / 0.25).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Visualizer for Tunnel {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        const SECTORS: f32 = 32.0;
        let audio = scene.audio;
        let size = picture_size(screen, 130_000.0);
        if size != self.size {
            self.size = size;
            self.views = Self::views(size);
        }
        let wanted = 0.4 + 2.2 * audio.bass().powi(2) + 1.2 * audio.beat();
        self.speed += (wanted - self.speed) * approach(5.0, scene.dt);
        // The pattern repeats after 1 along the way and after 1 around.
        self.way = (self.way + scene.dt * self.speed).rem_euclid(64.0);
        self.twist = (self.twist + scene.dt * (0.02 + 0.08 * audio.mid())).rem_euclid(1.0);
        let palette = level_palette(scene.colors);
        // Each sector shows a band, up one half and down the other.
        let around: Vec<f32> = (0..SECTORS as usize)
            .map(|i| {
                let at = (i as f32 + 0.5) / SECTORS * 2.0;
                audio.level_at(if at <= 1.0 { at } else { 2.0 - at })
            })
            .collect();
        let pulse = 0.85 + 0.25 * audio.beat();
        let pixels = self
            .views
            .iter()
            .map(|view| {
                let along = view.depth + self.way;
                let angle =
                    (view.angle + self.twist + 0.012 * view.depth).rem_euclid(1.0) * SECTORS;
                let level = around[angle as usize % around.len()];
                // Every other ring is dimmer, so that the way ahead can be read.
                let ring = if along.rem_euclid(2.0) < 1.0 {
                    1.0
                } else {
                    0.72
                };
                let tile = stripe(angle) * stripe(along);
                let value = (0.05 + tile * (0.25 + 0.8 * level) * ring) * view.light * pulse;
                palette[(value.clamp(0.0, 1.0) * 255.0) as usize]
            })
            .collect();
        self.canvas.draw(p, screen, size, pixels);
    }
}

/// A waveform that leaves trails, which swirl outwards: each picture is the last one, a little
/// larger, turned, and fainter.
#[derive(Debug, Default)]
pub struct Warp {
    canvas: Canvas,
    size: [usize; 2],
    light: Vec<f32>,
    before: Vec<f32>,
    steps: Steps,
    time: f32,
}

impl Warp {
    fn step(&mut self, scene: &Scene<'_>) {
        let [w, h] = self.size;
        let audio = scene.audio;
        self.time += 1.0 / 60.0;
        std::mem::swap(&mut self.light, &mut self.before);
        let middle = vec2(w as f32, h as f32) / 2.0;
        let half = middle.min_elem();
        let zoom = 0.985 - 0.012 * audio.bass() - 0.02 * audio.beat();
        let turn = 0.012 * (0.23 * self.time).sin();
        let ripple = 0.006 * (0.4 + audio.mid());
        for y in 0..h {
            for x in 0..w {
                let at = (vec2(x as f32 + 0.5, y as f32 + 0.5) - middle) / half;
                // It turns more in the middle, and in waves.
                let near = 1.0 / (0.4 + at.length_sq());
                let (sin, cos) = (turn * near, 1.0);
                let from = vec2(
                    (at.x * cos - at.y * sin) * zoom + ripple * (5.0 * at.y + self.time).sin(),
                    (at.x * sin + at.y * cos) * zoom
                        + ripple * (4.0 * at.x - 0.7 * self.time).sin(),
                );
                let from = from * half + middle - vec2(0.5, 0.5);
                self.light[y * w + x] = (0.95 * sample(&self.before, w, h, from) - 0.001).max(0.0);
            }
        }
        // The new light: the waveform around a circle.
        let wave = audio.wave();
        if wave.iter().all(|s| s.abs() < 0.002) {
            return;
        }
        let count = 900;
        let loud = 0.25 + 0.75 * audio.bass().max(audio.mid());
        for i in 0..count {
            let at = i as f32 / count as f32;
            let ends = (at * TAU / 2.0).sin();
            let radius = 0.32 + 0.45 * (1.5 * wave[i * wave.len() / count]).tanh() * ends;
            let angle = at * TAU + 0.31 * self.time;
            let point = middle + egui::Vec2::angled(angle) * radius * half;
            splat(&mut self.light, w, h, point, 0.55 * loud);
        }
    }
}

/// The picture's value in between pixels, and 0 outside of it.
fn sample(picture: &[f32], w: usize, h: usize, at: egui::Vec2) -> f32 {
    let (x, y) = (at.x.floor(), at.y.floor());
    if x < 0.0 || y < 0.0 || x + 1.0 >= w as f32 || y + 1.0 >= h as f32 {
        return 0.0;
    }
    let (fx, fy) = (at.x - x, at.y - y);
    let i = y as usize * w + x as usize;
    let top = picture[i] * (1.0 - fx) + picture[i + 1] * fx;
    let bottom = picture[i + w] * (1.0 - fx) + picture[i + w + 1] * fx;
    top * (1.0 - fy) + bottom * fy
}

/// Adds light at a point in between pixels.
fn splat(picture: &mut [f32], w: usize, h: usize, at: egui::Vec2, light: f32) {
    let at = at - vec2(0.5, 0.5);
    let (x, y) = (at.x.floor(), at.y.floor());
    if x < 0.0 || y < 0.0 || x + 1.0 >= w as f32 || y + 1.0 >= h as f32 {
        return;
    }
    let (fx, fy) = (at.x - x, at.y - y);
    let i = y as usize * w + x as usize;
    for (i, share) in [
        (i, (1.0 - fx) * (1.0 - fy)),
        (i + 1, fx * (1.0 - fy)),
        (i + w, (1.0 - fx) * fy),
        (i + w + 1, fx * fy),
    ] {
        picture[i] = (picture[i] + light * share).min(1.0);
    }
}

impl Visualizer for Warp {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        let size = picture_size(screen, 130_000.0);
        if size != self.size {
            self.size = size;
            self.light = vec![0.0; size[0] * size[1]];
            self.before.clone_from(&self.light);
        }
        for _ in 0..self.steps.due(scene.dt, 60.0) {
            self.step(scene);
        }
        let palette = level_palette(scene.colors);
        let color = |&light: &f32| palette[(light.powf(0.75) * 255.0) as usize];
        let pixels = self.light.iter().map(color).collect();
        self.canvas.draw(p, screen, size, pixels);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_have_the_shape_of_the_screen() {
        let size = |w, h| picture_size(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h)), 57_600.0);
        assert_eq!(size(1920.0, 1080.0), [320, 180]);
        assert_eq!(size(1080.0, 1920.0), [180, 320]);
        for (w, h) in [(0.0, 0.0), (1.0, 9_000.0), (9_000.0, 1.0)] {
            let [w, h] = size(w, h);
            assert!(w >= 100 && h >= 100, "{w} x {h}");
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
    fn light_lands_where_it_is_read() {
        let mut picture = vec![0.0; 100];
        splat(&mut picture, 10, 10, vec2(4.5, 6.5), 0.5);
        assert!((picture[64] - 0.5).abs() < 1e-6);
        assert!((sample(&picture, 10, 10, vec2(4.0, 6.0)) - 0.5).abs() < 1e-6);
        assert!((sample(&picture, 10, 10, vec2(4.5, 6.0)) - 0.25).abs() < 1e-6);
        splat(&mut picture, 10, 10, vec2(-3.0, 50.0), 0.5);
        assert!((picture.iter().sum::<f32>() - 0.5).abs() < 1e-6);
    }
}
