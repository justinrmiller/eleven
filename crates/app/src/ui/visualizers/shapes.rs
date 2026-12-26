//! Visualizers made of lines and polygons.

use std::collections::VecDeque;
use std::f32::consts::TAU;

use egui::{Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

use super::{Scene, Steps, Visualizer, approach, glow, level_color};

/// Rows of a bar, one for each colour of the palette.
const ROWS: usize = 16;

/// Adds a quad with a colour for each corner; the corners go around it.
fn quad(mesh: &mut Mesh, corners: [(Pos2, Color32); 4]) {
    let first = mesh.vertices.len() as u32;
    for (pos, color) in corners {
        mesh.colored_vertex(pos, color);
    }
    mesh.add_triangle(first, first + 1, first + 2);
    mesh.add_triangle(first, first + 2, first + 3);
}

/// Draws a line. Points on top of each other, as in silence, have no direction, and egui makes
/// invalid triangles of them: they are left out.
fn line(p: &Painter, mut points: Vec<Pos2>, stroke: Stroke) {
    points.dedup_by(|a, b| a.distance_sq(*b) < 1e-4);
    if points.len() > 1 {
        p.line(points, stroke);
    }
}

/// Draws a line as a glowing tube of light: a narrow bright core in wide faint ones.
fn glowing_line(p: &Painter, points: &[Pos2], width: f32, color: Color32, strength: f32) {
    for (wider, light) in [(7.0, 0.05), (3.0, 0.15), (1.0, 0.9)] {
        let stroke = Stroke::new(width * wider, glow(color, light * strength));
        line(p, points.to_vec(), stroke);
    }
}

/// The unit for line widths and the like: 1 on a 1080p screen.
fn unit(screen: Rect) -> f32 {
    (screen.size().min_elem() / 1080.0).max(0.1)
}

/// Spectrum bars with peak markers, standing on their own reflection.
#[derive(Debug)]
pub struct Bars;

impl Visualizer for Bars {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        let colors = scene.colors;
        let (levels, peaks) = (scene.audio.levels(), scene.audio.peaks());
        let area = screen.shrink2(vec2(0.04 * screen.width(), 0.0));
        let floor = screen.top() + 0.72 * screen.height();
        let height = 0.62 * screen.height();
        let reflected = 0.35;
        let row_height = height / ROWS as f32;
        let step = area.width() / levels.len().max(1) as f32;
        let (width, lit_height) = (0.78 * step, 0.8 * row_height);
        let mut mesh = Mesh::default();
        for (i, (&level, &peak)) in levels.iter().zip(peaks).enumerate() {
            let x = area.left() + i as f32 * step + (step - width) / 2.0;
            // From `low` to `high` above the floor, and mirrored and squashed below it.
            let mut block = |low: f32, high: f32, color: Color32| {
                mesh.add_colored_rect(
                    Rect::from_min_max(pos2(x, floor - high), pos2(x + width, floor - low)),
                    color,
                );
                let fade = 0.3 * (1.0 - low / height).max(0.0);
                mesh.add_colored_rect(
                    Rect::from_min_max(
                        pos2(x, floor + reflected * low),
                        pos2(x + width, floor + reflected * high),
                    ),
                    color.gamma_multiply(fade),
                );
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
        p.add(mesh);
    }
}

/// How long ago a trace was drawn, and its points.
type Trace = (f32, Vec<Pos2>);

/// Adds a trace every `gap` seconds and forgets those older than `keep`.
fn remember(traces: &mut VecDeque<Trace>, points: &[Pos2], dt: f32, gap: f32, keep: f32) {
    for (age, _) in traces.iter_mut() {
        *age += dt;
    }
    while traces.back().is_some_and(|&(age, _)| age > keep) {
        traces.pop_back();
    }
    if dt > 0.0 && traces.front().is_none_or(|&(age, _)| age >= gap) {
        traces.push_front((0.0, points.to_vec()));
    }
}

/// A glowing waveform. Older traces fade out behind it.
#[derive(Debug, Default)]
pub struct Oscilloscope {
    /// Older traces in units of the screen, so that they survive a change of size.
    traces: VecDeque<Trace>,
}

impl Visualizer for Oscilloscope {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        const KEEP: f32 = 0.35;
        let u = unit(screen);
        let wave = scene.audio.wave();
        let last = (wave.len().max(2) - 1) as f32;
        let points: Vec<Pos2> = wave
            .iter()
            .enumerate()
            .step_by(2)
            // Quiet music still fills the picture; loud music does not leave it.
            .map(|(i, &s)| pos2(i as f32 / last, 0.5 - 0.44 * (1.8 * s).tanh()))
            .collect();
        let place = |points: &[Pos2]| -> Vec<Pos2> {
            points
                .iter()
                .map(|q| screen.lerp_inside(q.to_vec2()))
                .collect()
        };
        // The grid of the real thing.
        let grid = Stroke::new(1.0, scene.colors.scope.gamma_multiply(0.10));
        for i in 1..10 {
            let at = i as f32 / 10.0;
            p.vline(screen.left() + at * screen.width(), screen.y_range(), grid);
            p.hline(screen.x_range(), screen.top() + at * screen.height(), grid);
        }
        for (age, points) in &self.traces {
            let strength = 0.35 * (1.0 - age / KEEP).max(0.0).powi(2);
            let stroke = Stroke::new(3.0 * u, glow(scene.colors.scope, strength));
            line(p, place(points), stroke);
        }
        let strength = 0.9 + 0.3 * scene.audio.beat();
        glowing_line(p, &place(&points), 4.0 * u, scene.colors.scope, strength);
        remember(&mut self.traces, &points, scene.dt, 0.05, KEEP);
    }
}

/// Spectrum bars around a circle that beats with the music.
#[derive(Debug, Default)]
pub struct Radial {
    angle: f32,
}

impl Visualizer for Radial {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        const SPOKES: usize = 160;
        let audio = scene.audio;
        self.angle = (self.angle + scene.dt * (0.05 + 0.25 * audio.mid())) % TAU;
        let (center, size) = (screen.center(), screen.size().min_elem());
        let inner = size * (0.15 + 0.025 * audio.beat() + 0.03 * audio.bass());
        let reach = 0.47 * size - inner;
        let direction = |spoke: f32| Vec2::angled(self.angle + spoke / SPOKES as f32 * TAU);
        let mut mesh = Mesh::default();
        for i in 0..SPOKES {
            // Up one half and down the other, so that both ends of the spectrum meet.
            let at = i as f32 / (SPOKES / 2) as f32;
            let level = audio.level_at(if at <= 1.0 { at } else { 2.0 - at });
            let (a, b) = (direction(i as f32 - 0.36), direction(i as f32 + 0.36));
            let mut from = 0.0;
            // In steps, for the colours in between.
            while from < level {
                let to = (from + 0.125).min(level);
                let (r0, r1) = (inner + from * reach, inner + to * reach);
                let (c0, c1) = (
                    level_color(scene.colors, from),
                    level_color(scene.colors, to),
                );
                let corners = [
                    (center + a * r0, c0),
                    (center + b * r0, c0),
                    (center + b * r1, c1),
                    (center + a * r1, c1),
                ];
                quad(&mut mesh, corners);
                from = to;
            }
            // The same spoke as a faint glow towards the middle.
            let light = glow(level_color(scene.colors, level), 0.35 * level);
            let (r0, r1) = (0.45 * inner, 0.94 * inner);
            let corners = [
                (center + a * r0, Color32::TRANSPARENT),
                (center + b * r0, Color32::TRANSPARENT),
                (center + b * r1, light),
                (center + a * r1, light),
            ];
            quad(&mut mesh, corners);
        }
        p.add(mesh);
        // The waveform, closed to a ring by fading it out towards its ends.
        let wave = audio.wave();
        let count = 256;
        let ring = (0..count)
            .map(|i| {
                let at = i as f32 / count as f32;
                let sample = wave[i * wave.len() / count];
                let bump = 0.12 * sample * (at * TAU / 2.0).sin();
                center + Vec2::angled(at * TAU - self.angle) * inner * (0.94 + bump)
            })
            .collect();
        let stroke = Stroke::new(2.5 * unit(screen), scene.colors.peak);
        p.add(Shape::closed_line(ring, stroke));
    }
}

