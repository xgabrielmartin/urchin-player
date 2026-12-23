use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use super::{Action, App, plural_songs, short_name};
use crate::albums;
use crate::audio::{Repeat, State};
use crate::fsx::{self, Kind};
use crate::library;
use crate::mediakeys::{Media, MediaEvent};
use crate::order::Order;
use crate::queue;
use crate::reveal;
use crate::settings::Resume;
use crate::ui;

#[cfg(not(test))]
const SOON: Duration = Duration::from_millis(60);
#[cfg(test)]
const SOON: Duration = Duration::from_secs(20);

type WithAlbums = Box<dyn FnOnce(&mut App, Vec<PathBuf>, Vec<albums::Key>)>;

pub(super) struct ReadingAlbums {
    rx: Receiver<(Vec<PathBuf>, Vec<albums::Key>)>,
    plays: u64,
    then: WithAlbums,
}

#[derive(Default)]
pub(super) struct Session {
    media: Option<Media>,
    pub(super) kept: Option<queue::Keeper>,
    left_off: Option<(Resume, f64)>,
    left_off_saved: Option<(Option<PathBuf>, State)>,
}

fn shared_folder(songs: &[PathBuf]) -> Option<PathBuf> {
    let mut dir = songs.first()?.parent()?.to_path_buf();
    while !songs.iter().all(|s| s.starts_with(&dir)) {
        dir = dir.parent()?.to_path_buf();
    }
    Some(dir)
}

fn next_folder(from: &Path, root: &Path, show_hidden: bool, songs_of: impl Fn(&Path) -> Vec<PathBuf>) -> Option<(PathBuf, Vec<PathBuf>)> {
    let mut at = from.to_path_buf();
    while at != root && at.starts_with(root) {
        let parent = at.parent()?.to_path_buf();
        let folders: Vec<PathBuf> = fsx::list(&parent, show_hidden).into_iter().filter(|e| e.kind == Kind::Folder).map(|e| e.path).collect();
        if let Some(i) = folders.iter().position(|f| *f == at) {
            for f in &folders[i + 1..] {
                let songs = songs_of(f);
                if !songs.is_empty() {
                    return Some((f.clone(), songs));
                }
            }
        }
        at = parent;
    }
    None
}

fn resume_place(songs: &[PathBuf], r: &Resume) -> Option<(usize, f64)> {
    let found = songs.iter().enumerate().filter(|(_, s)| **s == r.song).map(|(i, _)| i).min_by_key(|i| i.abs_diff(r.index));
    match found {
        Some(i) => Some((i, r.seconds)),
        None if r.index < songs.len() => Some((r.index, 0.0)),
        None => None,
    }
}

impl App {
    pub fn restore_queue(&mut self) {
        let (keeper, songs) = queue::Keeper::open(queue::Keeper::default_file());
        self.session.kept = Some(keeper);
        if !songs.is_empty() {
            self.follow = shared_folder(&songs).filter(|d| d.starts_with(&self.folders.root) && *d != self.folders.root).map(|d| (d, false));
            match self.settings.resume.as_ref().and_then(|r| resume_place(&songs, r)) {
                Some((index, seconds)) => self.engine.load_queue_at(songs, index, seconds),
                None => self.engine.load_queue(songs),
            }
            self.settle_engine();
        }
    }

    pub(super) fn copy_path(&mut self, path: &Path, why: &str) {
        let text = path.to_string_lossy();
        self.osc_out.push(reveal::clipboard_escape(&text));
        self.say(format!("{why}: {}", fsx::contract_tilde(&text)));
    }

    pub(super) fn open_about_link(&mut self) {
        self.overlay = None;
        let url = ui::ABOUT_URL;
        if reveal::open_url(url) {
            self.say("opening github.com/xgabrielmartin");
        } else {
            self.osc_out.push(reveal::clipboard_escape(url));
            self.say(format!("couldn't open a browser; copied {url}"));
        }
    }

    pub(super) fn reveal(&mut self, path: PathBuf) {
        self.keep_an_eye_on_folders();
        let tx = self.reveals.0.clone();
        let show = move || {
            let shown = reveal::show(&path);
            let _ = tx.send((path, shown));
        };
        let _ = thread::Builder::new().name("urchin-reveal".into()).spawn(show);
    }

