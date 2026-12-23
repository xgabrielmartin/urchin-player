use std::collections::VecDeque;

use crate::spectrum::{Ear, FFT_SIZE, Tap};
use crate::theme::BOKEH_HUES;

pub const CLASSES: usize = BOKEH_HUES;

pub const BAND_EDGES: [f32; CLASSES + 1] = [20.0, 60.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0, 20_000.0];

pub fn top_of_range(rate: u32) -> f32 {
    BAND_EDGES[CLASSES].min(rate as f32 * 0.45)
}

const TILT_HI: f32 = 2.5;
const TILT_LO: f32 = 1.0;
const SPAN_DB: f32 = 54.0;
const ABS_CEIL: f32 = -16.0;
const ADAPT: f32 = 0.7;
const HEADROOM: f32 = 6.0;
const BAND_GAMMA: f32 = 1.3;
const LEVEL_ATTACK: f32 = 2.0;
const LEVEL_RELEASE: f32 = 10.0;
const REL_TAU: f32 = 1.5;
const REL_SPAN: f32 = 12.0;
const SONG_SHARE: f32 = 0.15;
const RMS_WINDOW: usize = 2048;
const PULSE_ATTACK: f32 = 0.035;
const PULSE_FALL: f32 = 2.6;
pub const LEADERS: usize = 3;
pub const LEAD_MIN: f32 = 0.15;
const LEAD_RISE: f32 = 20.0;
const LEAD_FALL: f32 = 8.0;

pub struct Bands {
    ear: Ear,
    rate: u32,
    k0: [usize; CLASSES],
    k1: [usize; CLASSES],
    octaves: [f32; CLASSES],
    tilt: [f32; CLASSES],
    live: [bool; CLASSES],
    pub db: [f32; CLASSES],
    mean_db: [f32; CLASSES],
    have_mean: bool,
    level: f32,
    rms_mem: f32,
    pub target: [f32; CLASSES],
    loudness: f32,
}

impl Default for Bands {
    fn default() -> Self {
        Bands {
            ear: Ear::default(),
            rate: 0,
            k0: [0; CLASSES],
            k1: [0; CLASSES],
            octaves: [1.0; CLASSES],
            tilt: [0.0; CLASSES],
            live: [false; CLASSES],
            db: [-120.0; CLASSES],
            mean_db: [-120.0; CLASSES],
            have_mean: false,
            level: -30.0,
            rms_mem: -30.0,
            target: [0.0; CLASSES],
            loudness: 0.0,
        }
    }
}

impl Bands {
    fn layout(&mut self, rate: u32) {
        if rate == self.rate {
            return;
        }
        self.rate = rate;
        let df = rate as f32 / FFT_SIZE as f32;
        let top = top_of_range(rate);
        let bins = FFT_SIZE / 2 + 1;
        for c in 0..CLASSES {
            let lo = BAND_EDGES[c];
            let hi = BAND_EDGES[c + 1].min(top);
            self.live[c] = hi > lo * 1.05;
            if !self.live[c] {
                (self.k0[c], self.k1[c], self.octaves[c], self.tilt[c]) = (0, 0, 1.0, 0.0);
                continue;
            }
            let mut k0 = (lo / df).ceil() as usize;
            let mut k1 = ((hi / df).ceil() as usize).min(bins);
            if k1 <= k0 {
                k0 = (((lo * hi).sqrt() / df).round() as usize).min(bins - 2);
                k1 = k0 + 1;
            }
            self.k0[c] = k0;
            self.k1[c] = k1;
            self.octaves[c] = (hi / lo).log2().max(0.25);
            let octaves_from_1k = ((lo * hi).sqrt() / 1000.0).log2();
            self.tilt[c] = if octaves_from_1k > 0.0 { TILT_HI * octaves_from_1k } else { TILT_LO * octaves_from_1k };
        }
        self.have_mean = false;
    }

