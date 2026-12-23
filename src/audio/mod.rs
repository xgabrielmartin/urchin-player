mod deck;
mod devices;
mod follower;
mod output;
mod player;
mod renderer;
mod source;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::decode::Gain;
use crate::eq::{Curve, Filter, Store};
use crate::lock::Lock;
use crate::spectrum::Tap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    One,
    All,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayGain {
    #[default]
    Off,
    Track,
    Album,
}

impl ReplayGain {
    fn code(self) -> u8 {
        match self {
            ReplayGain::Off => 0,
            ReplayGain::Track => 1,
            ReplayGain::Album => 2,
        }
    }

    fn from_code(c: u8) -> ReplayGain {
        match c {
            1 => ReplayGain::Track,
            2 => ReplayGain::Album,
            _ => ReplayGain::Off,
        }
    }

    pub fn factor(self, g: &Gain) -> f32 {
        let (db, peak) = match self {
            ReplayGain::Off => return 1.0,
            ReplayGain::Track => (g.track.or(g.album), g.track_peak.or(g.album_peak)),
            ReplayGain::Album => (g.album.or(g.track), g.album_peak.or(g.track_peak)),
        };
        let Some(db) = db else { return 1.0 };
        let mut f = 10f32.powf(db / 20.0);
        if let Some(peak) = peak {
            f = f.min(1.0 / peak);
        }
        f
    }
}

pub const MAX_CROSSFADE: u32 = 12;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    pub queue: Arc<Vec<PathBuf>>,
    pub index: usize,
    pub position: f64,
    pub duration: f64,
    pub meta: TrackMeta,
    pub error: Option<String>,
    pub device: String,
    pub output_lost: bool,
    pub acked: u64,
    pub plays: u64,
}

impl Default for Status {
    fn default() -> Self {
        Status {
            state: State::Stopped,
            queue: Arc::new(Vec::new()),
            index: 0,
            position: 0.0,
            duration: 0.0,
            meta: TrackMeta::default(),
            error: None,
            device: String::new(),
            output_lost: false,
            acked: 0,
            plays: 0,
        }
    }
}

impl Status {
    pub fn playing_index(&self) -> Option<usize> {
        (self.state != State::Stopped).then_some(self.index)
    }

    pub fn current(&self) -> Option<&PathBuf> {
        if self.state == State::Stopped { None } else { self.queue.get(self.index) }
    }
}

enum Cmd {
    Play(Vec<PathBuf>, usize),
    TogglePause,
    MediaToggle,
    Stop,
    Next,
    Previous,
    Seek(f64),
    SeekBy(f64),
    Restart,
    Repeat(Repeat),
    Enqueue { paths: Vec<PathBuf>, next: bool },
    Jump(usize, PathBuf),
    Remove(usize, PathBuf),
    Move { from: usize, to: usize, song: PathBuf },
    Clear,
    ShuffleUpcoming(u64),
    Reorder { upcoming: Vec<PathBuf>, order: Vec<usize> },
    Load(Vec<PathBuf>, Option<(usize, f64)>),
}

impl Cmd {
    fn describe(&self) -> String {
        match self {
            Cmd::Play(q, i) => format!("Play(song {} of {})", i + 1, q.len()),
            Cmd::TogglePause => "TogglePause".into(),
            Cmd::MediaToggle => "MediaToggle".into(),
            Cmd::Stop => "Stop".into(),
            Cmd::Next => "Next".into(),
            Cmd::Previous => "Previous".into(),
            Cmd::Seek(s) => format!("Seek({s:.1} s)"),
            Cmd::SeekBy(s) => format!("SeekBy({s:+.1} s)"),
            Cmd::Restart => "Restart".into(),
            Cmd::Repeat(r) => format!("Repeat({r:?})"),
            Cmd::Enqueue { paths, next } => format!("Enqueue({} songs, next: {next})", paths.len()),
            Cmd::Jump(i, _) => format!("Jump(song {})", i + 1),
            Cmd::Remove(i, _) => format!("Remove(song {})", i + 1),
            Cmd::Move { from, to, .. } => format!("Move({} -> {})", from + 1, to + 1),
            Cmd::Clear => "Clear".into(),
            Cmd::ShuffleUpcoming(_) => "ShuffleUpcoming".into(),
            Cmd::Reorder { order, .. } => format!("Reorder({} songs)", order.len()),
            Cmd::Load(q, at) => format!("Load({} songs, at {at:?})", q.len()),
        }
    }

    fn cuts(&self) -> bool {
        matches!(self, Cmd::Play(..) | Cmd::Next | Cmd::Previous | Cmd::Seek(_) | Cmd::SeekBy(_) | Cmd::Restart | Cmd::Jump(..) | Cmd::Remove(..) | Cmd::Clear)
    }
}

