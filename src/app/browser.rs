use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::MouseEvent;
use ratatui::layout::Rect;

use super::{App, Target, View};
use crate::fsx::{self, Entry, Kind};
use crate::marks::{self, Marks};
use crate::order::Order;
use crate::scroll;

const DIR_CHECK: Duration = Duration::from_secs(1);

const WATCH_FOR: Duration = Duration::from_secs(10 * 60);

pub struct Column {
    pub dir: PathBuf,
    pub entries: Vec<Entry>,
    pub selected: Option<usize>,
    pub offset: usize,
    pub marks: Marks,
}

impl Column {
    pub(super) fn new(dir: PathBuf, show_hidden: bool, order: &Order) -> Column {
        let entries = fsx::list_in(&dir, show_hidden, order);
        Column { dir, entries, selected: None, offset: 0, marks: Default::default() }
    }
}

pub struct Folders {
    pub root: PathBuf,
    pub levels: Vec<Column>,
    pub focus: usize,
    pub(super) back: Vec<PathBuf>,
    pub(super) forward: Vec<PathBuf>,
    pub(super) order: Order,
    checked_at: Instant,
    watch_until: Option<Instant>,
    stamps: Vec<(PathBuf, Option<SystemTime>)>,
}

impl Folders {
    pub(super) fn new(root: PathBuf, show_hidden: bool) -> Folders {
        let order = Order::empty();
        let levels = vec![Column::new(root.clone(), show_hidden, &order)];
        Folders { root, levels, focus: 0, back: Vec::new(), forward: Vec::new(), order, checked_at: Instant::now(), watch_until: None, stamps: Vec::new() }
    }
}

fn dir_time(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir).and_then(|m| m.modified()).ok()
}

impl App {
    pub fn current_dir(&self) -> PathBuf {
        self.folders.levels[self.folders.focus].dir.clone()
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        let col = &self.folders.levels[self.folders.focus];
        col.selected.and_then(|i| col.entries.get(i))
    }

    pub(super) fn sync_preview(&mut self) {
        self.folders.levels.truncate(self.folders.focus + 1);
        let show_hidden = self.settings.show_hidden;
        if let Some(e) = self.selected_entry().cloned()
            && e.kind == Kind::Folder
        {
            self.folders.levels.push(Column::new(e.path, show_hidden, &self.folders.order));
        }
    }

    pub(crate) fn select(&mut self, col: usize, row: usize) {
        if col >= self.folders.levels.len() {
            return;
        }
        self.folders.focus = col;
        let c = &mut self.folders.levels[col];
        if c.entries.is_empty() {
            return;
        }
        let row = row.min(c.entries.len() - 1);
        c.selected = Some(row);
        self.ensure_visible(col);
        self.sync_preview();
    }

    pub(super) fn ensure_visible(&mut self, col: usize) {
        let c = &mut self.folders.levels[col];
        if let Some(row) = c.selected {
            c.offset = scroll::to_show(row, c.offset, self.drawn.column_height);
        }
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        let at = self.folders.levels[self.folders.focus].selected.unwrap_or(0);
        self.select(self.folders.focus, at.saturating_add_signed(delta));
    }

    pub(super) fn enter_selected(&mut self) {
        if let Some(e) = self.selected_entry().cloned()
            && e.kind == Kind::Folder
            && self.folders.levels.len() > self.folders.focus + 1
        {
            self.folders.back.push(self.current_dir());
            self.folders.forward.clear();
            self.folders.focus += 1;
            if !self.folders.levels[self.folders.focus].entries.is_empty() && self.folders.levels[self.folders.focus].selected.is_none() {
                self.folders.levels[self.folders.focus].selected = Some(0);
                self.sync_preview();
            }
        }
    }

    pub fn can_go_up(&self) -> bool {
        self.folders.focus > 0 || self.folders.root.parent().is_some()
    }

    pub(super) fn go_up(&mut self) {
        if self.folders.focus > 0 {
            self.folders.back.push(self.current_dir());
            self.folders.forward.clear();
            self.folders.focus -= 1;
            self.sync_preview();
        } else if let Some(parent) = self.folders.root.parent().map(Path::to_path_buf) {
            let child = self.folders.root.clone();
            self.folders.back.push(child.clone());
            self.folders.forward.clear();
            self.set_root(parent);
            if let Some(i) = self.folders.levels[0].entries.iter().position(|e| e.path == child) {
                self.select(0, i);
            }
        }
    }

