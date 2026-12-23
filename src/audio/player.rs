use std::cmp::Ordering::{Equal, Greater, Less};
use std::collections::{HashMap, VecDeque};
use std::f32::consts::FRAC_PI_2;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::source::Source;
use super::{Cmd, EqSlot, Repeat, Shared, State, TrackMeta, song_name};
use crate::decode;
use crate::eq::Filter;
use crate::fsx;
use crate::lock::Lock;
use crate::queue;
use crate::ring::Ring;
use crate::trace::{self, tlog};

pub(super) struct Marker {
    pub(super) start: u64,
    pub(super) index: Option<usize>,
    base: f64,
    duration: f64,
    meta: TrackMeta,
}

pub(super) struct Resume {
    index: usize,
    seconds: f64,
    saved: bool,
    meta: Option<TrackMeta>,
    duration: f64,
}

impl Resume {
    fn saved(queue: &[PathBuf], index: usize, seconds: f64) -> Resume {
        let (meta, duration) = match decode::open(&queue[index]) {
            Ok(o) => {
                let mut meta = o.meta;
                if meta.title.is_empty() {
                    meta.title = fsx::title_from_path(&queue[index]);
                }
                (Some(meta), o.duration)
            }
            Err(_) => (None, 0.0),
        };
        Resume { index, seconds, saved: true, meta, duration }
    }
}

pub(super) struct Player {
    pub(super) shared: Arc<Shared>,
    pub(super) out_rate: u32,
    pub(super) ring: Arc<Ring>,
    pub(super) queue: Arc<Vec<PathBuf>>,
    decoding: Option<usize>,
    pub(super) source: Option<Source>,
    produced: u64,
    staged: Vec<f32>,
    staged_pos: usize,
    markers: VecDeque<Marker>,
    pub(super) active: bool,
    pub(super) error: Option<String>,
    pub(super) repeat: Repeat,
    misses: usize,
    device: String,
    plays: u64,
    pub(super) lost: Option<Resume>,
    next_run: usize,
    last_audible: Option<usize>,
    hold: Vec<f32>,
    fade: Vec<f32>,
    fade_at: usize,
    last_fade: Option<(u64, Vec<f32>)>,
}

pub(super) fn new_ring(rate: u32) -> Arc<Ring> {
    Arc::new(Ring::new(rate as usize))
}

impl Player {
    pub(super) fn new(shared: Arc<Shared>, out_rate: u32) -> Player {
        Player {
            shared,
            out_rate,
            ring: new_ring(out_rate),
            queue: Arc::new(Vec::new()),
            decoding: None,
            source: None,
            produced: 0,
            staged: Vec::new(),
            staged_pos: 0,
            markers: VecDeque::new(),
            active: false,
            error: None,
            repeat: Repeat::Off,
            misses: 0,
            device: String::new(),
            plays: 0,
            lost: None,
            next_run: 0,
            last_audible: None,
            hold: Vec::new(),
            fade: Vec::new(),
            fade_at: 0,
            last_fade: None,
        }
    }

    fn clear_buffer(&mut self) {
        self.ring.clear();
        self.staged.clear();
        self.staged_pos = 0;
        self.produced = self.shared.consumed.load(Ordering::Relaxed);
        self.markers.clear();
        self.hold.clear();
        self.fade.clear();
        self.fade_at = 0;
        self.last_fade = None;
        self.edit_slots(VecDeque::clear);
    }

    fn edit_slots(&self, edit: impl FnOnce(&mut VecDeque<EqSlot>)) {
        let mut eq = self.shared.eq.locked();
        edit(&mut eq.slots);
        eq.version += 1;
    }

    fn start_last_slot_at(&self, start: u64) {
        self.edit_slots(|slots| {
            if let Some(slot) = slots.back_mut() {
                slot.start = start;
            }
        });
    }

    fn push_eq_slot(&self, index: usize) {
        let song = self.queue[index].clone();
        let curve = self.shared.store.locked().get(&song);
        let filter = Filter::compile(&curve, self.out_rate);
        self.edit_slots(|slots| slots.push_back(EqSlot { start: self.produced, song, filter }));
    }

    fn step(&self, index: usize) -> Option<usize> {
        if index + 1 < self.queue.len() {
            Some(index + 1)
        } else if self.repeat == Repeat::All && !self.queue.is_empty() {
            Some(0)
        } else {
            None
        }
    }

