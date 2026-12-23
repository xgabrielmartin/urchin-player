use std::time::{Duration, Instant};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::{Action, Anchor, App, Divider, OpenMenu, OpenMode, Overlay, Target, TickRow, View, menu_title_at, menu_title_x};
use crate::audio::State;
use crate::fsx::Kind;
use crate::library;
use crate::lock::Lock;
use crate::scroll;
use crate::slider;

const DOUBLE_CLICK: Duration = Duration::from_millis(400);

const WHEEL_LINES: usize = 3;

#[derive(Default)]
pub struct Pointer {
    pub hover: Option<Target>,
    pub drag: Option<Target>,
    pub drag_seek: Option<f64>,
    grab: i32,
    pub(super) tick_drag: Option<(TickRow, bool)>,
    pub(super) row: Option<u16>,
    last_click: Option<(Instant, Target)>,
}

impl App {
    pub fn hit_test(&self, x: u16, y: u16) -> Option<Target> {
        self.drawn
            .hits
            .iter()
            .rev()
            .find(|h| x >= h.rect.x && x < h.rect.x + h.rect.width && y >= h.rect.y && y < h.rect.y + h.rect.height)
            .map(|h| h.target.clone())
    }

    fn is_double(&mut self, t: &Target) -> bool {
        let now = Instant::now();
        let double = matches!(&self.pointer.last_click, Some((when, last)) if last == t && now.duration_since(*when) < DOUBLE_CLICK);
        self.pointer.last_click = if double { None } else { Some((now, t.clone())) };
        double
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        let target = self.hit_test(m.column, m.row);
        let reveals_toolbar = self.toolbar_hidden() && m.row == self.drawn.toolbar_row;
        self.pointer.row = Some(m.row);
        if !matches!(m.kind, MouseEventKind::Moved) {
            self.touch_resume_solo();
        }
        if matches!(m.kind, MouseEventKind::Down(_)) && m.row == self.drawn.toolbar_row && !self.toolbar_hidden() {
            self.bars.toolbar_woken = true;
        }
        match m.kind {
            MouseEventKind::Moved => {
                self.pointer.hover = target.clone();
                if m.row != 0 {
                    self.bars.menu_held = false;
                }
                self.bars.menu_peek =
                    self.settings.compact && m.row == 0 && !self.bars.menu_held && (self.bars.menu_peek || (target.is_none() && !reveals_toolbar));
                if let (Some(menu), Some(Target::MenuItem(i))) = (self.menu.as_mut(), &target) {
                    menu.hover = Some(*i);
                }
                if let (Some(menu), Some(Target::Menu(i))) = (&self.menu, &target)
                    && menu.title_index.is_some()
                    && menu.title_index != Some(*i)
                {
                    self.open_menu(*i, menu_title_x(*i));
                }
            }
            MouseEventKind::Down(button) => self.mouse_down(button, target, m),
            MouseEventKind::Drag(MouseButton::Left) => self.mouse_drag(m),
            MouseEventKind::Up(MouseButton::Left) => {
                if let (Some(Target::Seek), Some(pos)) = (&self.pointer.drag, self.pointer.drag_seek) {
                    self.engine.seek(pos);
                }
                if matches!(self.pointer.drag, Some(Target::Divider(_))) {
                    self.settings.save();
                    self.pointer.hover = target;
                }
                self.pointer.drag = None;
                self.pointer.drag_seek = None;
                self.pointer.tick_drag = None;
            }
            MouseEventKind::ScrollUp => self.wheel(target, -1),
            MouseEventKind::ScrollDown => self.wheel(target, 1),
            _ => {}
        }
    }

