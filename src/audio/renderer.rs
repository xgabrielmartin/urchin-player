use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::Shared;
use crate::eq::{Filter, Processor};
use crate::lock::Lock;
use crate::ring::Ring;

pub(super) struct Renderer {
    shared: Arc<Shared>,
    ring: Arc<Ring>,
    channels: usize,
    eq: EqState,
    gain: f32,
    ease: f32,
}

struct EqState {
    proc: Processor,
    slots: Vec<(u64, Filter)>,
    cut: bool,
    version: Option<u64>,
    enabled: bool,
    slot: Option<usize>,
    flat: Filter,
}

const MAX_SLOTS: usize = 16;

impl EqState {
    fn new() -> EqState {
        EqState {
            proc: Processor::new(Filter::flat()),
            slots: Vec::with_capacity(MAX_SLOTS),
            cut: false,
            version: None,
            enabled: false,
            slot: None,
            flat: Filter::flat(),
        }
    }

    fn refresh(&mut self, shared: &Shared) {
        let Some(state) = shared.eq.if_free() else { return };
        if self.version == Some(state.version) {
            return;
        }
        self.version = Some(state.version);
        self.enabled = state.enabled;
        self.slots.clear();
        self.slots.extend(state.slots.iter().take(MAX_SLOTS).map(|s| (s.start, s.filter)));
        self.cut = state.slots.len() > MAX_SLOTS;
        self.slot = None;
    }

    #[inline]
    fn select(&mut self, pos: u64) {
        let mut idx = self.slot.unwrap_or(0);
        while idx + 1 < self.slots.len() && self.slots[idx + 1].0 <= pos {
            idx += 1;
        }
        if self.slot != Some(idx) {
            self.slot = Some(idx);
            let filter = match self.slots.get(idx) {
                Some((_, f)) if self.enabled => *f,
                _ => self.flat,
            };
            self.proc.set_filter(&filter);
            if self.cut && idx + 1 == self.slots.len() {
                self.version = None;
            }
        }
    }
}

impl Renderer {
    pub(super) fn new(shared: Arc<Shared>, ring: Arc<Ring>, channels: usize, rate: u32) -> Renderer {
        let gain = Renderer::target_gain(&shared);
        Renderer { shared, ring, channels: channels.max(1), eq: EqState::new(), gain, ease: 1.0 - (-1.0 / (0.005 * rate as f32)).exp() }
    }

    fn target_gain(shared: &Shared) -> f32 {
        let volume = f32::from_bits(shared.volume.load(Ordering::Relaxed));
        volume * volume
    }

    pub(super) fn fill<T: cpal::SizedSample + cpal::FromSample<f32>>(&mut self, out: &mut [T]) {
        let Renderer { shared, ring, channels, eq, gain, ease } = self;
        eq.refresh(shared);
        let target = Renderer::target_gain(shared);
        let paused = shared.paused.load(Ordering::Relaxed);
        let mut reader = if paused { None } else { ring.reader() };
        if !paused && reader.is_none() {
            shared.gate_busy.fetch_add(1, Ordering::Relaxed);
        }
        let mut dry = 0u64;
        let mut tap = shared.tap.writer();
        let first = shared.consumed.load(Ordering::Relaxed);
        let mut pos = first;
        for frame in out.chunks_mut(*channels) {
            let (l, r) = if let Some((l, r)) = reader.as_mut().and_then(|r| r.pop()) {
                eq.select(pos);
                pos += 1;
                let (l, r) = eq.proc.process(l, r);
                tap.push_stereo((l + r) * 0.5, l, r);
                *gain += (target - *gain) * *ease;
                (l * *gain, r * *gain)
            } else {
                if reader.is_some() {
                    dry += 1;
                }
                tap.push(0.0);
                (0.0, 0.0)
            };
            match frame {
                [mono] => *mono = T::from_sample((l + r) * 0.5),
                _ => {
                    for (c, s) in frame.iter_mut().enumerate() {
                        *s = T::from_sample(match c {
                            0 => l,
                            1 => r,
                            _ => 0.0,
                        });
                    }
                }
            }
        }
        shared.consumed.fetch_add(pos - first, Ordering::Relaxed);
        if dry > 0 {
            shared.starved.fetch_add(dry, Ordering::Relaxed);
        }
        drop(reader);
    }
}