/// The averages of each `count` samples in a row.
fn smooth(samples: &[f32], count: usize) -> Vec<f32> {
    let average = |w: &[f32]| w.iter().sum::<f32>() / count as f32;
    samples.windows(count).map(average).collect()
}

/// The waveform drawn against a copy of itself from a moment before. A pure tone is an ellipse;
/// chords make knots.
#[derive(Debug, Default)]
pub struct PhasePortrait {
    traces: VecDeque<Trace>,
    /// Follows the loudness, so that the figure fills the picture.
    loudness: f32,
    angle: f32,
}

impl Visualizer for PhasePortrait {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        /// The delay in samples: a quarter turn at 200 Hz.
        const DELAY: usize = 55;
        const KEEP: f32 = 0.5;
        // Without the hiss, which would only be a scribble.
        let wave = smooth(&smooth(scene.audio.wave(), 12), 12);
        let top = wave.iter().fold(0.0_f32, |top, s| top.max(s.abs()));
        let rate = if top > self.loudness { 12.0 } else { 0.8 };
        self.loudness += (top - self.loudness) * approach(rate, scene.dt);
        self.angle = (self.angle + 0.15 * scene.dt) % TAU;
        let zoom = 0.42 / self.loudness.max(0.05);
        let turn = egui::emath::Rot2::from_angle(self.angle);
        let points: Vec<Pos2> = wave
            .iter()
            .zip(&wave[DELAY..])
            .map(|(&now, &then)| (turn * vec2(now, then) * zoom).to_pos2())
            // Louder than expected: along the edge, not outside of it.
            .map(|q| (q.to_vec2() / (q.to_vec2().length() / 0.49).max(1.0)).to_pos2())
            .collect();
        let size = screen.size().min_elem();
        let place = |points: &[Pos2], zoom: f32| -> Vec<Pos2> {
            let on_screen = |q: &Pos2| screen.center() + q.to_vec2() * size * zoom;
            points.iter().map(on_screen).collect()
        };
        let u = unit(screen);
        for (age, points) in self.traces.iter().rev() {
            let left = (1.0 - age / KEEP).max(0.0);
            let color = level_color(scene.colors, left);
            let stroke = Stroke::new(2.0 * u, glow(color, 0.4 * left));
            // Older ones drift towards the viewer.
            line(p, place(points, 1.0 + 0.5 * age), stroke);
        }
        let color = level_color(scene.colors, 0.35 + 0.65 * scene.audio.bass());
        glowing_line(p, &place(&points, 1.0), 3.0 * u, color, 1.0);
        remember(&mut self.traces, &points, scene.dt, 0.08, KEEP);
    }
}