    pub fn can_go_down(&self) -> bool {
        self.folders.levels.len() > self.folders.focus + 1 && self.selected_entry().is_some_and(|e| e.kind == Kind::Folder)
    }

    pub(super) fn nav_back(&mut self) {
        self.solo.on = false;
        self.go_up();
    }

    pub(super) fn nav_forward(&mut self) {
        self.solo.on = false;
        self.enter_selected();
    }

    pub(super) fn set_root(&mut self, root: PathBuf) {
        if let Some(scan) = self.library_scan.take_if(|s| !s.is_of(&root)) {
            scan.stop();
        }
        self.folders.root = root.clone();
        self.folders.levels = vec![Column::new(root, self.settings.show_hidden, &self.folders.order)];
        self.folders.focus = 0;
        if !self.folders.levels[0].entries.is_empty() {
            self.folders.levels[0].selected = Some(0);
        }
        self.sync_preview();
    }

    pub fn navigate_to(&mut self, dir: &Path) {
        let rel = dir.strip_prefix(&self.folders.root).ok().map(Path::to_path_buf);
        let Some(rel) = rel else {
            self.set_root(dir.to_path_buf());
            return;
        };
        self.folders.levels.truncate(1);
        self.folders.focus = 0;
        let mut col = 0;
        for comp in rel.components() {
            let name = comp.as_os_str().to_string_lossy().to_string();
            let Some(i) = self.folders.levels[col].entries.iter().position(|e| e.name == name) else { break };
            self.select(col, i);
            if self.folders.levels.len() <= col + 1 {
                break;
            }
            col += 1;
            self.folders.focus = col;
        }
        let c = &mut self.folders.levels[self.folders.focus];
        if c.selected.is_none() && !c.entries.is_empty() {
            c.selected = Some(0);
            self.sync_preview();
        }
    }

    pub(super) fn history_go(&mut self, back: bool) {
        let (from, to) = if back { (&mut self.folders.back, &mut self.folders.forward) } else { (&mut self.folders.forward, &mut self.folders.back) };
        if let Some(dir) = from.pop() {
            to.push(self.folders.levels[self.folders.focus].dir.clone());
            self.navigate_to(&dir);
        }
    }

    pub fn open_folder(&mut self, dir: &Path) {
        let dir = dir.to_path_buf();
        self.view = View::Folders;
        self.solo.on = false;
        self.folders.back.push(self.current_dir());
        self.folders.forward.clear();
        self.navigate_to(&dir);
        self.settings.touch_recent(&dir);
        self.settings.save();
    }

    pub(super) fn open_known_folder(&mut self, dir: &Path) {
        if dir.is_dir() {
            self.open_folder(dir);
        } else {
            self.say(format!("{} isn't available right now", fsx::contract_tilde(&dir.to_string_lossy())));
        }
    }

    pub(super) fn keep_an_eye_on_folders(&mut self) {
        self.folders.watch_until = Some(Instant::now() + WATCH_FOR);
        self.check_folders();
    }

    pub(super) fn watch_folders(&mut self) {
        let Some(until) = self.folders.watch_until else { return };
        if Instant::now() >= until {
            self.folders.watch_until = None;
        } else if self.folders.checked_at.elapsed() >= DIR_CHECK {
            self.check_folders();
        }
    }

    pub fn on_focus_lost(&mut self) {
        self.pointer.row = None;
        self.bars.menu_peek = false;
    }

    pub fn on_focus(&mut self) {
        if self.folders.watch_until.take().is_some() {
            self.check_folders();
        }
    }