fn song_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

struct EqSlot {
    start: u64,
    song: PathBuf,
    filter: Filter,
}

struct EqShared {
    slots: VecDeque<EqSlot>,
    version: u64,
    enabled: bool,
}

struct Shared {
    eq: Mutex<EqShared>,
    store: Arc<Mutex<Store>>,
    paused: AtomicBool,
    volume: AtomicU32,
    consumed: AtomicU64,
    rate: AtomicU32,
    sent: AtomicU64,
    handled: AtomicU64,
    plays_sent: AtomicU64,
    status: Mutex<Status>,
    tap: Arc<Tap>,
    crossfade_ms: AtomicU32,
    replaygain: AtomicU8,
    starved: AtomicU64,
    gate_busy: AtomicU64,
    #[cfg(test)]
    lose_now: AtomicBool,
    #[cfg(test)]
    idle_release_ms: AtomicU64,
    #[cfg(test)]
    opens: AtomicU64,
}

impl Shared {
    fn new(volume: f32, store: Arc<Mutex<Store>>, eq_enabled: bool) -> Shared {
        Shared {
            eq: Mutex::new(EqShared { slots: VecDeque::new(), version: 0, enabled: eq_enabled }),
            store,
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(volume.clamp(0.0, 1.0).to_bits()),
            consumed: AtomicU64::new(0),
            rate: AtomicU32::new(48_000),
            sent: AtomicU64::new(0),
            handled: AtomicU64::new(0),
            plays_sent: AtomicU64::new(0),
            status: Mutex::new(Status::default()),
            tap: Arc::new(Tap::new()),
            crossfade_ms: AtomicU32::new(0),
            replaygain: AtomicU8::new(0),
            starved: AtomicU64::new(0),
            gate_busy: AtomicU64::new(0),
            #[cfg(test)]
            lose_now: AtomicBool::new(false),
            #[cfg(test)]
            idle_release_ms: AtomicU64::new(IDLE_RELEASE.as_millis() as u64),
            #[cfg(test)]
            opens: AtomicU64::new(0),
        }
    }

    fn rate(&self) -> u32 {
        self.rate.load(Ordering::Relaxed)
    }