#[derive(Debug, Clone, Copy)]
struct Star {
    /// Across and up, `-1.0..=1.0`.
    x: f32,
    y: f32,
    /// Distance, `0.0..=1.0`.
    z: f32,
    /// Which band makes it shine, `0.0..=1.0`.
    band: f32,
}

/// Flying through stars; the bass sets the speed.
#[derive(Debug)]
pub struct Starfield {
    stars: Vec<Star>,
    speed: f32,
    angle: f32,
    random: fastrand::Rng,
}

impl Default for Starfield {
    fn default() -> Self {
        let mut random = fastrand::Rng::with_seed(11);
        let stars = (0..2600).map(|_| Star::new(&mut random)).collect();
        Self {
            stars,
            speed: 0.0,
            angle: 0.0,
            random,
        }
    }
}

impl Star {
    /// Closer ones are behind the viewer.
    const NEAR: f32 = 0.02;

    fn new(random: &mut fastrand::Rng) -> Self {
        Self {
            x: random.f32() * 2.0 - 1.0,
            y: random.f32() * 2.0 - 1.0,
            z: Self::NEAR + random.f32() * (1.0 - Self::NEAR),
            band: random.f32(),
        }
    }
}

impl Visualizer for Starfield {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        let audio = scene.audio;
        let wanted = 0.06 + 0.7 * audio.bass().powi(2) + 0.35 * audio.beat();
        self.speed += (wanted - self.speed) * approach(5.0, scene.dt);
        self.angle = (self.angle + scene.dt * 0.25 * audio.mid()) % TAU;
        let turn = egui::emath::Rot2::from_angle(self.angle);
        let (center, size) = (screen.center(), screen.size().max_elem());
        let u = unit(screen);
        // A streak is as long as the way of this many seconds.
        let shutter = 0.045;
        let mut mesh = Mesh::default();
        for star in &mut self.stars {
            star.z -= self.speed * scene.dt;
            if star.z < Star::NEAR {
                *star = Star::new(&mut self.random);
                star.z = 1.0;
            }
            let project = |z: f32| center + turn * vec2(star.x, star.y) * (0.32 * size / z);
            let head = project(star.z);
            if !screen.expand(20.0 * u).contains(head) {
                continue;
            }
            let near = 1.0 - star.z;
            let radius = u * (1.3 + 4.5 * near.powi(3));
            let tail = project(star.z + self.speed * shutter);
            let along = (head - tail).normalized();
            let along = if along == Vec2::ZERO { Vec2::X } else { along };
            let side = along.rot90() * radius;
            let shine = audio.level_at(star.band);
            let light = (1.6 * near).min(1.0) * (0.6 + 0.8 * shine);
            let color = level_color(scene.colors, star.band)
                .lerp_to_gamma(scene.colors.peak, 0.55 * (1.0 - shine));
            let (bright, dim) = (glow(color, light), glow(color, 0.1 * light));
            let front = head + along * radius;
            let back = tail - along * radius;
            let corners = [
                (front + side, bright),
                (front - side, bright),
                (back - side, dim),
                (back + side, dim),
            ];
            quad(&mut mesh, corners);
        }
        p.add(mesh);
    }
}

