use std::path::{Path, PathBuf};

use super::App;
use crate::audio::State;

pub const SOLO_AFTER_SECS: f64 = 5.0;

pub const RESUME_SOLO_AFTER_SECS: f64 = 30.0;

#[derive(Default)]
pub struct Solo {
    pub on: bool,
    pub(super) after: Option<u64>,
    seen: bool,
    resume: Option<(u64, PathBuf, f64)>,
    origin: Option<(u64, PathBuf)>,
}

impl App {
    pub fn check_solo(&mut self) {
        self.check_resume_solo();
        let Some(serial) = self.solo.after else {
            self.solo.origin = None;
            return;
        };
        let here = self.current_dir();
        if self.solo.origin.as_ref().is_none_or(|(s, _)| *s != serial) {
            self.solo.origin = Some((serial, here.clone()));
        }
        let origin = self.solo.origin.as_ref().map(|(_, d)| d.clone()).unwrap_or_default();
        if here != origin && !self.listening_in_this_folder() {
            if self.status.plays >= serial
                && self.status.state == State::Playing
                && let Some(song) = self.status.current().cloned()
            {
                self.solo.after = None;
                self.solo.origin = None;
                self.solo.resume = Some((self.status.plays, song, self.status.position + RESUME_SOLO_AFTER_SECS));
            }
            return;
        }
        if self.in_view() {
            return;
        }
        if self.status.plays >= serial && self.status.state == State::Playing && self.status.position >= SOLO_AFTER_SECS {
            self.solo.after = None;
            self.enter_solo();
        }
    }

    fn check_resume_solo(&mut self) {
        if self.solo.on {
            self.solo.seen = true;
            self.solo.resume = None;
            return;
        }
        let song = self.status.current().cloned();
        if std::mem::take(&mut self.solo.seen) {
            if let (State::Playing, Some(song)) = (self.status.state, song)
                && self.solo.after.is_none()
            {
                self.solo.resume = Some((self.status.plays, song, self.status.position + RESUME_SOLO_AFTER_SECS));
            }
            return;
        }
        let Some((serial, expected, at)) = self.solo.resume.clone() else { return };
        if self.status.plays != serial || song.as_ref() != Some(&expected) || self.solo.after.is_some() {
            self.solo.resume = None;
            return;
        }
        if self.in_view() || self.overlay.is_some() || self.menu.is_some() || self.status.state != State::Playing {
            return;
        }
        if self.status.position >= at {
            self.solo.resume = None;
            self.enter_solo();
            self.solo.seen = true;
        }
    }

    pub(super) fn touch_resume_solo(&mut self) {
        if let Some((_, _, at)) = self.solo.resume.as_mut() {
            *at = self.status.position + RESUME_SOLO_AFTER_SECS;
        }
    }

    pub(super) fn listening_in_this_folder(&self) -> bool {
        self.status.state == State::Playing
            && self.status.current().and_then(|song| song.parent()).is_some_and(|folder| folder == self.folders.levels[self.folders.focus].dir.as_path())
    }

    pub(super) fn enter_solo(&mut self) {
        let Some(song) = self.status.current().cloned() else { return };
        let Some(folder) = song.parent().map(Path::to_path_buf) else { return };
        if self.folders.levels[self.folders.focus].dir != folder {
            self.navigate_to(&folder);
        }
        if let Some(i) = self.folders.levels[self.folders.focus].entries.iter().position(|e| e.path == song) {
            self.select(self.folders.focus, i);
        }
        self.solo.on = true;
    }

    pub fn toolbar_hidden(&self) -> bool {
        self.settings.compact && (self.solo.on || !self.bars.toolbar_woken) && !self.in_view() && !self.toolbar_peeking()
    }

    fn toolbar_peeking(&self) -> bool {
        self.pointer.row == Some(self.drawn.toolbar_row)
    }
}