    fn replaygain(&self) -> ReplayGain {
        ReplayGain::from_code(self.replaygain.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    fn take_forced_loss(&self) -> bool {
        self.lose_now.swap(false, Ordering::Relaxed)
    }

    #[cfg(not(test))]
    fn take_forced_loss(&self) -> bool {
        false
    }

    #[cfg(test)]
    fn idle_release(&self) -> Duration {
        Duration::from_millis(self.idle_release_ms.load(Ordering::Relaxed))
    }

    #[cfg(not(test))]
    fn idle_release(&self) -> Duration {
        IDLE_RELEASE
    }
}

pub struct Engine {
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
}

#[cfg(unix)]
pub struct Muter(Arc<Shared>);

#[cfg(unix)]
impl Muter {
    pub fn mute(&self) {
        self.0.paused.store(true, Ordering::Relaxed);
    }

    pub fn save_eq(&self) {
        if let Some(mut store) = self.0.store.if_free() {
            store.save_if_changed();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop_now();
    }
}

impl Engine {
    pub fn start(volume: f32, store: Arc<Mutex<Store>>, eq_enabled: bool) -> Engine {
        let shared = Arc::new(Shared::new(volume, store, eq_enabled));
        let (tx, rx) = mpsc::channel();
        let s = shared.clone();
        thread::Builder::new().name("urchin-audio".into()).spawn(move || deck::run(s, &rx)).expect("audio thread");
        Engine { tx, shared }
    }

    fn send(&self, cmd: Cmd) {
        self.shared.sent.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(cmd).is_err() {
            self.shared.sent.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub fn play(&self, queue: Vec<PathBuf>, index: usize) -> u64 {
        let serial = self.shared.plays_sent.fetch_add(1, Ordering::AcqRel) + 1;
        self.send(Cmd::Play(queue, index));
        serial
    }
    pub fn toggle_pause(&self) {
        self.send(Cmd::TogglePause);
    }
    pub fn media_toggle_pause(&self) {
        self.send(Cmd::MediaToggle);
    }
    pub fn enqueue(&self, paths: Vec<PathBuf>, next: bool) {
        self.send(Cmd::Enqueue { paths, next });
    }
    pub fn jump(&self, index: usize, song: PathBuf) {
        self.send(Cmd::Jump(index, song));
    }
    pub fn remove_from_queue(&self, index: usize, song: PathBuf) {
        self.send(Cmd::Remove(index, song));
    }
    pub fn move_in_queue(&self, from: usize, to: usize, song: PathBuf) {
        self.send(Cmd::Move { from, to, song });
    }
    pub fn clear_queue(&self) {
        self.send(Cmd::Clear);
    }
    pub fn shuffle_upcoming(&self, seed: u64) {
        self.send(Cmd::ShuffleUpcoming(seed));
    }
    pub fn reorder_upcoming(&self, upcoming: Vec<PathBuf>, order: Vec<usize>) {
        self.send(Cmd::Reorder { upcoming, order });
    }
    pub fn load_queue(&self, queue: Vec<PathBuf>) {
        self.send(Cmd::Load(queue, None));
    }
    pub fn load_queue_at(&self, queue: Vec<PathBuf>, index: usize, seconds: f64) {
        self.send(Cmd::Load(queue, Some((index, seconds.max(0.0)))));
    }
    pub fn tap(&self) -> Arc<Tap> {
        self.shared.tap.clone()
    }

    #[cfg(unix)]
    pub fn muter(&self) -> Muter {
        Muter(self.shared.clone())
    }

    pub fn stop_now(&self) {
        self.shared.paused.store(true, Ordering::Relaxed);
        self.send(Cmd::Stop);
    }
    pub fn stop(&self) {
        self.send(Cmd::Stop);
    }
    pub fn next(&self) {
        self.send(Cmd::Next);
    }
    pub fn previous(&self) {
        self.send(Cmd::Previous);
    }
    pub fn seek(&self, seconds: f64) {
        self.send(Cmd::Seek(seconds.max(0.0)));
    }
    pub fn seek_by(&self, seconds: f64) {
        self.send(Cmd::SeekBy(seconds));
    }
    pub fn restart(&self) {
        self.send(Cmd::Restart);
    }
    pub fn set_repeat(&self, repeat: Repeat) {
        self.send(Cmd::Repeat(repeat));
    }
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.shared.volume.load(Ordering::Relaxed))
    }
    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn set_song_curve(&self, song: &Path, curve: Curve) {
        self.shared.store.locked().set(song, curve);
        self.update_slots(&[(song.to_path_buf(), curve)]);
    }

    pub fn refresh_curves(&self) {
        let curves = self.slot_curves(&self.shared.store.locked(), |_| true);
        self.update_slots(&curves);
    }

    pub fn set_folder_preset(&self, dir: &Path, preset: Option<u8>) {
        let curves = {
            let mut store = self.shared.store.locked();
            store.set_folder_preset(dir, preset);
            self.slot_curves(&store, |song| song.parent() == Some(dir))
        };
        self.update_slots(&curves);
    }

    fn slot_curves(&self, store: &Store, wanted: impl Fn(&Path) -> bool) -> Vec<(PathBuf, Curve)> {
        let eq = self.shared.eq.locked();
        eq.slots.iter().filter(|s| wanted(&s.song)).map(|s| (s.song.clone(), store.get(&s.song))).collect()
    }

    fn update_slots(&self, curves: &[(PathBuf, Curve)]) {
        let rate = self.shared.rate();
        let filters: Vec<Filter> = curves.iter().map(|(_, curve)| Filter::compile(curve, rate)).collect();
        let mut eq = self.shared.eq.locked();
        for ((song, _), filter) in curves.iter().zip(filters) {
            for slot in eq.slots.iter_mut().filter(|s| s.song == *song) {
                slot.filter = filter;
            }
        }
        eq.version += 1;
    }

    pub fn set_crossfade(&self, seconds: u32) {
        self.shared.crossfade_ms.store(seconds.min(MAX_CROSSFADE) * 1000, Ordering::Relaxed);
    }

    pub fn set_replaygain(&self, mode: ReplayGain) {
        self.shared.replaygain.store(mode.code(), Ordering::Relaxed);
    }

    pub fn set_eq_enabled(&self, enabled: bool) {
        let mut eq = self.shared.eq.locked();
        eq.enabled = enabled;
        eq.version += 1;
    }

    pub fn status(&self) -> Status {
        self.shared.status.locked().clone()
    }

    pub fn caught_up(&self, status: &Status) -> bool {
        status.acked == self.shared.sent.load(Ordering::Acquire)
    }

    pub fn plays_sent(&self) -> u64 {
        self.shared.plays_sent.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn lose_output_for_test(&self) {
        self.shared.lose_now.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn release_idle_output_after_for_test(&self, after: Duration) {
        self.shared.idle_release_ms.store(after.as_millis() as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn outputs_opened_for_test(&self) -> u64 {
        self.shared.opens.load(Ordering::Relaxed)
    }
}

const IDLE_RELEASE: Duration = Duration::from_secs(10);

#[cfg(test)]
mod testing;
#[cfg(test)]
pub use testing::{TestPlayer, test_open};
