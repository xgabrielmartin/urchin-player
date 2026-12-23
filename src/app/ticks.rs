use std::path::PathBuf;

use crossterm::event::{KeyModifiers, MouseEvent};

use super::{Action, App, MenuItem, Overlay, Target, TickRow, View};
use crate::fsx::{self, Kind};
use crate::library;
use crate::marks::Marks;

impl App {
    pub fn active_row(&self) -> Option<TickRow> {
        match &self.overlay {
            Some(Overlay::Search(s)) => return (s.count() > 0).then_some(TickRow::Search(s.selected)),
            Some(_) => return None,
            None => {}
        }
        match &self.view {
            View::Queue(v) => (!self.status.queue.is_empty()).then_some(TickRow::Queue(v.selected)),
            View::Playlists(v) => (v.on_songs && !v.songs.is_empty()).then_some(TickRow::Playlist(v.song_selected)),
            View::Library(v) => (v.focus == library::SONGS && !v.songs.is_empty()).then_some(TickRow::Library(v.song_selected)),
            View::Folders => {
                let col = self.folders.focus;
                let c = self.folders.levels.get(col)?;
                c.selected.filter(|&i| i < c.entries.len()).map(|row| TickRow::Folder { col, row })
            }
        }
    }

    fn marks_of(&mut self, t: TickRow) -> Option<&mut Marks> {
        match t {
            TickRow::Folder { col, .. } => self.folders.levels.get_mut(col).map(|c| &mut c.marks),
            TickRow::Queue(_) => self.view.queue_mut().map(|v| &mut v.marks),
            TickRow::Playlist(_) => self.view.playlists_mut().map(|v| &mut v.song_marks),
            TickRow::Library(_) => self.view.library_mut().map(|v| &mut v.song_marks),
            TickRow::Search(_) => None,
        }
    }

    pub(super) fn search_path(&self, i: usize) -> Option<PathBuf> {
        match &self.overlay {
            Some(Overlay::Search(s)) => s.result(i).map(|x| x.path.clone()),
            _ => None,
        }
    }

    pub fn is_ticked(&self, t: TickRow) -> bool {
        match t {
            TickRow::Folder { col, row } => self.folders.levels.get(col).is_some_and(|c| c.marks.contains(&row)),
            TickRow::Queue(i) => self.view.queue().is_some_and(|v| v.marks.contains(&i)),
            TickRow::Playlist(i) => self.view.playlists().is_some_and(|v| v.song_marks.contains(&i)),
            TickRow::Library(i) => self.view.library().is_some_and(|v| v.song_marks.contains(&i)),
            TickRow::Search(i) => match (&self.overlay, self.search_path(i)) {
                (Some(Overlay::Search(s)), Some(p)) => s.marks.contains(&p),
                _ => false,
            },
        }
    }

    pub(super) fn set_tick(&mut self, t: TickRow, on: Option<bool>) -> bool {
        let on = on.unwrap_or_else(|| !self.is_ticked(t));
        if let TickRow::Search(i) = t {
            if let (Some(p), Some(s)) = (self.search_path(i), self.search_mut()) {
                s.marks.set(p, on);
            }
        } else if let Some(m) = self.marks_of(t) {
            m.set(t.row(), on);
        }
        on
    }

    pub(super) fn tick_range(&mut self, a: TickRow, b: TickRow, on: bool) {
        if let TickRow::Search(_) = a {
            for i in a.row().min(b.row())..=a.row().max(b.row()) {
                self.set_tick(a.at(i), Some(on));
            }
            if let (Some(p), Some(s)) = (self.search_path(b.row()), self.search_mut()) {
                s.marks.anchor = Some(p);
            }
        } else if let Some(m) = self.marks_of(a) {
            m.set_range(a.row(), b.row(), on);
        }
    }

    pub(super) fn extend_ticks(&mut self, t: TickRow) {
        if let TickRow::Search(i) = t {
            let from = match &self.overlay {
                Some(Overlay::Search(s)) => s.marks.anchor.as_ref().and_then(|p| (0..s.count()).find(|&k| s.result(k).is_some_and(|x| x.path == *p))),
                _ => None,
            };
            self.tick_range(t.at(from.unwrap_or(i)), t, true);
        } else if let Some(m) = self.marks_of(t) {
            m.extend_to(t.row());
        }
    }

    pub fn tick_count(&self) -> usize {
        match &self.overlay {
            Some(Overlay::Search(s)) => return s.marks.len(),
            Some(_) => return 0,
            None => {}
        }
        match &self.view {
            View::Queue(v) => v.marks.len(),
            View::Playlists(v) if v.on_songs => v.song_marks.len(),
            View::Library(v) if v.focus == library::SONGS => v.song_marks.len(),
            View::Playlists(_) | View::Library(_) => 0,
            View::Folders => self.folders.levels.get(self.folders.focus).map_or(0, |c| c.marks.len()),
        }
    }

    pub(super) fn clear_ticks(&mut self) -> bool {
        if self.tick_count() == 0 {
            return false;
        }
        if let Some(s) = self.search_mut() {
            s.marks.clear();
            return true;
        }
        match &mut self.view {
            View::Queue(v) => v.marks.clear(),
            View::Playlists(v) => v.song_marks.clear(),
            View::Library(v) => v.song_marks.clear(),
            View::Folders => {
                if let Some(c) = self.folders.levels.get_mut(self.folders.focus) {
                    c.marks.clear();
                }
            }
        }
        true
    }