    pub(crate) fn check_folders(&mut self) {
        self.folders.checked_at = Instant::now();
        let now: Vec<(PathBuf, Option<SystemTime>)> = self.folders.levels.iter().map(|c| (c.dir.clone(), dir_time(&c.dir))).collect();
        let same_folders = now.len() == self.folders.stamps.len() && now.iter().zip(&self.folders.stamps).all(|(a, b)| a.0 == b.0);
        let changed = same_folders && now != self.folders.stamps;
        self.folders.stamps = now;
        if changed {
            self.reread_folders();
            self.folders.stamps = self.folders.levels.iter().map(|c| (c.dir.clone(), dir_time(&c.dir))).collect();
        }
    }

    pub(super) fn reread_folders(&mut self) {
        let show_hidden = self.settings.show_hidden;
        let mut renamed: Option<(PathBuf, PathBuf)> = None;
        for c in &mut self.folders.levels {
            if let Some((from, to)) = &renamed
                && let Ok(rest) = c.dir.strip_prefix(from)
            {
                c.dir = to.join(rest);
            }
            let fresh = fsx::list_in(&c.dir, show_hidden, &self.folders.order);
            renamed = None;
            if fresh.len() == c.entries.len() && fresh.iter().zip(&c.entries).all(|(a, b)| a.path == b.path && a.kind == b.kind) {
                continue;
            }
            let paths = |entries: &[Entry]| entries.iter().map(|e| e.path.clone()).collect::<HashSet<PathBuf>>();
            let (before, after) = (paths(&c.entries), paths(&fresh));
            let gone: Vec<&PathBuf> = before.difference(&after).collect();
            let added: Vec<&PathBuf> = after.difference(&before).collect();
            if let ([from], [to]) = (gone.as_slice(), added.as_slice()) {
                renamed = Some(((*from).clone(), (*to).clone()));
            }
            let follow = |p: &PathBuf| match &renamed {
                Some((from, to)) if p == from => to.clone(),
                _ => p.clone(),
            };
            let selected = c.selected.and_then(|i| c.entries.get(i)).map(|e| follow(&e.path));
            let ticked: HashSet<PathBuf> = c.marks.iter().filter_map(|&i| c.entries.get(i)).map(|e| follow(&e.path)).collect();
            let was = c.selected;
            c.entries = fresh;
            let last = c.entries.len().checked_sub(1);
            c.selected = selected.and_then(|p| c.entries.iter().position(|e| e.path == p)).or_else(|| was.zip(last).map(|(i, l)| i.min(l)));
            let mut marks = Marks::default();
            for (i, _) in c.entries.iter().enumerate().filter(|(_, e)| ticked.contains(&e.path)) {
                marks.set(i, true);
            }
            marks.anchor = None;
            c.marks = marks;
            c.offset = c.offset.min(last.unwrap_or(0));
        }
    }

    pub(super) fn refresh(&mut self) {
        let show_hidden = self.settings.show_hidden;
        for c in &mut self.folders.levels {
            let selected_path = c.selected.and_then(|i| c.entries.get(i)).map(|e| e.path.clone());
            c.entries = fsx::list_in(&c.dir, show_hidden, &self.folders.order);
            c.selected = selected_path.and_then(|p| c.entries.iter().position(|e| e.path == p));
        }
    }

    pub(super) fn play_entry(&mut self, e: &Entry, col: usize, shuffle: bool) {
        match e.kind {
            Kind::Folder => {
                let tracks = fsx::collect_tracks_in(&e.path, &self.folders.order);
                if tracks.is_empty() {
                    self.say(format!("no playable files in {}", e.name));
                    return;
                }
                let dir = e.path.clone();
                self.mix_if(shuffle, tracks, move |app, tracks| {
                    app.solo.after = Some(app.engine.play(tracks, 0));
                    app.settings.touch_recent(&dir);
                    app.settings.save();
                    app.follow = Some((dir, shuffle));
                });
            }
            Kind::Track => {
                let tracks: Vec<PathBuf> = self.folders.levels[col].entries.iter().filter(|x| x.kind == Kind::Track).map(|x| x.path.clone()).collect();
                let index = tracks.iter().position(|p| *p == e.path).unwrap_or(0);
                self.solo.after = Some(self.engine.play(tracks, index));
                self.follow = Some((self.folders.levels[col].dir.clone(), false));
            }
        }
    }

