use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::picture::{AT_REST, Canvas, Fade, Picture, Step, step_of, sticky};
use crate::spectrum::{Ear, FFT_SIZE, Tap, top_frequency};
use crate::theme::{THEMES, TraceColors};

const F_LO: f32 = 30.0;
const TILT_HI: f32 = 3.5;
const TILT_LO: f32 = 2.0;
const SPAN_DB: f32 = 54.0;
const ABS_CEIL: f32 = -16.0;
const ADAPT: f32 = 0.7;
const HEADROOM: f32 = 6.0;
const ENV_GAMMA: f32 = 1.5;
const LEVEL_ATTACK: f32 = 2.0;
const LEVEL_RELEASE: f32 = 10.0;
const FLUX_HISTORY: usize = 30;
const REFRACTORY: f32 = 0.09;

const REGIONS: [(f32, f32); 3] = [(0.0, 0.30), (0.25, 0.72), (0.62, 1.0)];

struct Features {
    ear: Ear,
    columns: usize,
    rate: u32,
    k0: Vec<usize>,
    k1: Vec<usize>,
    center_bin: Vec<f32>,
    tilt: Vec<f32>,
    regions: [(usize, usize); 3],
    db: Vec<f32>,
    prev_db: Vec<f32>,
    have_prev: bool,
    rise: Vec<f32>,
    norm: Vec<f32>,
    sorted: Vec<f32>,
    target: Vec<f32>,
    onset: [f32; 3],
    level: f32,
    history: [[f32; FLUX_HISTORY]; 3],
    history_len: [usize; 3],
    history_pos: [usize; 3],
    last_onset: [f32; 3],
    time: f32,
}

impl Default for Features {
    fn default() -> Self {
        Features {
            ear: Ear::default(),
            columns: 0,
            rate: 0,
            k0: Vec::new(),
            k1: Vec::new(),
            center_bin: Vec::new(),
            tilt: Vec::new(),
            regions: [(0, 0); 3],
            db: Vec::new(),
            prev_db: Vec::new(),
            have_prev: false,
            rise: Vec::new(),
            norm: Vec::new(),
            sorted: Vec::new(),
            target: Vec::new(),
            onset: [0.0; 3],
            level: -30.0,
            history: [[0.0; FLUX_HISTORY]; 3],
            history_len: [0; 3],
            history_pos: [0; 3],
            last_onset: [-1.0; 3],
            time: 0.0,
        }
    }
}

impl Features {
    fn layout(&mut self, columns: usize, rate: u32) {
        if columns == self.columns && rate == self.rate {
            return;
        }
        let old = std::mem::take(&mut self.target);
        self.columns = columns;
        self.rate = rate;
        let df = rate as f32 / FFT_SIZE as f32;
        let hi = top_frequency(rate);
        let ratio = (hi / F_LO).powf(1.0 / columns as f32);
        self.k0.clear();
        self.k1.clear();
        self.center_bin.clear();
        self.tilt.clear();
        let bins = FFT_SIZE / 2 + 1;
        for b in 0..columns {
            let lo = F_LO * ratio.powi(b as i32);
            let up = lo * ratio;
            let center = (lo * up).sqrt();
            self.k0.push((lo / df).ceil() as usize);
            self.k1.push(((up / df).ceil() as usize).min(bins));
            self.center_bin.push(center / df);
            let octaves = (center / 1000.0).log2();
            self.tilt.push(if octaves > 0.0 { TILT_HI * octaves } else { TILT_LO * octaves });
        }
        self.regions = REGIONS.map(|(a, b)| ((a * columns as f32) as usize, ((b * columns as f32) as usize).min(columns)));
        for v in [&mut self.db, &mut self.prev_db, &mut self.rise, &mut self.norm, &mut self.sorted] {
            *v = vec![0.0; columns];
        }
        self.target = (0..columns).map(|i| if old.is_empty() { 0.0 } else { old[i * old.len() / columns] }).collect();
        self.have_prev = false;
    }

