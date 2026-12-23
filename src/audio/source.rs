use std::path::Path;

use anyhow::{Result, anyhow};
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{Fft, FixedSync, Resampler, WindowFunction};

use super::{ReplayGain, TrackMeta};
use crate::decode::{self, Backend, Gain};
use crate::fsx;

pub(super) struct Source {
    backend: Box<dyn Backend>,
    pub(super) duration: f64,
    pub(super) meta: TrackMeta,
    resampler: Option<Fft<f32>>,
    pending: [Vec<f32>; 2],
    resampled: [Vec<f32>; 2],
    pub(super) in_rate: u32,
    out_rate: u32,
    skip: usize,
    fed: u64,
    emitted: u64,
    finished: bool,
    ended: bool,
    own: u64,
    pub(super) tail: Vec<f32>,
    pub(super) carry: Vec<f32>,
    pub(super) gain: Gain,
    level: Option<f32>,
}

const CHUNK: usize = 1024;

const SLOWEST_RATE: u32 = 1_000;
const LONGEST_STEP: u32 = 400_000;

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

pub(super) fn resampler(from: u32, to: u32) -> Result<Option<Fft<f32>>> {
    if from == to {
        return Ok(None);
    }
    if from < SLOWEST_RATE || from / gcd(from, to) > LONGEST_STEP {
        return Err(anyhow!("bad sample rate: {from} Hz"));
    }
    let (from, to) = (from as usize, to as usize);
    Ok(Some(Fft::new_custom(from, to, CHUNK, 2, 2, WindowFunction::BlackmanHarris2, FixedSync::Input)?))
}

impl Source {
    pub(super) fn open(path: &Path, out_rate: u32) -> Result<Source> {
        let o = decode::open(path)?;
        let mut meta = o.meta;
        if meta.title.is_empty() {
            meta.title = fsx::title_from_path(path);
        }
        let resampler = resampler(o.rate, out_rate)?;
        let skip = resampler.as_ref().map_or(0, |rs| rs.output_delay());
        Ok(Source {
            backend: o.backend,
            duration: o.duration,
            meta,
            resampler,
            pending: [Vec::new(), Vec::new()],
            resampled: [Vec::new(), Vec::new()],
            in_rate: o.rate,
            out_rate,
            skip,
            fed: 0,
            emitted: 0,
            finished: false,
            ended: false,
            own: 0,
            tail: Vec::new(),
            carry: Vec::new(),
            gain: o.gain,
            level: None,
        })
    }

    pub(super) fn apply_gain(&mut self, frames: &mut [f32], mode: ReplayGain) {
        let target = mode.factor(&self.gain);
        let from = self.level.replace(target).unwrap_or(target);
        if from == 1.0 && target == 1.0 {
            return;
        }
        let n = (frames.len() / 2).max(1) as f32;
        for (i, f) in frames.chunks_exact_mut(2).enumerate() {
            let g = if from == target { target } else { from + (target - from) * (i as f32 + 1.0) / n };
            f[0] *= g;
            f[1] *= g;
        }
    }

    pub(super) fn made_nothing(&self) -> bool {
        self.own == 0
    }

    fn expected(&self) -> u64 {
        (self.fed as u128 * self.out_rate as u128 + self.in_rate as u128 / 2) as u64 / self.in_rate as u64
    }

    fn take(&mut self, l: &[f32], r: &[f32], finish: bool, out: &mut Vec<f32>) {
        let limit = if finish { self.expected() } else { u64::MAX };
        for (&l, &r) in l.iter().zip(r) {
            if self.skip > 0 {
                self.skip -= 1;
            } else if self.emitted < limit {
                out.extend([l, r]);
                self.emitted += 1;
            } else {
                self.tail.extend([l, r]);
            }
        }
    }

    fn mix_carry(&mut self, out: &mut [f32]) {
        let n = self.carry.len().min(out.len());
        for (o, c) in out.iter_mut().zip(&self.carry[..n]) {
            *o += c;
        }
        self.carry.drain(..n);
    }

    #[cfg(test)]
    pub(super) fn next_frames(&mut self) -> Option<Vec<f32>> {
        self.next_block().or_else(|| self.flush())
    }

