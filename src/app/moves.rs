use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::Receiver;

use super::{App, short_name};
use crate::eq;
use crate::fingerprint;
use crate::fsx::{self, Kind};
use crate::lock::Lock;

#[derive(Clone, Copy, Default)]
struct Lost {
    songs: bool,
    folders: bool,
}

pub(super) struct Moves {
    done: std::collections::HashMap<PathBuf, Option<String>>,
    asked: std::collections::HashSet<PathBuf>,
    tx: std::sync::mpsc::Sender<(PathBuf, Option<String>)>,
    rx: Receiver<(PathBuf, Option<String>)>,
    song: Option<PathBuf>,
    lost: Option<Receiver<Lost>>,
    find_song: bool,
    found_song: bool,
    pub(super) folder: Option<(PathBuf, Vec<PathBuf>, bool)>,
}

impl Moves {
    pub(super) fn new() -> Moves {
        let (tx, rx) = std::sync::mpsc::channel();
        Moves { done: Default::default(), asked: Default::default(), tx, rx, song: None, lost: None, find_song: false, found_song: false, folder: None }
    }

    fn look_for_lost(&mut self, songs: Vec<String>, folders: Vec<String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.lost = Some(rx);
        if songs.is_empty() && folders.is_empty() {
            let _ = tx.send(Lost::default());
            return;
        }
        let look = move || {
            let any_gone = |paths: &[String]| paths.iter().any(|p| eq::gone(p));
            let _ = tx.send(Lost { songs: any_gone(&songs), folders: any_gone(&folders) });
        };
        let _ = std::thread::Builder::new().name("urchin-moved".into()).spawn(look);
    }

    fn ask(&mut self, paths: &[PathBuf]) {
        let new: Vec<PathBuf> = paths.iter().filter(|p| !self.done.contains_key(*p) && !self.asked.contains(*p)).cloned().collect();
        if new.is_empty() {
            return;
        }
        self.asked.extend(new.iter().cloned());
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new().name("urchin-fingerprint".into()).spawn(move || {
            for p in new {
                let print = fingerprint::of(&p);
                if tx.send((p, print)).is_err() {
                    break;
                }
            }
        });
    }

    fn collect(&mut self) {
        while let Ok((p, print)) = self.rx.try_recv() {
            self.asked.remove(&p);
            self.done.insert(p, print);
        }
    }

    fn get(&self, p: &Path) -> Option<Option<&String>> {
        self.done.get(p).map(|o| o.as_ref())
    }
}

pub fn refresh_stale_prints(store: &Mutex<eq::Store>) {
    let (songs, folders) = store.locked().stale_prints();
    for song in songs {
        let print = fingerprint::of(&song);
        store.locked().refresh_print(&song, print);
    }
    for dir in folders {
        let prints: Vec<String> = folder_print_songs(&dir).iter().filter_map(|p| fingerprint::of(p)).collect();
        store.locked().refresh_folder_prints(&dir, prints);
    }
    store.locked().save_if_changed();
}

pub(super) fn folder_print_songs(dir: &Path) -> Vec<PathBuf> {
    fsx::list(dir, true).into_iter().filter(|e| e.kind == Kind::Track).take(eq::FOLDER_PRINTS).map(|e| e.path).collect()
}

impl App {
    pub fn follow_moved_files(&mut self) {
        self.moves = Some(Moves::new());
        let store = self.eq_store.clone();
        if store.locked().stale_prints() != (Vec::new(), Vec::new()) {
            let _ = std::thread::Builder::new().name("urchin-reprint".into()).spawn(move || refresh_stale_prints(&store));
        }
    }

    pub(crate) fn follow_moves(&mut self) {
        let Some(m) = self.moves.as_mut() else { return };
        m.collect();
        let Some(song) = self.status.current().cloned() else { return };
        let Some(dir) = song.parent().map(Path::to_path_buf) else { return };
        let store = self.eq_store.clone();

        if m.song.as_ref() != Some(&song) {
            m.song = Some(song.clone());
            m.found_song = false;
            m.find_song = false;
            m.folder = None;
            let s = store.locked();
            let songs = if s.has(&song) { Vec::new() } else { s.printed_songs() };
            let folders = if s.folder_preset_for(&song).is_some() { Vec::new() } else { s.printed_folders() };
            drop(s);
            m.look_for_lost(songs, folders);
        }
        if let Some(lost) = m.lost.as_ref().and_then(|rx| rx.try_recv().ok()) {
            m.lost = None;
            m.find_song = lost.songs;
            if lost.folders || store.locked().wants_folder_prints(&dir) {
                m.folder = Some((dir.clone(), folder_print_songs(&dir), lost.folders));
            }
        }

        let (wants, find) = {
            let s = store.locked();
            (s.wants_print(&song), m.find_song && !s.has(&song))
        };
        if wants || find {
            match m.get(&song).map(|p| p.cloned()) {
                None => m.ask(std::slice::from_ref(&song)),
                Some(None) => m.find_song = false,
                Some(Some(print)) => {
                    m.find_song = false;
                    let mut s = store.locked();
                    if wants {
                        s.set_print(&song, print);
                    } else if s.relink_song(&song, &print) {
                        s.save_if_changed();
                        drop(s);
                        m.found_song = true;
                        self.engine.refresh_curves();
                        self.say("found this song's EQ again: the file was moved or renamed");
                    }
                }
            }
        }

        let Some(m) = self.moves.as_mut() else { return };
        let Some((dir, songs, find)) = m.folder.clone() else { return };
        let found_song = m.found_song;
        let missing: Vec<PathBuf> = songs.iter().filter(|p| m.get(p).is_none()).cloned().collect();
        if !missing.is_empty() {
            m.ask(&missing);
            return;
        }
        m.folder = None;
        let prints: Vec<String> = songs.iter().filter_map(|p| m.get(p).flatten().cloned()).collect();
        let mut s = store.locked();
        if s.wants_folder_prints(&dir) {
            s.set_folder_prints(&dir, prints);
        } else if find && let Some(id) = s.relink_folder(&dir, &prints) {
            s.save_if_changed();
            let name = s.preset_name(id);
            drop(s);
            self.engine.refresh_curves();
            self.say(if found_song {
                format!("found this song's EQ and {}'s preset ({name}) again: they were moved or renamed", short_name(&dir))
            } else {
                format!("found {}'s preset ({name}) again: the folder was moved or renamed", short_name(&dir))
            });
        }
    }
}