    fn update(&mut self, tap: &Tap, dt: f32, stale: bool) -> bool {
        self.time += dt;
        let n = self.columns;
        if n == 0 {
            return true;
        }
        let quiet = stale || !self.ear.hears(tap);
        if quiet {
            self.onset = [0.0; 3];
            self.have_prev = false;
            return true;
        }

        let power = self.ear.power();
        let scale = 1.0 / (FFT_SIZE as f32 * 0.25);
        let last = power.len() - 2;
        for b in 0..n {
            let amplitude = if self.k1[b] > self.k0[b] {
                power[self.k0[b]..self.k1[b]].iter().fold(0.0f32, |m, &p| m.max(p)).sqrt()
            } else {
                let x = self.center_bin[b];
                let k = (x.floor() as usize).min(last);
                let f = x - k as f32;
                power[k].sqrt() * (1.0 - f) + power[k + 1].sqrt() * f
            };
            self.db[b] = 20.0 * (amplitude * scale + 1e-7).log10() + self.tilt[b];
        }

        let top_n = (n / 12).max(4).min(n);
        self.sorted.copy_from_slice(&self.db);
        self.sorted.sort_unstable_by(f32::total_cmp);
        let top = self.sorted[n - top_n..].iter().sum::<f32>() / top_n as f32;
        let tau = if top > self.level { LEVEL_ATTACK } else { LEVEL_RELEASE };
        self.level += (top - self.level) * (1.0 - (-dt / tau).exp());
        let ceil = ADAPT * self.level.max(-45.0) + (1.0 - ADAPT) * ABS_CEIL + HEADROOM;
        let floor = ceil - SPAN_DB;

        for b in 0..n {
            self.norm[b] = ((self.db[b] - floor) / SPAN_DB).clamp(0.0, 1.0);
        }
        let at = |i: isize| self.norm[i.clamp(0, n as isize - 1) as usize];
        for b in 0..n {
            let i = b as isize;
            let env = (at(i - 2) + at(i - 1) + at(i) + at(i + 1) + at(i + 2)) / 5.0;
            self.target[b] = (0.65 * env + 0.35 * self.norm[b]).powf(ENV_GAMMA);
        }

        if !self.have_prev {
            for b in 0..n {
                self.prev_db[b] = self.db[b].max(floor);
            }
            self.have_prev = true;
        }
        for b in 0..n {
            let now = self.db[b].max(floor);
            self.rise[b] = (now - self.prev_db[b]).max(0.0);
            self.prev_db[b] = now;
        }
        self.onset = [0.0; 3];
        for k in 0..3 {
            let (a, b) = self.regions[k];
            let flux = if b > a { self.rise[a..b].iter().sum::<f32>() / (b - a) as f32 } else { 0.0 };
            let pos = self.history_pos[k];
            self.history[k][pos] = flux;
            self.history_pos[k] = (pos + 1) % FLUX_HISTORY;
            self.history_len[k] = (self.history_len[k] + 1).min(FLUX_HISTORY);
            let h = &self.history[k][..self.history_len[k]];
            let mean = h.iter().sum::<f32>() / h.len() as f32;
            let var = h.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / h.len() as f32;
            let threshold = mean + 1.4 * var.sqrt() + 0.9;
            if flux > threshold && self.time - self.last_onset[k] > REFRACTORY {
                self.onset[k] = 0.55 + 0.45 * ((flux - threshold) / (3.0 + threshold) * 2.0).min(1.0);
                self.last_onset[k] = self.time;
            }
        }
        false
    }
}

const FALL: f32 = 1.0;
const AMP_ATTACK: f32 = 0.04;
const GLOW_ATTACK: f32 = 0.08;
const GLOW_RELEASE: f32 = 0.45;
const FLARE_DECAY: f32 = 0.14;
const STREAK_HOLD: f32 = 0.12;
const STREAK_FALL: f32 = 0.5;

pub(crate) const BG_MIN: f32 = 0.08;
pub(crate) const BG_MAX: f32 = 0.20;
const SPREAD: f32 = 0.45;
const NEEDLE_DIM: f32 = 0.55;
const NEEDLE_HOT: f32 = 0.85;
const FG_LEVELS: usize = 12;
const BG_LEVELS: usize = 6;
const FLASH_STEPS: f32 = 4.0;

fn texture(columns: usize, seed: u64) -> Vec<f32> {
    (0..columns)
        .map(|i| {
            let mut z = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add((i as u64 + 1).wrapping_mul(0xBF58_476D_1CE4_E5B9));
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            ((z >> 11) as f64 / (1u64 << 53) as f64).powf(1.4) as f32
        })
        .collect()
}

pub fn song_seed(size: u64, length_ms: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in size.to_le_bytes().into_iter().chain(length_ms.to_le_bytes()) {
        h ^= byte as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn pow06(x: f32) -> f32 {
    const N: usize = 32;
    static TABLE: std::sync::OnceLock<[f32; N + 1]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0.0; N + 1];
        for (i, v) in t.iter_mut().enumerate() {
            *v = (i as f32 / N as f32).powf(0.6);
        }
        t
    });
    let p = x.clamp(0.0, 1.0) * N as f32;
    let i = (p as usize).min(N - 1);
    t[i] + (t[i + 1] - t[i]) * (p - i as f32)
}