    fn follower(&self, index: usize) -> Option<usize> {
        match self.repeat {
            Repeat::One => Some(index),
            Repeat::Off | Repeat::All => self.step(index),
        }
    }

    fn open_from(&mut self, mut index: usize) -> bool {
        while index < self.queue.len() && self.misses < self.queue.len() {
            let began = Instant::now();
            let opened = Source::open(&self.queue[index], self.out_rate);
            if trace::on() {
                let ms = began.elapsed().as_millis();
                let ahead = self.ring.len() as f64 / self.out_rate.max(1) as f64;
                match &opened {
                    Ok(src) => tlog!(
                        "open song {}: {} ({:.1} s, {} Hz) took {ms} ms, {ahead:.2} s already in the buffer{}",
                        index + 1,
                        song_name(&self.queue[index]),
                        src.duration,
                        src.in_rate,
                        if ms > 150 { "  <-- SLOW" } else { "" }
                    ),
                    Err(e) => tlog!("open song {}: {} FAILED after {ms} ms: {e}", index + 1, song_name(&self.queue[index])),
                }
            }
            match opened {
                Ok(src) => {
                    self.decoding = Some(index);
                    self.mark(index, &src);
                    self.source = Some(src);
                    self.error = None;
                    return true;
                }
                Err(e) => {
                    self.error = Some(format!("can't play {}: {e}", song_name(&self.queue[index])));
                    self.misses += 1;
                    match self.step(index) {
                        Some(next) => index = next,
                        None => break,
                    }
                }
            }
        }
        self.source = None;
        false
    }

    fn mark(&mut self, index: usize, src: &Source) {
        self.markers.push_back(Marker { start: self.produced, index: Some(index), base: 0.0, duration: src.duration, meta: src.meta.clone() });
        self.push_eq_slot(index);
    }

    pub(super) fn start(&mut self, queue: Vec<PathBuf>, index: usize) {
        self.queue = Arc::new(queue);
        self.start_at(index);
    }

    fn start_at(&mut self, index: usize) {
        self.misses = 0;
        self.clear_buffer();
        self.shared.paused.store(false, Ordering::Relaxed);
        self.active = self.open_from(index);
    }

    fn stop(&mut self) {
        self.active = false;
        self.source = None;
        self.lost = None;
        self.clear_buffer();
    }

    fn restart_at(&mut self, index: usize, seconds: f64) -> bool {
        self.misses = 0;
        self.clear_buffer();
        if !self.open_from(index) {
            return false;
        }
        if self.decoding == Some(index) {
            self.seek_source(seconds);
        }
        true
    }

    fn seek_source(&mut self, seconds: f64) {
        if let (Some(src), Some(m)) = (self.source.as_mut(), self.markers.back_mut()) {
            m.base = src.seek(seconds);
        }
    }

    pub(super) fn audible(&self) -> Option<&Marker> {
        let consumed = self.shared.consumed.load(Ordering::Relaxed);
        self.markers.iter().rev().find(|m| m.start <= consumed).or(self.markers.front())
    }

    pub(super) fn audible_index(&self) -> Option<usize> {
        self.audible()?.index
    }

    fn position_in(&self, m: &Marker) -> f64 {
        let consumed = self.shared.consumed.load(Ordering::Relaxed);
        let played = consumed.saturating_sub(m.start) as f64 / self.out_rate as f64;
        (m.base + played).min(if m.duration > 0.0 { m.duration } else { f64::MAX })
    }

    pub(super) fn position(&self) -> Option<f64> {
        self.audible().map(|m| self.position_in(m))
    }

    pub(super) fn seek(&mut self, seconds: f64) {
        let Some(index) = self.audible_index() else { return };
        self.clear_buffer();
        match self.source.take().filter(|_| self.decoding == Some(index)) {
            Some(src) => {
                self.mark(index, &src);
                self.source = Some(src);
            }
            None => {
                if !self.open_from(index) {
                    return;
                }
            }
        }
        self.seek_source(seconds);
    }

    pub(super) fn fill(&mut self) -> bool {
        if !self.active {
            return false;
        }
        if self.staged_pos < self.staged.len() {
            self.staged_pos += self.ring.push(&self.staged[self.staged_pos..]) * 2;
            if self.staged_pos < self.staged.len() {
                return false;
            }
            self.staged.clear();
            self.staged_pos = 0;
            return true;
        }
        if self.ring.len() as u64 > self.out_rate as u64 {
            return false;
        }
        let Some(src) = self.source.as_mut() else { return false };
        match src.next_block() {
            Some(mut frames) => {
                src.apply_gain(&mut frames, self.shared.replaygain());
                self.put(frames);
            }
            None => self.next_song(),
        }
        true
    }

