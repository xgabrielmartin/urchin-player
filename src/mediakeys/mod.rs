use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::{Repeat, State, Status, TrackMeta};

#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(all(unix, not(target_os = "macos")), path = "mpris.rs")]
#[cfg_attr(not(unix), path = "none.rs")]
mod system;

const JUMP: f64 = 1.0;

#[cfg_attr(not(all(unix, not(target_os = "macos"))), expect(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaEvent {
    Toggle,
    Play,
    Pause,
    Next,
    Previous,
    Stop,
    Quit,
    SeekBy(f64),
    SeekTo(f64),
    Volume(f32),
    Repeat(Repeat),
}

type Sender = Arc<dyn Fn(MediaEvent) + Send + Sync>;

#[cfg_attr(not(all(unix, not(target_os = "macos"))), expect(dead_code))]
#[derive(Clone)]
struct Playing {
    state: State,
    track: (u64, usize),
    song: Option<PathBuf>,
    meta: TrackMeta,
    duration: f64,
    volume: f32,
    repeat: Repeat,
    position: f64,
    at: Instant,
}

impl Playing {
    fn nothing() -> Playing {
        Playing {
            state: State::Stopped,
            track: (0, 0),
            song: None,
            meta: TrackMeta::default(),
            duration: 0.0,
            volume: 1.0,
            repeat: Repeat::Off,
            position: 0.0,
            at: Instant::now(),
        }
    }

    fn position(&self) -> f64 {
        let end = if self.duration > 0.0 { self.duration } else { f64::MAX };
        let since = if self.state == State::Playing { self.at.elapsed() } else { Duration::ZERO };
        (self.position + since.as_secs_f64()).min(end)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Change {
    track: bool,
    state: bool,
    position: bool,
    volume: bool,
    repeat: bool,
}

pub struct Media {
    system: system::System,
    told: Playing,
}

impl Media {
    pub fn start(send: impl Fn(MediaEvent) + Send + Sync + 'static) -> Option<Media> {
        Some(Media { system: system::System::start(Arc::new(send))?, told: Playing::nothing() })
    }

    pub fn update(&mut self, st: &Status, volume: f32, repeat: Repeat) {
        self.system.pump();
        let state = match st.state {
            State::Stopped if !st.queue.is_empty() => State::Paused,
            other => other,
        };
        let told = &self.told;
        let change = Change {
            track: told.track != (st.plays, st.index) || told.meta != st.meta || told.duration != st.duration,
            state: told.state != state,
            position: (told.position() - st.position).abs() > JUMP,
            volume: told.volume != volume,
            repeat: told.repeat != repeat,
        };
        if change == Change::default() {
            return;
        }
        self.told = Playing {
            state,
            track: (st.plays, st.index),
            song: st.current().cloned(),
            meta: st.meta.clone(),
            duration: st.duration,
            volume,
            repeat,
            position: st.position,
            at: Instant::now(),
        };
        self.system.show(&self.told, change);
    }
}