    pub fn update(&mut self, tap: &Tap, dt: f32, stale: bool) -> bool {
        self.layout(tap.rate().max(1));
        let quiet = stale || !self.ear.hears(tap);
        if quiet {
            self.target = [0.0; CLASSES];
            self.loudness = 0.0;
            self.have_mean = false;
            return true;
        }

        let tail = &self.ear.samples()[FFT_SIZE - RMS_WINDOW..];
        let rms = (tail.iter().map(|x| x * x).sum::<f32>() / RMS_WINDOW as f32).sqrt();
        let rms_db = 20.0 * (rms + 1.0e-7).log10();
        let tau = if rms_db > self.rms_mem { LEVEL_ATTACK } else { LEVEL_RELEASE };
        self.rms_mem += (rms_db - self.rms_mem) * (1.0 - (-dt / tau).exp());
        self.loudness = (0.72 + (rms_db - self.rms_mem) / 14.0).clamp(0.0, 1.0);

        let power = self.ear.power();
        let scale = 1.0 / (FFT_SIZE as f32 * 0.25).powi(2);
        for c in 0..CLASSES {
            self.db[c] = if self.live[c] {
                let sum: f32 = power[self.k0[c]..self.k1[c]].iter().sum();
                10.0 * (sum * scale / self.octaves[c] + 1.0e-12).log10() + self.tilt[c]
            } else {
                -120.0
            };
        }

        let mut sorted = self.db;
        sorted.sort_unstable_by(|a, b| b.total_cmp(a));
        let top = (sorted[0] + sorted[1]) / 2.0;
        let tau = if top > self.level { LEVEL_ATTACK } else { LEVEL_RELEASE };
        self.level += (top - self.level) * (1.0 - (-dt / tau).exp());
        let ceil = ADAPT * self.level.max(-45.0) + (1.0 - ADAPT) * ABS_CEIL + HEADROOM;
        let floor = ceil - SPAN_DB;

        if !self.have_mean {
            self.mean_db = self.db;
            self.have_mean = true;
        }
        let k = 1.0 - (-dt / REL_TAU).exp();
        for c in 0..CLASSES {
            self.mean_db[c] += (self.db[c] - self.mean_db[c]) * k;
            let level = ((self.db[c] - floor) / SPAN_DB).clamp(0.0, 1.0);
            let hit = (0.35 + (self.db[c] - self.mean_db[c]) / REL_SPAN).clamp(0.0, 1.0);
            self.target[c] = level.powf(BAND_GAMMA) * (0.55 + 0.45 * hit);
        }
        false
    }

    pub fn push(&self, pulse: &mut [f32; CLASSES], dt: f32) {
        let up = 1.0 - (-dt / PULSE_ATTACK).exp();
        for (pulse, target) in pulse.iter_mut().zip(&self.target) {
            let want = ((1.0 - SONG_SHARE) * target + SONG_SHARE * self.loudness).clamp(0.0, 1.0);
            *pulse = if want > *pulse { *pulse + (want - *pulse) * up } else { want.max(*pulse - PULSE_FALL * dt) };
        }
    }
}

pub fn loudest(pulse: &[f32; CLASSES]) -> [bool; CLASSES] {
    let mut order: [usize; CLASSES] = std::array::from_fn(|c| c);
    order.sort_by(|&a, &b| pulse[b].total_cmp(&pulse[a]));
    let mut leading = [false; CLASSES];
    for &c in &order[..LEADERS] {
        leading[c] = pulse[c] >= LEAD_MIN;
    }
    leading
}

pub fn ease_leads(lead: &mut [f32; CLASSES], leading: &[bool; CLASSES], dt: f32) {
    for (lead, &leads) in lead.iter_mut().zip(leading) {
        let (to, rate) = if leads { (1.0, LEAD_RISE) } else { (0.0, LEAD_FALL) };
        *lead += (to - *lead) * (1.0 - (-rate * dt).exp());
    }
}