    fn crossfade_frames(&self) -> usize {
        (self.shared.crossfade_ms.load(Ordering::Relaxed) as u64 * self.out_rate as u64 / 1000) as usize
    }

    fn put(&mut self, mut frames: Vec<f32>) {
        if frames.is_empty() {
            return;
        }
        self.misses = 0;
        self.mix_fade(&mut frames);
        let mut keep = self.crossfade_frames() * 2;
        if keep > 0 && self.hold.is_empty() && self.far_from_end(frames.len() / 2) {
            keep = 0;
        }
        if keep == 0 && self.hold.is_empty() {
            self.emit(frames);
            return;
        }
        self.hold.extend(frames);
        if self.hold.len() > keep {
            let out: Vec<f32> = self.hold.drain(..self.hold.len() - keep).collect();
            self.emit(out);
        }
    }

    fn far_from_end(&self, more: usize) -> bool {
        let Some(m) = self.markers.back().filter(|m| m.index == self.decoding && m.duration > 0.0) else { return false };
        let done = m.base + (self.produced + more as u64).saturating_sub(m.start) as f64 / self.out_rate as f64;
        let fade = self.shared.crossfade_ms.load(Ordering::Relaxed) as f64 / 1000.0;
        m.duration - done > fade + 2.0
    }

    fn release_hold(&mut self) {
        if !self.hold.is_empty() {
            let held = std::mem::take(&mut self.hold);
            self.emit(held);
        }
    }

    fn mix_fade(&mut self, frames: &mut [f32]) {
        let total = self.fade.len() / 2;
        if total == 0 {
            return;
        }
        for f in frames.chunks_exact_mut(2) {
            if self.fade_at >= total {
                break;
            }
            let t = (self.fade_at as f32 + 0.5) / total as f32;
            let g = (t * FRAC_PI_2).sin();
            f[0] = f[0] * g + self.fade[2 * self.fade_at];
            f[1] = f[1] * g + self.fade[2 * self.fade_at + 1];
            self.fade_at += 1;
        }
        if self.fade_at >= total {
            self.fade = Vec::new();
            self.fade_at = 0;
        }
    }

    fn begin_fade(&mut self, end: &[f32]) {
        let n = end.len() / 2;
        self.fade.clear();
        self.fade.reserve(end.len());
        for (i, f) in end.chunks_exact(2).enumerate() {
            let t = (i as f32 + 0.5) / n as f32;
            let g = (t * FRAC_PI_2).cos();
            self.fade.push(f[0] * g);
            self.fade.push(f[1] * g);
        }
        self.fade_at = 0;
        self.start_last_slot_at(self.produced + n as u64 / 2);
    }

    fn cross_to(&mut self, mut prev: Source, next: Option<usize>) {
        if let Some(mut frames) = prev.flush() {
            prev.apply_gain(&mut frames, self.shared.replaygain());
            self.put(frames);
        }
        if !self.fade.is_empty() {
            let rest = vec![0.0; self.fade.len() - 2 * self.fade_at];
            self.put(rest);
        }
        let end = self.take_end();
        if next.is_some_and(|i| self.open_from(i)) {
            self.begin_fade(&end);
            self.last_fade = Some((self.produced, end));
        } else {
            self.last_fade = None;
            self.emit(end);
        }
    }

    fn take_end(&mut self) -> Vec<f32> {
        let start = self.markers.back().map_or(self.produced, |m| m.start);
        let held = self.hold.len() / 2;
        let out_already = self.produced.saturating_sub(start) as usize;
        let on_its_own = (out_already + held).min(self.crossfade_frames()) / 2;
        let still_due = on_its_own.saturating_sub(out_already).min(held);
        if still_due > 0 {
            let due: Vec<f32> = self.hold.drain(..2 * still_due).collect();
            self.emit(due);
        }
        std::mem::take(&mut self.hold)
    }

    fn emit(&mut self, frames: Vec<f32>) {
        self.produced += frames.len() as u64 / 2;
        self.misses = 0;
        if self.staged_pos < self.staged.len() {
            self.staged.extend(frames);
            return;
        }
        let n = self.ring.push(&frames);
        if n * 2 < frames.len() {
            self.staged = frames;
            self.staged_pos = n * 2;
        }
    }