/// The spectrum's history as lines that recede into the distance, each hiding what is behind it.
#[derive(Debug, Default)]
pub struct Ridges {
    /// The heights of each line from left to right, the newest first.
    lines: VecDeque<Vec<f32>>,
    /// How far the lines are on the way to the next place, `0.0..1.0`.
    shift: f32,
}

impl Ridges {
    const LINES: usize = 44;
    const POINTS: usize = 161;
    const PER_SECOND: f32 = 14.0;

    /// The bass in the middle, and the treble towards both sides.
    fn line(scene: &Scene<'_>) -> Vec<f32> {
        (0..Self::POINTS)
            .map(|i| {
                let across = (i as f32 / (Self::POINTS - 1) as f32 * 2.0 - 1.0).abs();
                // Flat at the sides.
                let envelope = 1.0 - (across / 0.96).min(1.0).powi(4);
                scene.audio.level_at(across).powf(2.2) * envelope
            })
            .collect()
    }
}

impl Visualizer for Ridges {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        self.shift += scene.dt * Self::PER_SECOND;
        while self.shift >= 1.0 {
            self.shift -= 1.0;
            self.lines.push_front(Self::line(scene));
        }
        self.lines.truncate(Self::LINES);
        let u = unit(screen);
        for (i, heights) in self.lines.iter().enumerate().rev() {
            // 0 in front, 1 at the horizon.
            let depth = (i as f32 + self.shift) / Self::LINES as f32;
            let scale = 1.0 / (1.0 + 2.4 * depth);
            let ground = (scale - 1.0 / 3.4) / (1.0 - 1.0 / 3.4);
            let y = screen.top() + screen.height() * (0.30 + 0.64 * ground);
            let width = screen.width() * 1.25 * scale;
            let height = 0.24 * screen.height() * scale;
            // Comes and goes softly.
            let light = (1.0 - depth).powf(0.8) * ((i as f32 + self.shift) / 1.5).min(1.0);
            let mut hidden = Mesh::default();
            let mut lit = Mesh::default();
            let mut before: Option<(Pos2, Color32)> = None;
            for (j, &h) in heights.iter().enumerate() {
                let across = j as f32 / (Self::POINTS - 1) as f32 - 0.5;
                let at = pos2(screen.center().x + across * width, y - h * height);
                let color = scene
                    .colors
                    .background
                    .lerp_to_gamma(level_color(scene.colors, 1.3 * h), light);
                if let Some((from, from_color)) = before {
                    let ground = |x: f32| (pos2(x, y + 2.0 * u), scene.colors.background);
                    let top = |q: Pos2| (q, scene.colors.background);
                    quad(
                        &mut hidden,
                        [top(from), top(at), ground(at.x), ground(from.x)],
                    );
                    // Thicker in front.
                    let normal = (at - from).normalized().rot90() * u * (0.7 + 1.6 * scale);
                    let corners = [
                        (from + normal, from_color),
                        (at + normal, color),
                        (at - normal, color),
                        (from - normal, from_color),
                    ];
                    quad(&mut lit, corners);
                }
                before = Some((at, color));
            }
            p.add(hidden);
            p.add(lit);
        }
    }
}

