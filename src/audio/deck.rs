use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use super::devices::{Devices, Look};
use super::output::Output;
use super::player::{Player, handle, handle_offline};
use super::{Cmd, Shared, State};
use crate::lock::Lock;
use crate::trace::{self, tlog};

const STALL: Duration = Duration::from_secs(2);
const POLL_PLAYING: Duration = Duration::from_millis(25);
const POLL_PAUSED: Duration = Duration::from_millis(100);
const POLL_IDLE: Duration = Duration::from_millis(250);
const POLL_ASLEEP: Duration = Duration::from_secs(1);
const LOSS_ECHO: Duration = Duration::from_secs(5);
const QUIET_AFTER_A_CUT: Duration = Duration::from_millis(400);

struct Watchdog {
    consumed: u64,
    since: Instant,
}

impl Watchdog {
    fn new() -> Watchdog {
        Watchdog { consumed: 0, since: Instant::now() }
    }

    fn stalled(&mut self, p: &Player) -> bool {
        let consumed = p.shared.consumed.load(Ordering::Relaxed);
        let should_move = p.active && !p.shared.paused.load(Ordering::Relaxed) && !p.ring.is_empty();
        if consumed != self.consumed || !should_move {
            self.consumed = consumed;
            self.since = Instant::now();
            return false;
        }
        self.since.elapsed() > STALL
    }
}

struct LastWords(Arc<Shared>);

impl Drop for LastWords {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.paused.store(true, Ordering::Relaxed);
            let mut status = self.0.status.locked();
            status.state = State::Stopped;
            status.error = Some("the audio engine stopped working; please restart Urchin".into());
            status.acked = self.0.sent.load(Ordering::Acquire);
        }
    }
}

enum Change {
    Gone(String),
    Follow(String),
}

struct Deck {
    shared: Arc<Shared>,
    host: cpal::Host,
    p: Player,
    out: Option<Output>,
    devices: Devices,
    watch: Watchdog,
    idle_since: Option<Instant>,
    lost_at: Option<Instant>,
    quiet_until: Instant,
}