    fn next_song(&mut self) {
        let Some(mut prev) = self.source.take() else { return };
        if trace::on()
            && let Some(m) = self.markers.back().filter(|m| m.index == self.decoding)
        {
            let made = self.produced + (self.hold.len() / 2) as u64;
            let done = m.base + made.saturating_sub(m.start) as f64 / self.out_rate.max(1) as f64;
            let name = self.decoding.and_then(|i| self.queue.get(i)).map(|p| song_name(p)).unwrap_or_default();
            let early = m.duration > 0.0 && m.duration - done > 2.0;
            tlog!(
                "decoder finished song {}: {name} at {done:.1} s of {:.1} s{}",
                self.decoding.map_or(0, |i| i + 1),
                m.duration,
                if early { "  <-- ENDED EARLY" } else { "" }
            );
        }
        let next = if prev.made_nothing() {
            self.misses += 1;
            self.decoding.and_then(|i| self.step(i))
        } else {
            self.decoding.and_then(|i| self.follower(i))
        };
        if self.crossfade_frames() > 0 {
            self.cross_to(prev, next);
            return;
        }
        self.release_hold();
        self.last_fade = None;
        let opened = next.is_some_and(|i| self.open_from(i));
        let before = self.produced;
        let start = match self.source.as_mut().filter(|src| prev.can_hand_to(src)) {
            Some(src) => before + src.adopt(&mut prev),
            None => {
                if let Some(mut frames) = prev.flush() {
                    prev.apply_gain(&mut frames, self.shared.replaygain());
                    self.put(frames);
                }
                if let Some(src) = self.source.as_mut() {
                    src.carry = std::mem::take(&mut prev.tail);
                }
                self.produced
            }
        };
        if !opened || start == before {
            return;
        }
        if let Some(m) = self.markers.back_mut() {
            m.start = start;
        }
        self.start_last_slot_at(start);
        let mode = self.shared.replaygain();
        while self.produced < start {
            let Some(src) = self.source.as_mut() else { break };
            match src.next_block() {
                Some(mut frames) => {
                    src.apply_gain(&mut frames, mode);
                    self.put(frames);
                }
                None => break,
            }
        }
    }

    fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
        self.reselect_follower();
    }

    fn reselect_follower(&mut self) {
        if !self.active {
            return;
        }
        let ring = self.ring.clone();
        let decision = ring.exclusive(|waiting| -> Option<(u64, Option<usize>)> {
            let consumed = self.shared.consumed.load(Ordering::Relaxed);
            let follower = self.follower(self.audible_index()?);
            let cut = match self.markers.iter().find(|m| m.start > consumed) {
                Some(next) if next.index.is_none() || next.index != follower => next.start,
                None if self.source.is_none() && follower.is_some() => self.produced,
                _ => return None,
            };
            if cut < consumed + waiting.len() as u64 {
                waiting.truncate((cut - consumed) as usize);
            }
            Some((cut, follower))
        });
        let Some((cut, follower)) = decision else { return };
        let staged_frames = ((self.staged.len() - self.staged_pos) / 2) as u64;
        let ring_end = self.produced - staged_frames;
        if cut >= ring_end {
            self.staged.truncate(self.staged_pos + 2 * (cut - ring_end) as usize);
        } else {
            self.staged.clear();
        }
        if self.staged_pos >= self.staged.len() {
            self.staged.clear();
            self.staged_pos = 0;
        }
        self.produced = cut;
        self.markers.retain(|m| m.start < cut);
        self.edit_slots(|slots| slots.retain(|s| s.start < cut));
        self.source = None;
        self.hold.clear();
        self.fade.clear();
        self.fade_at = 0;
        let redo = self.last_fade.take().filter(|(at, _)| *at == cut).map(|(_, end)| end);
        let opened = follower.is_some_and(|next| self.open_from(next));
        if let Some(end) = redo {
            if opened {
                self.begin_fade(&end);
                self.last_fade = Some((cut, end));
            } else {
                self.emit(end);
            }
        }
    }

    fn current_index(&self) -> Option<usize> {
        if self.active { self.audible_index() } else { self.lost.as_ref().map(|r| r.index) }
    }

    fn edit_queue(&mut self, queue: Vec<PathBuf>, moved: &dyn Fn(usize) -> Option<usize>) {
        self.queue = Arc::new(queue);
        for m in &mut self.markers {
            m.index = m.index.and_then(moved);
        }
        self.decoding = self.decoding.and_then(moved);
        if let Some(r) = self.lost.as_mut() {
            r.index = moved(r.index).unwrap_or(0).min(self.queue.len().saturating_sub(1));
        }
        self.reselect_follower();
        self.decoding = self.decoding.or_else(|| self.audible_index());
        self.last_audible = if self.active { self.audible_index() } else { None };
    }

    fn enqueue(&mut self, paths: Vec<PathBuf>, next: bool, can_start: bool) {
        if paths.is_empty() {
            return;
        }
        let n = paths.len();
        let len = self.queue.len();
        let current = self.current_index();
        let at = match current {
            Some(c) if next => (c + 1 + self.next_run).min(len),
            _ => len,
        };
        if next && current.is_some() {
            self.next_run += n;
        }
        let mut queue = (*self.queue).clone();
        queue.splice(at..at, paths);
        let moved = move |i: usize| Some(if i >= at { i + n } else { i });
        let idle = !self.active && self.lost.is_none();
        self.edit_queue(queue, &moved);
        if idle && can_start {
            self.next_run = 0;
            self.start_at(at);
        }
    }

    fn jump(&mut self, index: usize, song: &Path) {
        if self.queue.get(index).map(PathBuf::as_path) != Some(song) {
            return;
        }
        self.next_run = 0;
        self.start_at(index);
    }

    fn remove(&mut self, index: usize, song: &Path) {
        if self.queue.get(index).map(PathBuf::as_path) != Some(song) {
            return;
        }
        let current = self.current_index();
        let mut queue = (*self.queue).clone();
        queue.remove(index);
        if current == Some(index) {
            self.next_run = 0;
            let after = if index < queue.len() {
                Some(index)
            } else if self.repeat == Repeat::All && !queue.is_empty() {
                Some(0)
            } else {
                None
            };
            let paused = self.shared.paused.load(Ordering::Relaxed);
            self.queue = Arc::new(queue);
            if self.active {
                match after {
                    Some(i) => {
                        self.start_at(i);
                        self.shared.paused.store(paused, Ordering::Relaxed);
                    }
                    None => self.stop(),
                }
            } else {
                let saved = self.lost.as_ref().is_some_and(|r| r.saved);
                self.lost = after.map(|index| Resume { saved, ..Resume::saved(&self.queue, index, 0.0) });
            }
            self.last_audible = None;
            return;
        }
        if let Some(c) = current
            && index > c
            && index <= c + self.next_run
        {
            self.next_run -= 1;
        }
        let moved = move |i: usize| match i.cmp(&index) {
            Less => Some(i),
            Equal => None,
            Greater => Some(i - 1),
        };
        self.edit_queue(queue, &moved);
    }

    fn move_song(&mut self, from: usize, to: usize, song: &Path) {
        if from == to || to >= self.queue.len() || self.queue.get(from).map(PathBuf::as_path) != Some(song) {
            return;
        }
        self.next_run = 0;
        let mut queue = (*self.queue).clone();
        let item = queue.remove(from);
        queue.insert(to, item);
        let moved = move |i: usize| {
            Some(if i == from {
                to
            } else if from < to && i > from && i <= to {
                i - 1
            } else if to < from && i >= to && i < from {
                i + 1
            } else {
                i
            })
        };
        self.edit_queue(queue, &moved);
    }

    fn clear(&mut self) {
        self.next_run = 0;
        let keep = self.current_index();
        let queue = keep.map(|c| vec![self.queue[c].clone()]).unwrap_or_default();
        self.edit_queue(queue, &move |i| (Some(i) == keep).then_some(0));
    }

    fn shuffle_upcoming(&mut self, seed: u64) {
        let from = self.current_index().map_or(0, |c| c + 1);
        if self.queue.len().saturating_sub(from) < 2 {
            return;
        }
        let mut order: Vec<usize> = (0..self.queue.len() - from).collect();
        queue::shuffle(&mut order, seed);
        self.put_upcoming(from, &order);
    }

    fn reorder(&mut self, upcoming: &[PathBuf], order: &[usize]) {
        let from = self.current_index().map_or(0, |c| c + 1);
        let now = self.queue.get(from..).unwrap_or_default();
        let mut check: Vec<usize> = order.to_vec();
        check.sort_unstable();
        if now != upcoming || check.iter().copied().ne(0..upcoming.len()) {
            return;
        }
        self.put_upcoming(from, order);
    }

    fn put_upcoming(&mut self, from: usize, order: &[usize]) {
        self.next_run = 0;
        let order: Vec<usize> = order.iter().map(|o| from + o).collect();
        let mut queue = (*self.queue).clone();
        let mut now_at = HashMap::new();
        for (place, &old) in (from..).zip(&order) {
            queue[place] = self.queue[old].clone();
            now_at.insert(old, place);
        }
        self.edit_queue(queue, &move |i| Some(now_at.get(&i).copied().unwrap_or(i)));
    }

    fn load(&mut self, queue: Vec<PathBuf>, at: Option<(usize, f64)>) {
        if self.active || self.lost.is_some() || !self.queue.is_empty() {
            return;
        }
        self.next_run = 0;
        self.queue = Arc::new(queue);
        if let Some((index, seconds)) = at.filter(|&(i, _)| i < self.queue.len()) {
            self.lost = Some(Resume::saved(&self.queue, index, seconds));
        }
    }

    pub(super) fn resume_held(&mut self) {
        if let Some(r) = self.lost.take() {
            self.active = self.restart_at(r.index, r.seconds);
        }
    }

    fn move_held(&mut self, cmd: &Cmd) {
        let len = self.queue.len();
        let Some(r) = self.lost.as_mut() else { return };
        let to = match *cmd {
            Cmd::Seek(s) => {
                r.seconds = s.max(0.0);
                return;
            }
            Cmd::SeekBy(d) => {
                r.seconds = (r.seconds + d).max(0.0);
                return;
            }
            Cmd::Next if r.index + 1 < len => r.index + 1,
            Cmd::Previous if r.seconds > 3.0 || r.index == 0 => {
                r.seconds = 0.0;
                return;
            }
            Cmd::Previous => r.index - 1,
            _ => return,
        };
        let saved = r.saved;
        let mut moved = Resume::saved(&self.queue, to, 0.0);
        moved.saved = saved;
        self.lost = Some(moved);
    }

    pub(super) fn detach(&mut self) {
        if self.active
            && let (Some(index), Some(seconds)) = (self.audible_index(), self.position())
        {
            self.lost = Some(Resume { index, seconds, saved: false, meta: None, duration: 0.0 });
        }
        self.active = false;
        self.source = None;
        self.clear_buffer();
        self.device.clear();
        self.error = None;
    }

    pub(super) fn attach(&mut self, ring: Arc<Ring>, rate: u32, device: String) {
        self.shared.tap.set_rate(rate);
        self.shared.rate.store(rate, Ordering::Relaxed);
        self.ring = ring;
        self.out_rate = rate;
        self.device = device;
        self.error = None;
        self.staged.clear();
        self.staged_pos = 0;
        if let Some(r) = self.lost.take() {
            self.active = self.restart_at(r.index, r.seconds);
        }
    }

    pub(super) fn publish(&mut self) {
        let consumed = self.shared.consumed.load(Ordering::Relaxed);
        let mut played_out = false;
        while self.markers.len() > 1 && self.markers[1].start <= consumed {
            self.markers.pop_front();
            played_out = true;
        }
        if played_out {
            let mut eq = self.shared.eq.locked();
            while eq.slots.len() > 1 && eq.slots[1].start <= consumed {
                eq.slots.pop_front();
            }
        }
        if self.last_fade.as_ref().is_some_and(|(at, _)| *at <= consumed) {
            self.last_fade = None;
        }
        if self.active && self.source.is_none() && self.ring.is_empty() && self.staged.is_empty() {
            self.active = false;
            self.markers.clear();
        }
        let now = if self.active { self.audible_index() } else { None };
        if now != self.last_audible {
            let stepped = matches!((self.last_audible, now), (Some(a), Some(b)) if b == a + 1);
            self.next_run = if stepped { self.next_run.saturating_sub(1) } else { 0 };
            self.last_audible = now;
        }
        let paused = self.shared.paused.load(Ordering::Relaxed);
        let audible = self.audible().map(|m| (m, self.position_in(m)));
        let mut st = self.shared.status.locked();
        if !Arc::ptr_eq(&st.queue, &self.queue) {
            st.queue = self.queue.clone();
        }
        if st.device != self.device {
            st.device = self.device.clone();
        }
        if st.error != self.error {
            st.error = self.error.clone();
        }
        st.acked = self.shared.handled.load(Ordering::Acquire);
        st.plays = self.plays;
        st.output_lost = !self.active && self.lost.as_ref().is_some_and(|r| !r.saved);
        if !self.active {
            match &self.lost {
                Some(r) => {
                    st.state = State::Paused;
                    st.index = r.index;
                    st.position = r.seconds;
                    if let Some(meta) = r.meta.as_ref().filter(|m| **m != st.meta) {
                        st.meta = meta.clone();
                    }
                    if r.meta.is_some() {
                        st.duration = r.duration;
                    }
                }
                None => {
                    st.state = State::Stopped;
                    st.position = 0.0;
                }
            }
            return;
        }
        st.state = if paused { State::Paused } else { State::Playing };
        if let Some((m, position)) = audible {
            st.index = m.index.unwrap_or(st.index);
            st.position = position;
            st.duration = m.duration;
            if st.meta != m.meta {
                st.meta = m.meta.clone();
            }
        }
    }
}