/// A point or direction in space: right, down and away from the viewer.
type Vec3 = [f32; 3];

fn add(a: Vec3, b: Vec3, times: f32) -> Vec3 {
    [0, 1, 2].map(|i| a[i] + b[i] * times)
}

fn length(a: Vec3) -> f32 {
    a.iter().map(|x| x * x).sum::<f32>().sqrt()
}

#[derive(Debug, Clone, Copy)]
struct Particle {
    at: Vec3,
    velocity: Vec3,
    /// Which band moves it, `0.0..=1.0`.
    band: f32,
}

/// Swarms of particles in space. Each swarm follows a leader that nobody sees. A particle keeps
/// further away from it the louder its band is, and beats scatter them all.
#[derive(Debug)]
pub struct Swarm {
    particles: Vec<Particle>,
    steps: Steps,
    time: f32,
    turn: f32,
    last_beat: f32,
    random: fastrand::Rng,
}

impl Default for Swarm {
    fn default() -> Self {
        let mut random = fastrand::Rng::with_seed(7);
        let particles = (0..Self::COUNT)
            .map(|_| Particle {
                at: [0; 3].map(|_| random.f32() * 1.6 - 0.8),
                velocity: [0.0; 3],
                band: random.f32(),
            })
            .collect();
        Self {
            particles,
            steps: Steps::default(),
            time: 0.0,
            turn: 0.0,
            last_beat: 0.0,
            random,
        }
    }
}

impl Swarm {
    const COUNT: usize = 14_000;
    const LEADERS: usize = 5;
    const PER_SECOND: f32 = 60.0;

    /// Where the leaders are: each on a winding path of its own.
    fn leaders(time: f32) -> [Vec3; Self::LEADERS] {
        std::array::from_fn(|i| {
            let i = i as f32;
            let t = time * 0.5 + i * TAU / Self::LEADERS as f32;
            [
                0.62 * (t + 0.3 * i).sin(),
                0.20 * (1.31 * t + i).sin(),
                0.45 * (0.83 * t + 2.0 * i).cos(),
            ]
        })
    }

    fn step(&mut self, scene: &Scene<'_>) {
        let dt = 1.0 / Self::PER_SECOND;
        let audio = scene.audio;
        // Loud music also makes them quicker.
        self.time += dt * (0.35 + 1.4 * audio.bass());
        self.turn = (self.turn + dt * (0.08 + 0.25 * audio.mid())) % TAU;
        let burst = if audio.beat() > self.last_beat {
            0.8
        } else {
            0.0
        };
        self.last_beat = audio.beat();
        let leaders = Self::leaders(self.time);
        let drag = 1.0 - approach(1.6, dt);
        let t = self.time;
        for (i, particle) in self.particles.iter_mut().enumerate() {
            let away = add(particle.at, leaders[i % Self::LEADERS], -1.0);
            let distance = length(away).max(0.01);
            let level = audio.level_at(particle.band);
            // Like a spring to a shell around the leader.
            let wanted = 0.03 + 0.30 * level * level;
            let pull = -20.0 * (distance - wanted);
            let kick = burst * (0.4 + 0.6 * self.random.f32());
            let mut velocity = add(particle.velocity, away, (pull * dt + kick) / distance);
            // Around the leader, slowly enough for the spring to hold them, and with a wind that
            // changes from place to place.
            let around = [-away[2], 0.4 * away[0], away[0]];
            velocity = add(velocity, around, 3.0 * dt);
            let [x, y, z] = particle.at.map(|x| 5.0 * x);
            let wind = [(y + t).sin(), (z - 1.3 * t).sin(), (x + 0.7 * t).sin()];
            velocity = add(velocity, wind, (0.5 + 1.8 * level) * dt);
            particle.velocity = velocity.map(|v| v * drag);
            particle.at = add(particle.at, particle.velocity, dt);
        }
    }
}