    fn mouse_down(&mut self, button: MouseButton, target: Option<Target>, m: MouseEvent) {
        self.viz.takes_keys = self.menu.is_none() && self.overlay.is_none() && target == Some(Target::Scope) && self.scope_mode().is_some();
        let target = target.map(|t| match t {
            Target::Tick(r) if button != MouseButton::Left => r.row_target(),
            t => t,
        });
        if self.menu.is_some() {
            return self.menu_mouse_down(button, target.as_ref(), m);
        }
        if self.settings.compact && self.bars.menu_held && m.row == 0 && button == MouseButton::Left && target.is_none() {
            self.bars.menu_held = false;
            self.bars.menu_peek = true;
            if let Some(i) = menu_title_at(m.column) {
                self.click_menu(i);
            }
            return;
        }
        if target == Some(Target::MenuBar) {
            return self.put_away_menu_bar();
        }
        if button == MouseButton::Left && self.tick_mouse(target.as_ref(), m) {
            return;
        }
        if self.overlay.is_some() {
            return self.overlay_mouse(button, target, m);
        }
        let Some(target) = target else { return };
        match button {
            MouseButton::Left => self.left_click(target, m),
            MouseButton::Right => self.right_click(&target, m),
            MouseButton::Middle => {
                if let Target::Row { col, row } = target {
                    self.select(col, row);
                    self.run(Action::PlaySelection);
                }
            }
        }
    }

    fn menu_mouse_down(&mut self, button: MouseButton, target: Option<&Target>, m: MouseEvent) {
        let Some(menu) = self.menu.as_mut() else { return };
        match target {
            Some(&Target::MenuItem(i)) => {
                let action = menu.items.get(i).and_then(|item| item.action.clone());
                match (button, action) {
                    (MouseButton::Left, Some(action)) => self.run(action),
                    (MouseButton::Right, Some(Action::EqPreset(id))) if self.eq_store.locked().is_mine(id) => {
                        self.my_preset_menu(id, Anchor::Click { col: m.column, row: m.row });
                    }
                    _ => {}
                }
            }
            Some(Target::MenuBar) => self.put_away_menu_bar(),
            Some(&Target::Menu(i)) if button == MouseButton::Left => {
                if menu.title_index != Some(i) {
                    self.click_menu(i);
                } else if menu.clicked {
                    self.put_away_menu_bar();
                } else {
                    menu.clicked = true;
                }
            }
            _ => self.menu = None,
        }
    }

    fn right_click(&mut self, target: &Target, m: MouseEvent) {
        let h = self.drawn.column_height;
        let items = match (target, &mut self.view) {
            (&Target::Row { col, row }, _) => {
                self.select(col, row);
                let Some(e) = self.selected_entry() else { return };
                self.context_items(e)
            }
            (&Target::PlaylistRow(i), View::Playlists(v)) => {
                v.on_songs = false;
                v.select_list(i, h);
                self.playlist_menu_items(false)
            }
            (&Target::PlaylistSong(i), View::Playlists(v)) => {
                v.on_songs = true;
                v.select_song(i, h);
                self.playlist_menu_items(true)
            }
            (&Target::QueueRow(i), View::Queue(v)) => {
                v.select(i, self.status.queue.len(), h);
                self.queue_menu_items()
            }
            (&Target::LibraryRow { col, row }, View::Library(v)) => {
                v.select(col, row, h);
                self.library_menu_items()
            }
            (Target::Volume, _) => return self.set_volume(if self.engine.volume() > 0.0 { 0.0 } else { self.settings.volume }),
            _ => return,
        };
        let items = self.ticked_menu().unwrap_or(items);
        if !items.is_empty() {
            self.menu = Some(OpenMenu::new(items, Anchor::Click { col: m.column, row: m.row }));
        }
    }

    fn left_click(&mut self, target: Target, m: MouseEvent) {
        let double = self.is_double(&target);
        if self.press_button(&target) {
            return;
        }
        match target {
            Target::Menu(i) => self.click_menu(i),
            Target::Crumb(dir) => {
                self.solo.on = false;
                self.folders.back.push(self.current_dir());
                self.folders.forward.clear();
                self.navigate_to(&dir);
            }
            Target::Column(col) => {
                if col < self.folders.levels.len() {
                    self.folders.focus = col;
                }
            }
            Target::Row { col, row } => self.click_entry(col, row, double),
            Target::PlaylistPane(_) | Target::PlaylistRow(_) | Target::PlaylistSong(_) => self.click_playlists(&target, double),
            Target::LibraryPane(_) | Target::LibraryRow { .. } | Target::LibraryOpen(_) => self.click_library(&target, double),
            Target::QueueRow(i) => {
                if let View::Queue(v) = &mut self.view {
                    v.select(i, self.status.queue.len(), self.drawn.column_height);
                }
                self.pointer.drag = (!double).then_some(Target::QueueRow(i));
                if double {
                    self.queue_play();
                }
            }
            Target::Seek | Target::Volume => {
                self.pointer.drag = Some(target);
                self.mouse_drag(m);
            }
            Target::Divider(d) if double => self.reset_divider(d),
            Target::Divider(d) => {
                let edge = self.divider_edge(d).unwrap_or(0) as i32;
                let at = if d == Divider::Visual { m.row } else { m.column } as i32;
                self.pointer.grab = at - edge;
                self.pointer.drag = Some(Target::Divider(d));
            }
            _ => {}
        }
    }