const TEMPO_RATE: f32 = 30.0;
const TEMPO_WINDOW: usize = 180;
const TEMPO_EVERY: f32 = 0.5;
const BPM_LOW: f32 = 70.0;
const BPM_HIGH: f32 = 180.0;
const TEMPO_CLEAR: f32 = 0.20;
pub const BPM_REF: f32 = 120.0;
const PACE_MIN: f32 = 0.5;
const PACE_MAX: f32 = 1.8;
const PACE_TAU: f32 = 2.5;

pub struct Tempo {
    prev: [f32; CLASSES],
    primed: bool,
    flux: VecDeque<f32>,
    pending: f32,
    owed: f32,
    since: f32,
    pub bpm: f32,
    pub pace: f32,
}

impl Default for Tempo {
    fn default() -> Self {
        Tempo { prev: [0.0; CLASSES], primed: false, flux: VecDeque::with_capacity(TEMPO_WINDOW), pending: 0.0, owed: 0.0, since: 0.0, bpm: 0.0, pace: 1.0 }
    }
}

impl Tempo {
    pub fn update(&mut self, dt: f32, db: &[f32; CLASSES], quiet: bool, silent: bool) {
        if silent {
            self.flux.clear();
        }
        let onset = if quiet || !self.primed { 0.0 } else { db.iter().zip(&self.prev).map(|(d, p)| (d - p).clamp(0.0, 12.0)).sum::<f32>() / CLASSES as f32 };
        self.primed = !quiet;
        self.prev = *db;
        self.pending = self.pending.max(onset);
        self.owed += dt * TEMPO_RATE;
        let n = (self.owed.floor() as usize).min(8);
        self.owed = (self.owed - self.owed.floor()).min(1.0);
        for _ in 0..n {
            if self.flux.len() == TEMPO_WINDOW {
                self.flux.pop_front();
            }
            self.flux.push_back(self.pending);
            self.pending = 0.0;
        }
        self.since += dt;
        if self.since >= TEMPO_EVERY {
            self.since = 0.0;
            self.estimate();
        }
        self.pace += (pace_for(self.bpm) - self.pace) * (1.0 - (-dt / PACE_TAU).exp());
    }

    fn at(r: &[f32], lag: f32) -> f32 {
        let (i, f) = (lag.floor() as usize, lag.fract());
        match (r.get(i), r.get(i + 1)) {
            (Some(a), Some(b)) => a + (b - a) * f,
            (Some(a), None) => *a,
            _ => 0.0,
        }
    }

    fn estimate(&mut self) {
        let n = self.flux.len();
        if n < TEMPO_WINDOW / 2 {
            return;
        }
        let mean = self.flux.iter().sum::<f32>() / n as f32;
        let x: Vec<f32> = self.flux.iter().map(|v| v - mean).collect();
        let r0 = x.iter().map(|v| v * v).sum::<f32>() / n as f32;
        if r0 < 0.05 {
            return;
        }
        let longest = (2.0 * 60.0 * TEMPO_RATE / BPM_LOW).ceil() as usize + 2;
        let r: Vec<f32> =
            (0..=longest.min(n - 1)).map(|lag| x[..n - lag].iter().zip(&x[lag..]).map(|(a, b)| a * b).sum::<f32>() / (n - lag) as f32 / r0).collect();
        let mut best = (0.0f32, 0.0f32);
        let mut bpm = BPM_LOW;
        while bpm <= BPM_HIGH {
            let lag = 60.0 * TEMPO_RATE / bpm;
            let score = Self::at(&r, lag) + 0.5 * Self::at(&r, 2.0 * lag);
            if score > best.0 {
                best = (score, bpm);
            }
            bpm += 0.5;
        }
        if best.1 > 0.0 && Self::at(&r, 60.0 * TEMPO_RATE / best.1) >= TEMPO_CLEAR {
            self.bpm = best.1;
        }
    }
}

fn pace_for(bpm: f32) -> f32 {
    if bpm <= 0.0 { 1.0 } else { (bpm / BPM_REF).clamp(PACE_MIN, PACE_MAX) }
}