impl Visualizer for Swarm {
    fn draw(&mut self, p: &Painter, screen: Rect, scene: &Scene<'_>) {
        /// How far the viewer is from the middle.
        const VIEWER: f32 = 2.4;
        for _ in 0..self.steps.due(scene.dt, Self::PER_SECOND) {
            self.step(scene);
        }
        let (sin, cos) = self.turn.sin_cos();
        let (center, u) = (screen.center(), unit(screen));
        let zoom = vec2(
            0.56 * screen.width().min(2.0 * screen.height()),
            screen.size().min_elem(),
        );
        // The time since the last step, for smooth movement at any frame rate.
        let ahead = self.steps.left / Self::PER_SECOND;
        let mut mesh = Mesh::default();
        for particle in &self.particles {
            // Where it is on the screen this many seconds from now, and how near.
            let project = |seconds: f32| {
                let [x, y, z] = add(particle.at, particle.velocity, seconds);
                let (x, z) = (x * cos - z * sin, x * sin + z * cos);
                let near = VIEWER / (VIEWER + z);
                (center + vec2(x, y) * near * zoom, near)
            };
            let (at, near) = project(ahead);
            // Behind the viewer, or in their face.
            if !(0.0..6.0).contains(&near) {
                continue;
            }

            if !screen.contains(at) {
                continue;
            }
            let level = scene.audio.level_at(particle.band);
            let speed = length(particle.velocity);
            let color = level_color(scene.colors, 0.60 * level + 0.30 * speed);
            let color = color.lerp_to_gamma(scene.colors.peak, (0.3 * speed - 0.4).clamp(0.0, 0.5));
            let light = glow(
                color,
                (0.5 * near * near).clamp(0.12, 0.8) * (0.7 + 0.5 * level),
            );
            let radius = (1.7 * u * near.powi(2)).max(0.7);
            // A dot with a tail that shows where it came from.
            let (tail, _) = project(ahead - 0.008);
            let along = (at - tail).normalized();
            let along = if along == Vec2::ZERO { Vec2::X } else { along } * radius;
            let corners = [
                (at + along, light),
                (at + along.rot90(), light),
                (tail - along, Color32::TRANSPARENT),
                (at - along.rot90(), light),
            ];
            quad(&mut mesh, corners);
        }
        p.add(mesh);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::builtin::Builtin;
    use crate::ui::look::Look as _;
    use eleven_core::VisAnalysis;

    #[test]
    fn the_swarm_grows_with_the_music_and_stays_in_view() {
        let colors = Builtin.vis_colors();
        let mut swarm = Swarm::default();
        let mut run = |audio: &VisAnalysis| {
            for _ in 0..600 {
                swarm.step(&Scene {
                    audio,
                    colors: &colors,
                    dt: 1.0 / 60.0,
                });
            }
            let leaders = Swarm::leaders(swarm.time);
            let distance = |(i, p): (usize, &Particle)| {
                assert!(length(p.at) < 3.0, "{p:?} got away");
                length(add(p.at, leaders[i % Swarm::LEADERS], -1.0))
            };
            let all = swarm.particles.iter().enumerate();
            all.map(distance).sum::<f32>() / Swarm::COUNT as f32
        };
        let quiet = run(&VisAnalysis::default());
        // Every band at once.
        let mut loud = VisAnalysis::default();
        let mut click = vec![0.0; 4_096];
        click[2_048] = 300.0;
        loud.update(&click, 44_100, 0.0);
        let loud = run(&loud);
        assert!(loud > 1.3 * quiet, "{quiet} -> {loud}");
    }
}