    fn click_entry(&mut self, col: usize, row: usize, double: bool) {
        self.select(col, row);
        if double {
            if let Some(e) = self.selected_entry().cloned() {
                self.play_entry(&e, col, false);
            }
            return;
        }
        let c = &self.folders.levels[col];
        if c.selected.and_then(|i| c.entries.get(i)).is_some_and(|e| e.kind == Kind::Track) {
            self.pointer.drag = Some(Target::Row { col, row: c.selected.unwrap_or(row) });
        }
    }

    fn click_playlists(&mut self, target: &Target, double: bool) {
        let h = self.drawn.column_height;
        let View::Playlists(v) = &mut self.view else { return };
        match *target {
            Target::PlaylistPane(pane) => {
                v.on_songs = pane == 1 && !v.songs.is_empty();
                return;
            }
            Target::PlaylistRow(i) => {
                v.on_songs = false;
                v.select_list(i, h);
            }
            Target::PlaylistSong(i) => {
                v.on_songs = true;
                v.select_song(i, h);
            }
            _ => return,
        }
        if double {
            self.play_playlist(false);
        }
    }

    fn click_library(&mut self, target: &Target, double: bool) {
        let h = self.drawn.column_height;
        let View::Library(v) = &mut self.view else { return };
        match *target {
            Target::LibraryPane(col) => v.focus = col.min(library::SONGS),
            Target::LibraryRow { col, row } => {
                v.select(col, row, h);
                if double {
                    self.play_library(false);
                }
            }
            Target::LibraryOpen(row) => {
                v.select(2, row, h);
                v.show_songs(h);
            }
            _ => {}
        }
    }

    fn mouse_drag(&mut self, m: MouseEvent) {
        let frac = |r: Rect| -> f64 {
            if r.width <= 1 {
                return 0.0;
            }
            ((m.column.saturating_sub(r.x)) as f64 / (r.width - 1) as f64).clamp(0.0, 1.0)
        };
        match self.pointer.drag {
            Some(Target::Seek) => {
                if self.status.state != State::Stopped && self.status.duration > 0.0 {
                    self.pointer.drag_seek = Some(frac(self.drawn.seek) * self.status.duration);
                }
            }
            Some(Target::Volume) => {
                let bar = self.drawn.volume;
                self.set_volume(slider::volume_at(bar.x, bar.width, m.column));
            }
            Some(Target::Row { col, row: from }) => self.drag_song(col, from, m),
            Some(Target::Tick(start)) => {
                let (Some((_, on)), Some(row)) = (self.pointer.tick_drag, self.hit_test(m.column, m.row).as_ref().and_then(TickRow::of)) else { return };
                if std::mem::discriminant(&row) == std::mem::discriminant(&start) && row == start.at(row.row()) {
                    self.tick_range(start, row, on);
                }
            }
            Some(Target::Divider(d)) => {
                self.pointer.last_click = None;
                if d == Divider::Visual {
                    self.set_visual_edge(m.row as i32 - self.pointer.grab);
                } else {
                    self.set_divider_edge(d, m.column as i32 - self.pointer.grab);
                }
            }
            Some(Target::QueueRow(from)) => {
                if let (Some(Target::QueueRow(to)), Some(song)) = (self.hit_test(m.column, m.row), self.status.queue.get(from).cloned())
                    && to != from
                {
                    self.engine.move_in_queue(from, to, song);
                    self.settle_engine();
                    self.pointer.drag = Some(Target::QueueRow(to));
                    if let View::Queue(v) = &mut self.view {
                        v.select(to, self.status.queue.len(), self.drawn.column_height);
                    }
                }
            }
            Some(Target::EqBand(_)) => {
                let band = match self.hit_test(m.column, self.drawn.eq.y) {
                    Some(Target::EqBand(b)) => b,
                    _ => self.eq_band,
                };
                self.eq_band = band;
                let db = self.eq_db_at(m.row);
                self.eq_set(band, db);
            }
            _ => {}
        }
    }