    pub(super) fn next_block(&mut self) -> Option<Vec<f32>> {
        while !self.ended {
            let [l, r] = &mut self.pending;
            let before = l.len();
            let more = self.backend.read(l, r);
            let got = (self.pending[0].len() - before) as u64;
            self.fed += got;
            self.own += got;
            self.ended = !more;
            let mut out = self.drain(false);
            if !out.is_empty() {
                self.mix_carry(&mut out);
                return Some(out);
            }
        }
        None
    }

    pub(super) fn can_hand_to(&self, next: &Source) -> bool {
        self.ended && !self.finished && self.resampler.is_some() && next.resampler.is_some() && self.in_rate == next.in_rate
    }

    pub(super) fn adopt(&mut self, prev: &mut Source) -> u64 {
        let left = prev.expected().saturating_sub(prev.emitted);
        self.resampler = prev.resampler.take();
        self.pending = std::mem::take(&mut prev.pending);
        self.skip = prev.skip;
        self.fed = prev.fed;
        self.emitted = prev.emitted;
        self.carry = std::mem::take(&mut prev.carry);
        self.level = prev.level;
        prev.finished = true;
        left
    }

    fn drain(&mut self, finish: bool) -> Vec<f32> {
        let mut out = Vec::new();
        if self.resampler.is_some() {
            while self.resample(finish, &mut out) {}
            return out;
        }
        let [l, r] = &mut self.pending;
        out.reserve(l.len() * 2);
        out.extend(l.iter().zip(r.iter()).flat_map(|(&l, &r)| [l, r]));
        self.emitted += l.len() as u64;
        l.clear();
        r.clear();
        out
    }

    fn resample(&mut self, finish: bool, out: &mut Vec<f32>) -> bool {
        let expected = self.expected();
        let Some(rs) = self.resampler.as_mut() else { return false };
        let need = rs.input_frames_next();
        let have = self.pending[0].len();
        if have < need {
            let through = have == 0 && self.emitted >= expected && self.tail.len() >= 2 * rs.output_delay();
            if !finish || through {
                return false;
            }
            for plane in &mut self.pending {
                plane.resize(need, 0.0);
            }
        }
        let made = rs.output_frames_next();
        let mut res = std::mem::take(&mut self.resampled);
        for plane in &mut res {
            plane.resize(made, 0.0);
        }
        let input = SequentialSliceOfVecs::new(&self.pending[..], 2, need);
        let output = SequentialSliceOfVecs::new_mut(&mut res[..], 2, made);
        let done = match (input, output) {
            (Ok(input), Ok(mut output)) => rs.process_into_buffer(&input, &mut output, None).map_err(|e| e.to_string()),
            (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
        };
        let frames = match done {
            Ok((_, frames)) => frames,
            Err(e) => {
                debug_assert!(false, "resampler: {e}");
                for plane in &mut res {
                    plane.fill(0.0);
                }
                made
            }
        };
        self.take(&res[0][..frames], &res[1][..frames], finish, out);
        self.resampled = res;
        for plane in &mut self.pending {
            plane.drain(..need);
        }
        true
    }

    pub(super) fn flush(&mut self) -> Option<Vec<f32>> {
        if self.finished {
            return None;
        }
        let mut out = self.drain(true);
        self.finished = true;
        if let Some(rs) = &self.resampler {
            let keep = self.tail.len().min(2 * rs.output_delay());
            self.tail.truncate(keep);
        }
        self.mix_carry(&mut out);
        (!out.is_empty()).then_some(out)
    }

    pub(super) fn seek(&mut self, seconds: f64) -> f64 {
        let actual = self.backend.seek(seconds);
        self.pending[0].clear();
        self.pending[1].clear();
        if let Some(rs) = self.resampler.as_mut() {
            rs.reset();
            self.skip = rs.output_delay();
        }
        self.fed = 0;
        self.emitted = 0;
        self.finished = false;
        self.ended = false;
        self.own = 1;
        self.tail.clear();
        self.carry.clear();
        actual
    }
}