pub(super) fn run(shared: Arc<Shared>, rx: &Receiver<Cmd>) {
    let _last_words = LastWords(shared.clone());
    let mut deck = Deck::new(shared);
    loop {
        match deck.look_at_output() {
            Some(Change::Gone(why)) => deck.hold(&why),
            Some(Change::Follow(to)) => deck.follow(&to),
            None => {}
        }
        match rx.recv_timeout(deck.poll_wait()) {
            Ok(cmd) => deck.obey(cmd),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        deck.top_up();
        deck.p.publish();
        deck.note_silence();
        deck.rest_when_idle();
    }
}

impl Deck {
    fn new(shared: Arc<Shared>) -> Deck {
        let host = cpal::default_host();
        let mut deck = Deck {
            p: Player::new(shared.clone(), 48_000),
            out: None,
            devices: Devices::new(&host),
            watch: Watchdog::new(),
            idle_since: None,
            lost_at: None,
            quiet_until: Instant::now(),
            shared,
            host,
        };
        deck.open_output();
        deck
    }

    fn open_output(&mut self) {
        match Output::open(&self.host, &self.shared) {
            Ok(out) => {
                self.plug_in(out);
                self.lost_at = None;
            }
            Err(e) => self.p.error = Some(format!("audio output unavailable: {e}")),
        }
    }

    fn plug_in(&mut self, out: Output) {
        self.p.attach(out.ring.clone(), out.rate, out.name.clone());
        self.out = Some(out);
        self.watch = Watchdog::new();
        self.devices.opened();
        self.expect_silence();
    }

    fn expect_silence(&mut self) {
        self.quiet_until = Instant::now() + QUIET_AFTER_A_CUT;
    }

    fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    fn poll_wait(&self) -> Duration {
        if self.out.is_none() {
            POLL_ASLEEP
        } else if !self.p.active {
            POLL_IDLE
        } else if self.is_paused() {
            POLL_PAUSED
        } else {
            POLL_PLAYING
        }
    }

    fn buffered(&self) -> f64 {
        self.p.ring.len() as f64 / self.p.out_rate.max(1) as f64
    }

    fn song_and_place(&self) -> String {
        let song = self.p.audible_index().map(|i| i + 1);
        let place = self.p.position().map(|s| (s * 10.0).round() / 10.0);
        format!("song {song:?} at {place:?} s")
    }

    fn look_at_output(&mut self) -> Option<Change> {
        let out = self.out.as_ref()?;
        if out.is_lost() {
            return Some(Change::Gone(format!("{} reported it is no longer available", out.name)));
        }
        if self.shared.take_forced_loss() {
            return Some(Change::Gone("test: output lost on purpose".into()));
        }
        if self.watch.stalled(&self.p) {
            let (name, seconds, waiting) = (&out.name, STALL.as_secs(), self.buffered());
            return Some(Change::Gone(format!("{name} took no sound for {seconds} s while playing ({waiting:.2} s waiting in the buffer)")));
        }
        if let Some(why) = self.devices.left_behind(&self.host) {
            return Some(Change::Gone(why));
        }
        if !self.devices.check_due(&self.host) {
            return None;
        }
        let began = Instant::now();
        let look = self.devices.check(&self.host, out);
        let ms = began.elapsed().as_millis();
        if ms >= 50 {
            let slow = if ms >= 200 { "  <-- SLOW" } else { "" };
            tlog!("checking the device list took {ms} ms ({:.2} s in the buffer){slow}", self.buffered());
        }
        match look {
            Look::Stay => None,
            Look::Vanished => Some(Change::Gone(format!("{} is no longer in the device list", out.name))),
            Look::Follow(to) => Some(Change::Follow(to)),
            Look::Unreachable(name) => {
                if self.p.error.is_none() {
                    tlog!("the system default output {name} isn't in the output list; staying on {}", out.name);
                    self.p.error = Some(format!("can't switch to {name}: it isn't in the list of outputs"));
                }
                None
            }
        }
    }

    fn hold(&mut self, why: &str) {
        tlog!("OUTPUT GONE, playback held: {why} ({})", self.song_and_place());
        self.out = None;
        self.p.detach();
        self.lost_at = Some(Instant::now());
    }

    fn follow(&mut self, to: &str) {
        let Some((from, from_id)) = self.out.as_ref().map(|o| (o.name.clone(), o.id.clone())) else { return };
        if !self.p.active {
            tlog!("new default output {to}; closing the idle {from}");
            self.out = None;
            self.idle_since = None;
            return;
        }
        tlog!("FOLLOWING THE NEW DEFAULT OUTPUT: {from} -> {to} ({}, paused: {})", self.song_and_place(), self.is_paused());
        self.expect_silence();
        match Output::open(&self.host, &self.shared) {
            Ok(out) => {
                self.p.detach();
                self.plug_in(out);
                self.devices.moved_off(from_id, from);
            }
            Err(e) => {
                tlog!("couldn't open {to}: {e}; staying on {from}");
                self.p.error = Some(format!("can't switch to {to}: {e}"));
            }
        }
    }

    fn obey(&mut self, cmd: Cmd) {
        let began = Instant::now();
        let what = if trace::on() { cmd.describe() } else { String::new() };
        tlog!("command: {what} (playing: {}, paused: {})", self.p.active, self.is_paused());
        let cmd = self.settle_media_toggle(cmd);
        if cmd.cuts() {
            self.expect_silence();
        }
        let resuming = matches!(cmd, Cmd::TogglePause) && self.p.lost.is_some();
        let starting = match cmd {
            Cmd::Play(..) | Cmd::Jump(..) => true,
            Cmd::Enqueue { .. } => self.p.lost.is_none(),
            _ => false,
        };
        let had_output = self.out.is_some();
        if !had_output && (starting || resuming) {
            self.open_output();
        }
        if self.out.is_none() {
            handle_offline(&mut self.p, cmd);
        } else if resuming {
            if had_output {
                self.p.resume_held();
            }
            self.shared.paused.store(false, Ordering::Relaxed);
        } else {
            handle(&mut self.p, cmd);
        }
        self.shared.handled.fetch_add(1, Ordering::AcqRel);
        let ms = began.elapsed().as_millis();
        if ms >= 100 {
            tlog!("command {what} took {ms} ms  <-- SLOW");
        }
    }

    fn settle_media_toggle(&self, cmd: Cmd) -> Cmd {
        if !matches!(cmd, Cmd::MediaToggle) {
            return cmd;
        }
        let held = self.out.is_none() && self.p.lost.is_some();
        match self.lost_at.map(|at| at.elapsed()).filter(|_| held) {
            Some(ago) if ago < LOSS_ECHO => {
                tlog!("media Play/Pause ignored: the output went away {:.1} s ago", ago.as_secs_f64());
                Cmd::MediaToggle
            }
            _ => Cmd::TogglePause,
        }
    }

    fn top_up(&mut self) {
        let (began, before) = (Instant::now(), self.buffered());
        while self.p.fill() {
            if self.p.ring.len() as u64 > self.p.out_rate as u64 / 4 {
                break;
            }
        }
        let ms = began.elapsed().as_millis();
        if ms >= 100 {
            tlog!("topping up the buffer took {ms} ms, starting from {before:.2} s in it  <-- SLOW");
        }
    }

    fn note_silence(&mut self) {
        let starved = self.shared.starved.swap(0, Ordering::Relaxed);
        let busy = self.shared.gate_busy.swap(0, Ordering::Relaxed);
        let playing = self.out.is_some() && self.p.active && self.p.source.is_some() && !self.is_paused();
        if playing && (starved > 0 || busy > 0) && Instant::now() >= self.quiet_until {
            tlog!(
                "UNDERRUN: {:.0} ms of silence{} during {}; {:.2} s in the buffer now",
                starved as f64 * 1000.0 / self.p.out_rate.max(1) as f64,
                if busy > 0 { format!(" (+{busy} silent buffers while the engine held the ring)") } else { String::new() },
                self.song_and_place(),
                self.buffered()
            );
        }
    }

    fn rest_when_idle(&mut self) {
        if self.out.is_none() || self.p.active {
            self.idle_since = None;
            return;
        }
        let since = *self.idle_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= self.shared.idle_release() {
            self.out = None;
            self.idle_since = None;
        }
    }
}