    fn wheel(&mut self, target: Option<Target>, dir: isize) {
        let Some(target) = target.map(|t| if let Target::Tick(r) = t { r.row_target() } else { t }) else { return };
        let lines = WHEEL_LINES as isize * dir;
        if let (Some(m), Target::MenuItem(_) | Target::Overlay) = (self.menu.as_mut(), &target) {
            m.offset = scroll::by(lines, m.offset, m.items.len(), 1);
            m.hover = None;
            return;
        }
        if self.overlay.is_none() && self.menu.is_none() && self.wheel_in_panes(&target, lines) {
            return;
        }
        let h = self.drawn.list_height;
        match target {
            Target::PlaylistRow(_) | Target::PlaylistSong(_) | Target::PlaylistPane(_) if self.overlay.is_none() => {
                if let Some(v) = self.view.playlists_mut() {
                    v.scroll(matches!(target, Target::PlaylistSong(_) | Target::PlaylistPane(1)), lines, self.drawn.column_height);
                }
            }
            Target::Volume => self.set_volume(self.engine.volume() - dir as f32 * 0.01),
            Target::EqBand(b) => {
                self.eq_band = b;
                self.eq_nudge(b, -dir as f32 * 0.5);
            }
            Target::Seek => self.run(Action::SeekBy(-dir as f64 * 5.0)),
            Target::SearchRow(_) | Target::SearchList => {
                if let Some(s) = self.search_mut() {
                    s.scroll(lines, h);
                }
            }
            Target::ThemeRow(_) | Target::ThemeList => {
                if let Some(Overlay::Theme(p)) = self.overlay.as_mut() {
                    p.offset = scroll::by(lines, p.offset, p.list.len(), h);
                }
            }
            Target::OpenRow(_) | Target::OpenList => {
                if let Some(Overlay::Open(d)) = self.overlay.as_mut() {
                    d.offset = scroll::by(lines, d.offset, d.entries.len() + 1, h);
                }
            }
            _ => {}
        }
    }

    fn wheel_in_panes(&mut self, target: &Target, lines: isize) -> bool {
        let h = self.drawn.column_height;
        match *target {
            Target::Scope => {
                if let Some(s) = self.viz.visuals.scopes_if_shown() {
                    s.wheel(lines < 0);
                }
            }
            Target::Row { col, .. } | Target::Column(col) => {
                if let Some(c) = self.folders.levels.get_mut(col) {
                    c.offset = scroll::by(lines, c.offset, c.entries.len(), h);
                }
            }
            Target::QueueRow(_) | Target::QueuePane => {
                if let Some(v) = self.view.queue_mut() {
                    v.offset = scroll::by(lines, v.offset, self.status.queue.len(), h);
                }
            }
            Target::LibraryRow { col, .. } | Target::LibraryPane(col) => {
                if let Some(v) = self.view.library_mut() {
                    v.scroll(col, lines, h);
                }
            }
            Target::LibraryOpen(_) => {
                if let Some(v) = self.view.library_mut() {
                    v.scroll(2, lines, h);
                }
            }
            _ => return false,
        }
        true
    }

