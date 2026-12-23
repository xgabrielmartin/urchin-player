use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use anyhow::Result;

use super::player::{Player, handle, new_ring};
use super::renderer::Renderer;
use super::source::Source;
use super::{Cmd, Repeat, Shared, Status};
use crate::eq::Store;
use crate::lock::Lock;

pub struct TestPlayer {
    p: Player,
    out: Renderer,
}

impl TestPlayer {
    pub fn new(queue: Vec<PathBuf>, index: usize, repeat: Repeat) -> TestPlayer {
        let shared = Arc::new(Shared::new(1.0, Arc::new(Mutex::new(Store::default())), false));
        let mut p = Player::new(shared.clone(), 48_000);
        let out = Renderer::new(shared, p.ring.clone(), 2, 48_000);
        p.repeat = repeat;
        p.start(queue, index);
        TestPlayer { p, out }
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        handle(&mut self.p, Cmd::Repeat(repeat));
    }
    pub fn next(&mut self) {
        handle(&mut self.p, Cmd::Next);
    }
    pub fn previous(&mut self) {
        handle(&mut self.p, Cmd::Previous);
    }
    pub fn seek_by(&mut self, seconds: f64) {
        handle(&mut self.p, Cmd::SeekBy(seconds));
    }
    pub fn restart(&mut self) {
        handle(&mut self.p, Cmd::Restart);
    }
    pub fn toggle_pause(&mut self) {
        handle(&mut self.p, Cmd::TogglePause);
    }
    pub fn enqueue(&mut self, paths: Vec<PathBuf>, next: bool) {
        handle(&mut self.p, Cmd::Enqueue { paths, next });
    }
    pub fn jump(&mut self, index: usize) {
        let song = self.p.queue[index].clone();
        handle(&mut self.p, Cmd::Jump(index, song));
    }
    pub fn remove(&mut self, index: usize) {
        let song = self.p.queue[index].clone();
        handle(&mut self.p, Cmd::Remove(index, song));
    }
    pub fn move_song(&mut self, from: usize, to: usize) {
        let song = self.p.queue[from].clone();
        handle(&mut self.p, Cmd::Move { from, to, song });
    }
    pub fn clear_queue(&mut self) {
        handle(&mut self.p, Cmd::Clear);
    }
    pub fn shuffle_upcoming(&mut self, seed: u64) {
        handle(&mut self.p, Cmd::ShuffleUpcoming(seed));
    }
    pub fn queue(&self) -> Vec<PathBuf> {
        (*self.p.queue).clone()
    }
    pub fn playing(&self) -> bool {
        self.p.active
    }
    pub fn position(&self) -> Option<f64> {
        self.p.position()
    }
    pub fn status(&mut self) -> Status {
        self.p.publish();
        self.p.shared.status.locked().clone()
    }
    pub fn lose_output(&mut self) {
        self.p.detach();
    }
    pub fn regain_output(&mut self, rate: u32) {
        let ring = new_ring(rate);
        self.out = Renderer::new(self.p.shared.clone(), ring.clone(), 2, rate);
        self.p.shared.rate.store(rate, Ordering::Relaxed);
        self.p.attach(ring, rate, "test output".into());
    }

    pub fn listen(&mut self, seconds: f64) -> Vec<usize> {
        self.run(seconds, |_| {})
    }

    pub fn run(&mut self, seconds: f64, mut sound: impl FnMut(&[f32])) -> Vec<usize> {
        let mut heard = Vec::new();
        let mut current = None;
        let mut buf = Vec::new();
        for _ in 0..(seconds * 100.0).round() as usize {
            let p = &mut self.p;
            let step = p.out_rate as usize / 100;
            while p.fill() {
                if p.ring.len() > p.out_rate as usize / 4 {
                    break;
                }
            }
            p.publish();
            if !p.active {
                break;
            }
            if let Some(m) = p.audible().filter(|m| current != Some(m.start)) {
                current = Some(m.start);
                heard.extend(m.index);
            }
            buf.clear();
            buf.resize(step * 2, 0.0f32);
            self.out.fill(&mut buf[..]);
            sound(&buf);
        }
        heard
    }
}

pub struct TestSource(Source);

impl TestSource {
    pub fn next(&mut self) -> Option<Vec<f32>> {
        self.0.next_frames()
    }
}

pub fn test_open(path: &Path, out_rate: u32) -> Result<TestSource> {
    Source::open(path, out_rate).map(TestSource)
}