struct Ramp {
    fg: [Color; FG_LEVELS + 1],
    bg: [Color; BG_LEVELS + 1],
}

impl Ramp {
    fn new(colors: &TraceColors) -> Ramp {
        Ramp {
            fg: std::array::from_fn(|i| colors.at(BG_MIN + (1.0 - BG_MIN) * i as f32 / FG_LEVELS as f32)),
            bg: std::array::from_fn(|i| colors.at(BG_MIN + (BG_MAX - BG_MIN) * i as f32 / BG_LEVELS as f32)),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Column {
    len_up: f32,
    len_dn: f32,
    heat_up: f32,
    heat_dn: f32,
    streak: f32,
    glow: f32,
    kick: f32,
}

fn needle_cell(d: usize, len: f32, heat: f32, streak: f32, upper: bool) -> (char, f32) {
    let df = d as f32;
    let spike = if len > 0.0 && df <= len { heat } else { 0.0 };
    let trail = if streak > 0.0 && df <= streak { 0.22 * pow06(1.0 - df / streak) } else { 0.0 };
    let fg = 1.0 - (1.0 - spike) * (1.0 - trail);
    let mut glyph = ' ';
    if fg >= 0.10 {
        glyph = '|';
    }
    let frac = len - len.floor();
    if df == len.floor() + 1.0 && frac > 0.15 && fg < 0.5 && len > 0.9 && fg >= 0.10 {
        if frac < 0.45 {
            glyph = if upper { '.' } else { '\'' };
        } else if frac < 0.75 {
            glyph = ':';
        }
    }
    (glyph, fg)
}

#[derive(Default)]
pub struct Trace {
    feats: Features,
    columns: usize,
    rows: u16,
    seed: u64,
    tex_up: Vec<f32>,
    tex_dn: Vec<f32>,
    weights: [Vec<f32>; 3],
    amp: Vec<f32>,
    glow: Vec<f32>,
    streak: Vec<f32>,
    hold: Vec<f32>,
    flare: [f32; 3],
    flash: f32,
    fade: Fade,
    above: u16,
    cols: Vec<Column>,
    ramp: Option<(usize, Ramp)>,
    shown: Vec<u8>,
    lit: Vec<f32>,
}

impl Trace {
    fn use_colors(&mut self, key: usize, colors: impl FnOnce() -> TraceColors) {
        if self.ramp.as_ref().map(|r| r.0) != Some(key) {
            self.ramp = Some((key, Ramp::new(&colors())));
        }
    }

    fn go_dark(&mut self) {
        for v in [&mut self.amp, &mut self.glow, &mut self.streak, &mut self.hold, &mut self.feats.target] {
            v.fill(0.0);
        }
        self.flare = [0.0; 3];
        self.flash = 0.0;
    }

    fn resize(&mut self, columns: usize, rows: u16, rate: u32) {
        self.feats.layout(columns, rate);
        if columns != self.columns {
            let old = self.columns.max(1);
            let stretch = |v: &mut Vec<f32>| {
                let was = std::mem::take(v);
                *v = (0..columns).map(|i| if was.is_empty() { 0.0 } else { was[i * old / columns] }).collect();
            };
            for v in [&mut self.amp, &mut self.glow, &mut self.streak, &mut self.hold] {
                stretch(v);
            }
            self.columns = columns;
            self.cols = vec![Column::default(); columns];
            let x = |i: usize| if columns > 1 { i as f32 / (columns - 1) as f32 } else { 0.0 };
            let hill = |center: f32, half: f32| -> Vec<f32> { (0..columns).map(|i| (1.0 - (x(i) - center).abs() / half).clamp(0.0, 1.0).powf(0.7)).collect() };
            self.weights = [hill(0.12, 0.28), hill(0.48, 0.34), hill(0.85, 0.34)];
            self.set_seed(self.seed);
        }
        if rows != self.rows {
            self.rows = rows;
            self.above = rows.saturating_sub(1) / 2;
        }
    }

    fn set_seed(&mut self, seed: u64) {
        self.seed = seed;
        self.tex_up = texture(self.columns, seed);
        let other = texture(self.columns, seed.wrapping_add(1));
        self.tex_dn = self.tex_up.iter().zip(&other).map(|(a, b)| 0.6 * a + 0.4 * b).collect();
    }

    fn step(&mut self, dt: f32) {
        for k in 0..3 {
            self.flare[k] = (self.flare[k] * (-dt / FLARE_DECAY).exp()).max(self.feats.onset[k]);
        }
        let up = 1.0 - (-dt / AMP_ATTACK).exp();
        let glow_up = 1.0 - (-dt / GLOW_ATTACK).exp();
        let glow_down = 1.0 - (-dt / GLOW_RELEASE).exp();
        for c in 0..self.columns {
            let kick = (0..3).map(|k| self.flare[k] * self.weights[k][c]).fold(0.0f32, f32::max);
            let boosted = (self.feats.target[c] + 0.25 * kick).clamp(0.0, 1.0);
            let a = self.amp[c];
            self.amp[c] = if boosted > a { a + (boosted - a) * up } else { boosted.max(a - FALL * dt) };
            let glow_to = (self.amp[c] + 0.30 * kick).clamp(0.0, 1.0);
            let g = self.glow[c];
            self.glow[c] = g + (glow_to - g) * if glow_to > g { glow_up } else { glow_down };
            let needle = self.amp[c] * (0.2 + 0.8 * self.tex_up[c]);
            let peak = needle.max(if kick > 0.25 { (0.30 + 0.45 * kick) * (0.4 + 0.6 * self.tex_up[c]) } else { 0.0 });
            if peak > self.streak[c] {
                self.streak[c] = peak;
                self.hold[c] = STREAK_HOLD;
            } else {
                self.hold[c] -= dt;
                if self.hold[c] <= 0.0 {
                    self.streak[c] = (self.streak[c] - STREAK_FALL * dt).max(0.0);
                }
            }
        }
        self.flash = self.flare.iter().fold(0.0f32, |m, &f| m.max(f));
    }

    #[cfg(test)]
    pub fn amps(&self) -> &[f32] {
        &self.amp
    }

    #[cfg(test)]
    pub fn flash(&self) -> f32 {
        self.flash
    }

    #[cfg(test)]
    pub fn presence(&self) -> f32 {
        self.fade.presence()
    }
}

impl Picture for Trace {
    fn use_theme(&mut self, theme: usize) {
        self.use_colors(theme, || THEMES[theme].trace_colors());
    }

    fn is_active(&self) -> bool {
        self.fade.is_moving() || self.flash > AT_REST || self.amp.iter().chain(&self.glow).chain(&self.streak).any(|&v| v > AT_REST)
    }

    fn hold(&mut self, now: Instant) {
        self.fade.hold(now);
    }

    fn update(&mut self, tap: &Tap, columns: usize, rows: u16, seed: u64, now: Instant) {
        self.resize(columns.max(1), rows, tap.rate().max(1));
        if seed != self.seed || self.tex_up.len() != self.columns {
            self.set_seed(seed);
        }
        let Some(Step { dt, stale }) = self.fade.step(tap, now) else { return };
        let quiet = self.feats.update(tap, dt, stale);
        self.fade.hear(quiet, dt);
        if self.fade.is_gone() {
            self.go_dark();
        }
        self.step(dt);
    }

    fn paint(&mut self, buf: &mut Buffer, area: Rect) {
        let Some((_, ramp)) = &self.ramp else { return };
        let Some(mut canvas) = Canvas::new(buf, area, self.columns, self.rows) else { return };
        let (cols, rows) = (self.columns, self.rows as usize);
        let above = self.above as usize;
        let below = rows - 1 - above;
        let reach = above.max(1) as f32;

        let mut shown = std::mem::take(&mut self.shown);
        if shown.len() != cols * rows {
            shown = vec![0; cols * rows];
        }

        let shows = self.fade.shows();
        if shows <= 0.0 {
            canvas.fill(ramp.bg[0]);
            shown.fill(0);
            self.shown = shown;
            return;
        }

        for (c, col) in self.cols.iter_mut().enumerate() {
            let length = |tex: f32| {
                let len = self.amp[c] * (0.2 + 0.8 * tex) * reach * 1.2;
                if len >= 1.2 { len } else { 0.0 }
            };
            let streak = self.streak[c] * reach * 1.2;
            let kick = (0..3).map(|k| self.flare[k] * self.weights[k][c]).fold(0.0f32, f32::max);
            *col = Column {
                len_up: length(self.tex_up[c]),
                len_dn: length(self.tex_dn[c]),
                heat_up: NEEDLE_DIM + (NEEDLE_HOT - NEEDLE_DIM) * self.tex_up[c],
                heat_dn: NEEDLE_DIM + (NEEDLE_HOT - NEEDLE_DIM) * self.tex_dn[c],
                streak: if streak >= 1.4 { streak } else { 0.0 },
                glow: self.glow[c].powf(1.3),
                kick: (kick * FLASH_STEPS).round() / FLASH_STEPS,
            };
        }

        let mut lit = std::mem::take(&mut self.lit);
        lit.resize(cols, 0.0);
        for s in -(above as isize)..=(below as isize) {
            let d = s.unsigned_abs();
            let row = (above as isize + s) as usize;

            for (c, l) in lit.iter_mut().enumerate() {
                let col = &self.cols[c];
                let len = match s.signum() {
                    -1 => col.len_up,
                    1 if d <= above => col.len_dn,
                    1 => 0.0,
                    _ => col.len_up.max(col.len_dn),
                };
                *l = if len > 0.0 && (d as f32) <= len.floor() + 1.0 { (col.glow + 0.6 * col.kick).min(1.0) } else { 0.0 };
            }

            for c in 0..cols {
                let col = self.cols[c];
                let beside = |i: isize| if i < 0 || i >= cols as isize { 0.0 } else { lit[i as usize] };
                let glow = lit[c].max(SPREAD * beside(c as isize - 1)).max(SPREAD * beside(c as isize + 1));
                let want = step_of(glow * shows, BG_LEVELS);
                let bg = ramp.bg[sticky(&mut shown[row * cols + c], want, BG_LEVELS)];

                let (glyph, hot) = if d > above {
                    (' ', 0.0)
                } else if s < 0 {
                    needle_cell(d, col.len_up, col.heat_up, col.streak, true)
                } else if s > 0 {
                    needle_cell(d, col.len_dn, col.heat_dn, col.streak, false)
                } else {
                    let (up, a) = needle_cell(1, col.len_up, col.heat_up, col.streak, true);
                    let (down, b) = needle_cell(1, col.len_dn, col.heat_dn, col.streak, false);
                    (if up != ' ' || down != ' ' { '|' } else { ' ' }, a.max(b))
                };
                let hot = hot * shows;
                if glyph != ' ' && hot >= 0.10 {
                    canvas.put(c, row, glyph, ramp.fg[step_of(hot, FG_LEVELS)], bg);
                } else {
                    canvas.put(c, row, ' ', bg, bg);
                }
            }
        }
        self.lit = lit;
        self.shown = shown;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_seed_gives_its_own_fixed_pattern() {
        let a = texture(200, 7);
        assert_eq!(a, texture(200, 7), "the same seed must always give the same pattern");
        assert_ne!(a, texture(200, 8));
        assert!(a.iter().all(|v| (0.0..=1.0).contains(v)));
        let mean = a.iter().sum::<f32>() / a.len() as f32;
        assert!((0.25..0.6).contains(&mean), "mean {mean}");
        assert!(a.iter().any(|&v| v < 0.1) && a.iter().any(|&v| v > 0.8));
    }

    #[test]
    fn a_song_has_one_seed_whatever_else_is_true_of_it() {
        assert_eq!(song_seed(4_000_000, 215_000), song_seed(4_000_000, 215_000));
        assert_ne!(song_seed(4_000_000, 215_000), song_seed(4_000_001, 215_000));
        assert_ne!(song_seed(4_000_000, 215_000), song_seed(4_000_000, 215_001));
    }

    #[test]
    fn the_streak_curve_matches_the_power_it_stands_for() {
        for i in 0..=1000 {
            let x = i as f32 / 1000.0;
            let error = (pow06(x) - x.powf(0.6)).abs();
            assert!(error < 0.025, "{x}: {error}");
            if x >= 0.25 {
                assert!(error < 0.001, "{x}: {error}");
            }
        }
        assert_eq!((pow06(-1.0), pow06(2.0)), (0.0, 1.0));
    }

    #[test]
    fn the_visualizer_never_draws_the_marks_that_look_ugly() {
        let source = include_str!("viz.rs");
        let code = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        for mark in ['#', '=', '+', '-', '*', '@'] {
            for banned in [format!("b'{mark}'"), format!("'{mark}'"), format!("\"{mark}\"")] {
                assert!(!code.contains(&banned), "the visualizer draws {banned}");
            }
        }
    }

    #[test]
    fn the_visualizer_has_no_colors_or_theme_names_of_its_own() {
        let source = include_str!("viz.rs");
        let code = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        for t in crate::theme::THEMES {
            assert!(!code.contains(&format!("\"{}\"", t.name)), "the visualizer names the theme {}", t.name);
        }
        assert!(!code.contains("Color::Rgb"), "a color made here");
        assert!(!code.contains("Color::Indexed"), "a color made here");
        let hex_literal = |s: &str| {
            s.match_indices("0x").any(|(i, _)| s[i + 2..].chars().take_while(|c| c.is_ascii_hexdigit() || *c == '_').filter(|c| *c != '_').count() == 6)
        };
        assert!(!hex_literal(code), "a six-digit color literal");
    }
}