    pub(super) fn reveal_results(&mut self) {
        while let Ok((path, shown)) = self.reveals.1.try_recv() {
            use reveal::Shown;
            let name = short_name(&path);
            match shown {
                Shown::Selected => {
                    let place = match reveal::label() {
                        "Show in Finder" => "Finder",
                        "Show in Explorer" => "Explorer",
                        _ => "your file manager",
                    };
                    self.say(format!("showing {name} in {place}"));
                }
                Shown::Folder => {
                    let folder = path.parent().map(short_name).unwrap_or_default();
                    self.say(format!("opened {folder} (your file manager can't highlight {name})"));
                }
                Shown::NoDesktop => self.copy_path(&path, "no desktop here to show it on; copied the path"),
                Shown::Failed => self.copy_path(&path, "couldn't open a file manager; copied the path"),
            }
        }
    }

    pub(crate) fn continue_into_next_folder(&mut self) {
        if !self.settings.continue_folders || self.settings.repeat != Repeat::Off || self.status.state != State::Playing {
            return;
        }
        if self.reading_albums.is_some() {
            return;
        }
        let Some((from, shuffled)) = self.follow.clone() else { return };
        let len = self.status.queue.len();
        if self.status.playing_index() != len.checked_sub(1) {
            return;
        }
        let show_hidden = self.settings.show_hidden;
        let found = next_folder(&from, &self.folders.root, show_hidden, |dir| fsx::collect_tracks_in(dir, &self.folders.order));
        let Some((next, songs)) = found else {
            self.follow = None;
            return;
        };
        self.mix_if(shuffled, songs, move |app, songs| {
            app.say(format!("next up: {} ({})", short_name(&next), plural_songs(songs.len())));
            app.engine.enqueue(songs, false);
            app.follow = Some((next, shuffled));
        });
    }

    pub(super) fn track_left_off(&mut self) {
        if self.session.kept.is_none() {
            return;
        }
        if let Some(song) = self.status.current() {
            let point = Resume { song: song.clone(), index: self.status.index, seconds: self.status.position };
            self.session.left_off = Some((point, self.status.duration));
        }
        let now = (self.status.current().cloned(), self.status.state);
        match &self.session.left_off_saved {
            None => self.session.left_off_saved = Some(now),
            Some(was) if *was != now => {
                self.session.left_off_saved = Some(now);
                self.save_left_off();
            }
            _ => {}
        }
    }

    pub(super) fn save_left_off(&mut self) {
        let point = self.session.left_off.clone().and_then(|(mut p, duration)| {
            if duration > 0.0 && p.seconds >= duration - (duration / 10.0).min(1.0) {
                let next = self.status.queue.get(p.index + 1)?.clone();
                p = Resume { song: next, index: p.index + 1, seconds: 0.0 };
            }
            p.seconds = (p.seconds * 10.0).round() / 10.0;
            Some(p)
        });
        if self.settings.resume != point {
            self.settings.resume = point;
            self.settings.save();
        }
    }

    pub fn restore_order(&mut self) {
        self.folders.order = Order::open(Order::default_file());
        for c in &mut self.folders.levels {
            let selected = c.selected.and_then(|i| c.entries.get(i)).map(|e| e.path.clone());
            self.folders.order.apply(&c.dir, &mut c.entries);
            c.selected = selected.and_then(|p| c.entries.iter().position(|e| e.path == p));
        }
    }

    pub fn use_tag_cache(&mut self) {
        self.tag_cache = Some(library::cache_file());
    }

    pub(super) fn mix_if(&mut self, shuffle: bool, mut songs: Vec<PathBuf>, then: impl FnOnce(&mut App, Vec<PathBuf>) + 'static) {
        if shuffle && self.settings.shuffle_albums {
            self.with_albums(songs, |app, mut songs, keys| {
                albums::shuffle(&mut songs, &keys, queue::clock_seed());
                then(app, songs);
            });
            return;
        }
        if shuffle {
            queue::shuffle(&mut songs, queue::clock_seed());
        }
        then(self, songs);
    }