    pub(super) fn ticked_songs(&self) -> Option<Vec<PathBuf>> {
        if self.tick_count() == 0 {
            return None;
        }
        if let Some(Overlay::Search(s)) = &self.overlay {
            return Some(s.ticked_paths());
        }
        match &self.view {
            View::Queue(v) => return Some(v.marks.iter().filter_map(|&i| self.status.queue.get(i).cloned()).collect()),
            View::Playlists(v) => return Some(v.song_marks.iter().filter_map(|&i| v.songs.get(i).cloned()).collect()),
            View::Library(v) => {
                let ix = v.index()?;
                return Some(v.song_marks.iter().filter_map(|&i| v.songs.get(i)).map(|&t| ix.tracks[t as usize].path.clone()).collect());
            }
            View::Folders => {}
        }
        let c = self.folders.levels.get(self.folders.focus)?;
        let mut songs = Vec::new();
        for e in c.marks.iter().filter_map(|&i| c.entries.get(i)) {
            match e.kind {
                Kind::Track => songs.push(e.path.clone()),
                Kind::Folder => songs.extend(fsx::collect_tracks_in(&e.path, &self.folders.order)),
            }
        }
        Some(songs)
    }

    pub(super) fn ticked_menu(&self) -> Option<Vec<MenuItem>> {
        let n = self.tick_count();
        if n == 0 {
            return None;
        }
        let any = PathBuf::new();
        let mut items = vec![MenuItem::heading(&format!("{n} ticked"))];
        let to_playlist = MenuItem::new("Add to Playlist", "›", Action::AddToPlaylistMenu(any));
        if matches!(self.overlay, Some(Overlay::Search(_))) {
            items.push(MenuItem::new("Play", "Enter", Action::SearchPlay));
            items.push(MenuItem::new("Play Next", "", Action::SearchPlayNext));
            items.push(MenuItem::new("Add to Queue", "", Action::SearchAddToQueue));
            items.push(to_playlist);
        } else if matches!(self.view, View::Queue(_)) {
            items.push(MenuItem::new("Move Up", "Shift+K", Action::QueueMoveUp));
            items.push(MenuItem::new("Move Down", "Shift+J", Action::QueueMoveDown));
            items.push(MenuItem::new("Remove", "Del", Action::QueueRemove));
            items.push(to_playlist);
        } else {
            items.push(MenuItem::new("Play", "Enter", Action::PlaySelection));
            items.push(MenuItem::new("Shuffle", "", Action::ShuffleSelection));
            items.push(MenuItem::new("Play Next", "Shift+N", Action::PlayNext));
            items.push(MenuItem::new("Add to Queue", "Shift+Q", Action::AddToQueue));
            items.push(to_playlist);
            let c = &self.folders.levels[self.folders.focus];
            if !self.in_view() && c.marks.iter().all(|&i| c.entries.get(i).is_some_and(|e| e.kind == Kind::Track)) {
                items.push(MenuItem::sep());
                items.push(MenuItem::new("Move Up", "Shift+K", Action::MoveSongUp));
                items.push(MenuItem::new("Move Down", "Shift+J", Action::MoveSongDown));
            }
        }
        items.push(MenuItem::sep());
        items.push(MenuItem::new("Clear Ticks", "Esc", Action::ClearTicks));
        Some(items)
    }

    pub(super) fn play_ticked(&mut self, shuffle: bool) {
        let Some(songs) = self.ticked_songs() else { return };
        if songs.is_empty() {
            self.say("there is nothing to play in what's ticked");
            return;
        }
        self.mix_if(shuffle, songs, |app, songs| {
            app.solo.after = None;
            app.follow = None;
            app.engine.play(songs, 0);
        });
    }

    pub(super) fn step_active(&mut self) {
        let h = self.drawn.column_height.max(1);
        match self.active_row() {
            Some(TickRow::Search(_)) => self.search_step(1),
            Some(TickRow::Queue(_)) => self.queue_step(1),
            Some(TickRow::Playlist(_)) => {
                if let Some(v) = self.view.playlists_mut() {
                    v.step(1, h);
                }
            }
            Some(TickRow::Library(_)) => {
                if let Some(v) = self.view.library_mut() {
                    v.step(1, h);
                }
            }
            Some(TickRow::Folder { .. }) => self.move_selection(1),
            None => {}
        }
    }

    pub(super) fn use_list_of(&mut self, t: TickRow) {
        match t {
            TickRow::Folder { col, row } if col != self.folders.focus => self.select(col, row),
            TickRow::Playlist(_) => {
                if let Some(v) = self.view.playlists_mut() {
                    v.on_songs = true;
                }
            }
            _ => {}
        }
    }

    pub(super) fn tick_mouse(&mut self, target: Option<&Target>, m: MouseEvent) -> bool {
        let Some(t) = target else { return false };
        if let Target::Tick(row) = *t {
            self.use_list_of(row);
            let on = self.set_tick(row, None);
            self.pointer.drag = Some(Target::Tick(row));
            self.pointer.tick_drag = Some((row, on));
            return true;
        }
        let ctrl = m.modifiers.contains(KeyModifiers::CONTROL);
        let shift = m.modifiers.contains(KeyModifiers::SHIFT);
        let Some(row) = TickRow::of(t).filter(|_| ctrl || shift) else { return false };
        self.use_list_of(row);
        if shift {
            self.extend_ticks(row);
        } else {
            self.set_tick(row, None);
        }
        true
    }
}