    pub(super) fn move_song(&mut self, delta: isize) {
        if self.in_view() {
            return;
        }
        let col = self.folders.focus;
        let ticked = self.folders.levels.get(col).map(|c| c.marks.sorted()).unwrap_or_default();
        if !ticked.is_empty() {
            self.move_ticked_songs(col, &ticked, delta);
            return;
        }
        let Some(from) = self.folders.levels.get(col).and_then(|c| c.selected) else { return };
        if let Ok(to) = usize::try_from(from as isize + delta) {
            self.move_song_to(col, from, to);
        }
    }

    pub(super) fn move_ticked_songs(&mut self, col: usize, ticked: &[usize], delta: isize) {
        let Some(c) = self.folders.levels.get_mut(col) else { return };
        let is_song = |i: usize| c.entries.get(i).is_some_and(|e| e.kind == Kind::Track);
        if !ticked.iter().all(|&i| is_song(i)) {
            self.say("only songs can be moved: untick the folders");
            return;
        }
        let moves = marks::block_moves(ticked, delta, c.entries.len(), is_song);
        for &(from, to) in &moves {
            c.entries.swap(from, to);
            c.marks.moved(from, to);
            if c.selected == Some(from) {
                c.selected = Some(to);
            } else if c.selected == Some(to) {
                c.selected = Some(from);
            }
        }
        if moves.is_empty() {
            return;
        }
        let names = c.entries.iter().filter(|e| e.kind == Kind::Track).map(|e| e.name.clone()).collect();
        let dir = c.dir.clone();
        self.folders.order.set(&dir, names);
        self.ensure_visible(col);
    }

    pub(super) fn move_song_to(&mut self, col: usize, from: usize, to: usize) -> bool {
        let Some(c) = self.folders.levels.get_mut(col) else { return false };
        let is_song = |i: usize| c.entries.get(i).is_some_and(|e| e.kind == Kind::Track);
        if from == to || !is_song(from) || !is_song(to) {
            return false;
        }
        let entry = c.entries.remove(from);
        c.entries.insert(to, entry);
        c.marks.moved(from, to);
        c.selected = Some(to);
        let names = c.entries.iter().filter(|e| e.kind == Kind::Track).map(|e| e.name.clone()).collect();
        let dir = c.dir.clone();
        self.folders.order.set(&dir, names);
        self.ensure_visible(col);
        true
    }

    pub(super) fn drag_song(&mut self, col: usize, from: usize, m: MouseEvent) {
        let rows: Vec<(usize, Rect)> = self
            .drawn
            .hits
            .iter()
            .filter_map(|h| match h.target {
                Target::Row { col: c, row } if c == col => Some((row, h.rect)),
                _ => None,
            })
            .collect();
        let (Some(top), Some(bottom)) = (rows.iter().min_by_key(|r| r.1.y), rows.iter().max_by_key(|r| r.1.y)) else { return };
        let to = if m.row < top.1.y {
            top.0.saturating_sub(1)
        } else if m.row > bottom.1.y {
            bottom.0 + 1
        } else if let Some(Target::Row { col: c, row }) = self.hit_test(m.column, m.row) {
            if c != col {
                return;
            }
            row
        } else {
            return;
        };
        if self.move_song_to(col, from, to) {
            self.pointer.drag = Some(Target::Row { col, row: to });
        }
    }

    pub(super) fn reset_order(&mut self) {
        let Some(dir) = self.folders.levels.get(self.folders.focus).map(|c| c.dir.clone()) else { return };
        if self.folders.order.reset(&dir) {
            self.refresh();
            self.say("songs back in name order");
        } else {
            self.say("this folder is already in name order");
        }
    }

    pub(super) fn toggle_pin_here(&mut self) {
        let dir = match self.selected_entry() {
            Some(e) if e.kind == Kind::Folder => e.path.clone(),
            _ => self.current_dir(),
        };
        self.toggle_pin(dir);
    }

    fn toggle_pin(&mut self, dir: PathBuf) {
        if let Some(i) = self.settings.pinned.iter().position(|p| *p == dir) {
            self.settings.pinned.remove(i);
            self.say("unpinned");
        } else {
            self.settings.pinned.push(dir);
            self.say("pinned to File menu and Open Folder");
        }
        self.settings.save();
    }
}