pub(super) fn handle_offline(p: &mut Player, cmd: Cmd) {
    match cmd {
        Cmd::Play(q, _) => {
            p.plays += 1;
            p.queue = Arc::new(q);
            p.stop();
        }
        Cmd::Stop => p.stop(),
        Cmd::Repeat(r) => p.repeat = r,
        Cmd::Enqueue { paths, next } => p.enqueue(paths, next, false),
        Cmd::Remove(i, song) => p.remove(i, &song),
        Cmd::Move { from, to, song } => p.move_song(from, to, &song),
        Cmd::Clear => p.clear(),
        Cmd::ShuffleUpcoming(seed) => p.shuffle_upcoming(seed),
        Cmd::Reorder { upcoming, order } => p.reorder(&upcoming, &order),
        Cmd::Load(q, at) => p.load(q, at),
        Cmd::Next | Cmd::Previous | Cmd::Seek(_) | Cmd::SeekBy(_) => p.move_held(&cmd),
        _ => {}
    }
}

pub(super) fn handle(p: &mut Player, cmd: Cmd) {
    match cmd {
        Cmd::Play(q, i) => {
            p.plays += 1;
            p.start(q, i);
        }
        Cmd::TogglePause => {
            if p.active {
                let now = !p.shared.paused.load(Ordering::Relaxed);
                p.shared.paused.store(now, Ordering::Relaxed);
            }
        }
        Cmd::Stop => p.stop(),
        Cmd::Next => {
            if let Some(i) = p.audible_index() {
                match p.step(i) {
                    Some(next) => p.start_at(next),
                    None => p.stop(),
                }
            }
        }
        Cmd::Previous => {
            let Some(i) = p.audible_index() else { return };
            let played = p.position().unwrap_or(0.0);
            let before = match i {
                0 if p.repeat == Repeat::All => p.queue.len().checked_sub(1),
                0 => None,
                _ => Some(i - 1),
            };
            match before {
                Some(b) if played <= 3.0 => p.start_at(b),
                _ => p.seek(0.0),
            }
        }
        Cmd::Seek(s) => p.seek(s),
        Cmd::SeekBy(d) => {
            if let Some(now) = p.position() {
                p.seek((now + d).max(0.0));
            }
        }
        Cmd::Restart => {
            if p.active {
                p.shared.paused.store(false, Ordering::Relaxed);
                p.seek(0.0);
            }
        }
        Cmd::Repeat(r) => p.set_repeat(r),
        Cmd::Enqueue { paths, next } => p.enqueue(paths, next, true),
        Cmd::Jump(i, song) => p.jump(i, &song),
        Cmd::Remove(i, song) => p.remove(i, &song),
        Cmd::Move { from, to, song } => p.move_song(from, to, &song),
        Cmd::Clear => p.clear(),
        Cmd::ShuffleUpcoming(seed) => p.shuffle_upcoming(seed),
        Cmd::Reorder { upcoming, order } => p.reorder(&upcoming, &order),
        Cmd::Load(q, at) => p.load(q, at),
        Cmd::MediaToggle => {}
    }
}

#[cfg(test)]
#[path = "crossfade_tests.rs"]
mod crossfade_tests;
#[cfg(test)]
#[path = "renderer_tests.rs"]
mod renderer_tests;