    fn overlay_mouse(&mut self, button: MouseButton, target: Option<Target>, m: MouseEvent) {
        if button == MouseButton::Right {
            match (&self.overlay, target) {
                (Some(Overlay::Equalizer), Some(Target::EqBand(b))) => self.eq_set(b, 0.0),
                (Some(Overlay::Search(_)), Some(Target::SearchRow(i))) => {
                    self.search_select(i);
                    self.search_menu(Some(Anchor::Click { col: m.column, row: m.row }));
                }
                _ => {}
            }
            return;
        }
        if button != MouseButton::Left {
            return;
        }
        let double = target.as_ref().is_some_and(|t| self.is_double(t));
        match self.overlay {
            Some(Overlay::About) if target == Some(Target::AboutLink) => return self.open_about_link(),
            Some(Overlay::Help | Overlay::About) => return self.overlay = None,
            _ => {}
        }
        let Some(target) = target else { return };
        match &self.overlay {
            Some(Overlay::Equalizer) => self.click_eq(target, double, m),
            Some(Overlay::Search(_)) => self.click_search(&target, double),
            Some(Overlay::Theme(_)) => self.click_theme(&target, double),
            Some(Overlay::Open(_)) => self.click_open_dialog(&target, double),
            Some(Overlay::PlaylistName(_, what)) => match target {
                Target::PlaylistNameOk => self.submit_playlist_name(),
                Target::PlaylistNameCancel | Target::Backdrop => self.overlay = what.is_eq().then_some(Overlay::Equalizer),
                _ => {}
            },
            Some(Overlay::Help | Overlay::About) | None => {}
        }
    }

    fn click_eq(&mut self, target: Target, double: bool, m: MouseEvent) {
        match target {
            Target::EqBand(b) => {
                self.key_focus = None;
                self.eq_band = b;
                if double {
                    self.eq_set(b, 0.0);
                } else {
                    self.eq_set(b, self.eq_db_at(m.row));
                    self.pointer.drag = Some(Target::EqBand(b));
                }
            }
            Target::EqReset => self.eq_reset_song(),
            Target::EqPreset => self.eq_preset_menu(),
            Target::EqToggle => self.eq_toggle(),
            Target::EqClose | Target::Backdrop => self.close_eq(),
            Target::Prev => self.engine.previous(),
            Target::Toggle => self.run(Action::PlayPause),
            Target::Next => self.engine.next(),
            Target::Seek | Target::Volume => {
                self.pointer.drag = Some(target);
                self.mouse_drag(m);
            }
            _ => {}
        }
    }

    fn click_search(&mut self, target: &Target, double: bool) {
        match *target {
            Target::SearchRow(i) => {
                self.search_select(i);
                if double {
                    self.run(Action::SearchPlay);
                }
            }
            Target::SearchPlay => self.run(Action::SearchPlay),
            Target::SearchClose | Target::Backdrop => self.overlay = None,
            _ => {}
        }
    }

    fn click_theme(&mut self, target: &Target, double: bool) {
        match *target {
            Target::ThemeRow(i) => {
                self.theme_select(i);
                if double {
                    self.theme_finish(true);
                }
            }
            Target::ThemeKeep => self.theme_finish(true),
            Target::ThemeCancel | Target::Backdrop => self.theme_finish(false),
            _ => {}
        }
    }

    fn click_open_dialog(&mut self, target: &Target, double: bool) {
        let Some(Overlay::Open(d)) = self.overlay.as_mut() else { return };
        match *target {
            Target::OpenRow(i) => {
                let playlist = i.checked_sub(1).and_then(|k| d.entries.get(k)).filter(|e| e.kind == Kind::Track).map(|e| e.path.clone());
                let importing = d.mode == OpenMode::ImportPlaylists;
                self.open_dialog_select(i);
                match playlist.filter(|_| importing) {
                    Some(path) if double => self.import_playlists(&[path]),
                    Some(_) => self.import_toggle(Some(i)),
                    None if double => self.open_dialog_enter(),
                    None => {}
                }
            }
            Target::OpenPlace(i) => {
                let Some(dir) = d.places.get(i).map(|place| place.path.clone()) else { return };
                if dir.is_dir() {
                    self.open_dialog_go(&dir);
                } else {
                    self.say("that folder isn't available right now");
                }
            }
            Target::OpenPath => d.editing_path = true,
            Target::OpenButton(b) => self.open_dialog_button(b),
            Target::Backdrop => self.overlay = None,
            _ => {}
        }
    }
}