    pub(super) fn with_albums(&mut self, songs: Vec<PathBuf>, then: impl FnOnce(&mut App, Vec<PathBuf>, Vec<albums::Key>) + 'static) {
        let (tx, rx) = mpsc::channel();
        let cache = self.tag_cache.clone();
        let read = move || {
            let keys = albums::keys(&songs, cache.as_deref());
            let _ = tx.send((songs, keys));
        };
        if thread::Builder::new().name("urchin-albums".into()).spawn(read).is_err() {
            self.say("couldn't read the album tags");
            return;
        }
        match rx.recv_timeout(SOON) {
            Ok((songs, keys)) => {
                self.reading_albums = None;
                then(self, songs, keys);
            }
            Err(_) => {
                self.say("reading the album tags…");
                self.reading_albums = Some(ReadingAlbums { rx, plays: self.engine.plays_sent(), then: Box::new(then) });
            }
        }
    }

    pub(super) fn finish_reading_albums(&mut self) {
        let Some(reading) = self.reading_albums.take_if(|r| r.plays == self.engine.plays_sent()) else {
            self.reading_albums = None;
            return;
        };
        match reading.rx.try_recv() {
            Ok((songs, keys)) => (reading.then)(self, songs, keys),
            Err(TryRecvError::Empty) => self.reading_albums = Some(reading),
            Err(TryRecvError::Disconnected) => self.say("couldn't read the album tags"),
        }
    }

    pub fn next_album_index(&self) -> Result<usize, &'static str> {
        let Some(at) = self.status.playing_index() else { return Err("nothing is playing") };
        let queue = &self.status.queue;
        let Some(here) = queue.get(at) else { return Err("nothing is playing") };
        let tags = library::TagReader::open(self.tag_cache.as_deref());
        let album = |song: &Path| albums::key(song, &tags.tags(song));
        let here = album(here);
        let next = (at + 1..queue.len()).find(|&i| album(&queue[i]) != here);
        match next {
            Some(i) => Ok(i),
            None if self.settings.repeat == Repeat::All => Ok(0),
            None => Err("this is the last album in the queue"),
        }
    }

    pub(super) fn next_album(&mut self) {
        match self.next_album_index() {
            Ok(to) => {
                let song = self.status.queue[to].clone();
                self.engine.jump(to, song);
                self.settle_engine();
            }
            Err(why) => self.say(why),
        }
    }

    pub(super) fn save_settled(&mut self) {
        let now = Instant::now();
        if let Some(kept) = self.session.kept.as_mut() {
            kept.keep_settled(&self.status.queue, now);
        }
        self.folders.order.save_settled(now);
    }

    pub fn save_waiting(&mut self) {
        if let Some(kept) = self.session.kept.as_mut() {
            kept.keep(&self.status.queue);
        }
        self.folders.order.save_now();
    }

    pub fn enable_media_controls(&mut self, send: impl Fn(MediaEvent) + Send + Sync + 'static) {
        self.session.media = Media::start(send);
    }

    pub(super) fn poll_media(&mut self) {
        if let Some(media) = self.session.media.as_mut() {
            media.update(&self.status, self.engine.volume(), self.settings.repeat);
        }
    }

    pub fn on_media(&mut self, event: MediaEvent) {
        self.status = self.engine.status();
        crate::trace::tlog!("media key: {event:?} (player {:?})", self.status.state);
        let playing = self.status.state == State::Playing;
        match event {
            MediaEvent::Toggle => self.media_play_pause(),
            MediaEvent::Play if !playing => self.media_play_pause(),
            MediaEvent::Pause if playing => self.media_play_pause(),
            MediaEvent::Play | MediaEvent::Pause => {}
            MediaEvent::Next => self.run(Action::Next),
            MediaEvent::Previous => self.run(Action::Previous),
            MediaEvent::Stop => self.run(Action::Stop),
            MediaEvent::Quit => self.run(Action::Quit),
            MediaEvent::SeekBy(by) => self.run(Action::SeekBy(by)),
            MediaEvent::SeekTo(to) => self.engine.seek(to),
            MediaEvent::Volume(volume) => self.set_volume(volume),
            MediaEvent::Repeat(repeat) => self.set_repeat(repeat),
        }
    }

    fn media_play_pause(&mut self) {
        if self.status.state == State::Stopped && self.engine.caught_up(&self.status) {
            self.run(Action::PlayPause);
        } else {
            self.engine.media_toggle_pause();
        }
    }
}
