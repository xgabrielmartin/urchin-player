use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{Action, App, MENUS, OpenButton, OpenMode, Overlay, Target, View, menu_title_x};
use crate::fsx::{self, Kind};
use crate::scopes;

impl App {
    pub(super) fn p_key(&mut self) {
        const DOUBLE_TAP: Duration = Duration::from_millis(400);
        let now = Instant::now();
        let double = matches!(self.last_p, Some(t) if now.duration_since(t) < DOUBLE_TAP);
        self.last_p = if double { None } else { Some(now) };
        if double {
            self.engine.restart();
        } else {
            self.run(Action::PlayPause);
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) {
        self.touch_resume_solo();
        self.bars.toolbar_woken = true;
        let k = arrows_for_emacs_keys(k);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);

        if ctrl && k.code == KeyCode::Char('q') {
            self.quit = true;
            return;
        }
        if self.menu.is_some() {
            return self.menu_key(k);
        }
        if self.overlay.is_some() {
            return self.overlay_key(k);
        }
        if self.viz.takes_keys && self.scope_key(k) {
            return;
        }
        if k.code == KeyCode::Char('q') && !ctrl && !alt {
            self.quit = true;
            return;
        }
        if self.opens_menu(k) || self.tick_key(k) || self.divider_key(k) {
            return;
        }
        self.solo_key(k);
        if !matches!(k.code, KeyCode::Tab | KeyCode::BackTab) {
            if k.code == KeyCode::Enter && self.key_focus.is_some() {
                return self.press_focused();
            }
            self.key_focus = None;
        }
        let handled = match self.view {
            View::Playlists(_) => self.playlists_key(k),
            View::Queue(_) => self.queue_key(k),
            View::Library(_) => self.library_key(k),
            View::Folders => false,
        };
        if !handled {
            self.browser_key(k);
        }
    }

    fn menu_key(&mut self, k: KeyEvent) {
        let title = self.menu.as_ref().and_then(|m| m.title_index);
        if let (KeyCode::Tab | KeyCode::BackTab, Some(title)) = (k.code, title) {
            self.menu = None;
            self.key_focus = Some(Target::Menu(title));
            return self.focus_step(if k.code == KeyCode::Tab { 1 } else { -1 });
        }
        if let Some(id) = self.hovered_my_preset() {
            match k.code {
                KeyCode::Delete => return self.delete_hovered_preset(id),
                KeyCode::F(2) => return self.eq_rename_preset(id),
                KeyCode::Char('m') | KeyCode::Menu => return self.run(Action::EqMyPresetMenu(id)),
                _ => {}
            }
        }
        let Some(m) = self.menu.as_mut() else { return };
        match k.code {
            KeyCode::Esc => self.put_away_menu_bar(),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => m.hover_next(1),
            KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => m.hover_next(-1),
            KeyCode::Left | KeyCode::Right => {
                if let Some(title) = title {
                    let n = MENUS.len();
                    let next = if k.code == KeyCode::Left { (title + n - 1) % n } else { (title + 1) % n };
                    self.open_menu(next, menu_title_x(next));
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                if let Some(action) = m.hover.and_then(|h| m.items[h].action.clone()) {
                    self.run(action);
                }
            }
            _ => {}
        }
    }

    fn delete_hovered_preset(&mut self, id: u8) {
        let at = self.menu.as_ref().and_then(|m| m.hover).unwrap_or(0);
        self.eq_delete_preset(id);
        self.eq_preset_menu();
        if let Some(m) = self.menu.as_mut() {
            m.hover = (at..m.items.len()).chain((0..at).rev()).find(|&i| m.items[i].action.is_some());
        }
    }

    fn scope_key(&mut self, k: KeyEvent) -> bool {
        let Some(mode) = self.scope_mode() else {
            self.viz.takes_keys = false;
            return false;
        };
        match self.viz.visuals.scopes().key(mode, k) {
            scopes::Key::Ignored => return false,
            scopes::Key::Handled => {}
            scopes::Key::Switched(next) => self.show_scope(next),
            scopes::Key::Quit => self.viz.takes_keys = false,
        }
        true
    }

    fn opens_menu(&mut self, k: KeyEvent) -> bool {
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let index = match k.code {
            KeyCode::Menu => None,
            KeyCode::F(10) if shift => None,
            KeyCode::F(10) => Some(0),
            KeyCode::Char(c) if k.modifiers.contains(KeyModifiers::ALT) => {
                let Some(i) = MENUS.iter().position(|m| m.to_lowercase().starts_with(c.to_ascii_lowercase())) else { return false };
                Some(i)
            }
            _ => return false,
        };
        match index {
            Some(i) => self.open_menu(i, menu_title_x(i)),
            None => self.open_context_menu_by_key(),
        }
        true
    }

    fn tick_key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Char('x') if !alt => {
                if let Some(row) = self.active_row() {
                    self.set_tick(row, None);
                    self.step_active();
                }
                true
            }
            KeyCode::Char('X') if !ctrl && !alt => {
                if let Some(row) = self.active_row() {
                    self.extend_ticks(row);
                }
                true
            }
            KeyCode::Esc => self.clear_ticks(),
            _ => false,
        }
    }

    fn divider_key(&mut self, k: KeyEvent) -> bool {
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            KeyCode::Left if shift && !alt => self.nudge_divider(-1),
            KeyCode::Right if shift && !alt => self.nudge_divider(1),
            KeyCode::Char('<') if !alt => self.nudge_divider(-1),
            KeyCode::Char('>') if !alt => self.nudge_divider(1),
            KeyCode::Up | KeyCode::Char('k' | 'K') if alt => self.nudge_visual(-1),
            KeyCode::Down | KeyCode::Char('j' | 'J') if alt => self.nudge_visual(1),
            _ => return false,
        }
        true
    }

    fn solo_key(&mut self, k: KeyEvent) {
        if self.in_view() {
            return;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.solo.on {
            let sideways = matches!(k.code, KeyCode::Left | KeyCode::Right | KeyCode::Backspace | KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('h' | 'l'));
            let on_a_song = self.selected_entry().is_some_and(|e| e.kind == Kind::Track);
            if (sideways && !ctrl) || (k.code == KeyCode::Enter && !on_a_song) {
                self.solo.on = false;
            }
            return;
        }
        let vertical =
            matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End | KeyCode::Char('j' | 'k'));
        if vertical && !ctrl && self.listening_in_this_folder() {
            self.solo.on = true;
        }
    }

    fn browser_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let page = self.drawn.column_height as isize;
        match k.code {
            KeyCode::Tab => self.focus_step(1),
            KeyCode::BackTab => self.focus_step(-1),
            KeyCode::Char('o') if ctrl => self.run(Action::OpenFolder),
            KeyCode::Char('t') if ctrl => self.run(Action::Theme),
            KeyCode::Char('e') if ctrl => self.run(Action::Equalizer),
            KeyCode::F(1) => self.run(Action::Help),
            KeyCode::Up if shift => self.move_song(-1),
            KeyCode::Down if shift => self.move_song(1),
            KeyCode::Char('K') if !ctrl => self.move_song(-1),
            KeyCode::Char('J') if !ctrl => self.move_song(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-page),
            KeyCode::PageDown => self.move_selection(page),
            KeyCode::Home => self.select(self.folders.focus, 0),
            KeyCode::End => self.select(self.folders.focus, usize::MAX),
            KeyCode::Right | KeyCode::Char('l') => self.enter_selected(),
            KeyCode::Left | KeyCode::Char('h') => self.go_up(),
            KeyCode::Backspace => self.history_go(true),
            KeyCode::Enter => self.run(Action::PlaySelection),
            KeyCode::Char(' ') => self.run(Action::PlayPause),
            KeyCode::Char('n') => self.run(Action::Next),
            KeyCode::Char('A') if !ctrl => self.run(Action::NextAlbum),
            KeyCode::Char('p') => self.p_key(),
            KeyCode::Char('b') => self.run(Action::Previous),
            KeyCode::Char('s') => self.run(Action::Stop),
            KeyCode::Char('.') => self.run(Action::SeekBy(10.0)),
            KeyCode::Char(',') => self.run(Action::SeekBy(-10.0)),
            KeyCode::Char('+' | '=') => self.run(Action::VolumeBy(0.01)),
            KeyCode::Char('-') => self.run(Action::VolumeBy(-0.01)),
            KeyCode::Char('a') if !ctrl => self.add_selection_to_playlist(),
            KeyCode::Char('Q') if !ctrl => self.enqueue_selection(false),
            KeyCode::Char('N') if !ctrl => self.enqueue_selection(true),
            KeyCode::Char('W') if !ctrl => self.run(Action::Queue),
            KeyCode::Char('i') if !ctrl => self.run(Action::Library),
            KeyCode::Char('/') if !ctrl => self.run(Action::Search),
            KeyCode::Char('m') if !ctrl => self.open_context_menu_by_key(),
            _ => {}
        }
    }

    fn overlay_key(&mut self, k: KeyEvent) {
        match self.overlay {
            Some(Overlay::About) if k.code == KeyCode::Enter => self.open_about_link(),
            Some(Overlay::Help | Overlay::About) => self.overlay = None,
            Some(Overlay::Equalizer) => self.eq_key(k),
            Some(Overlay::Theme(_)) => self.theme_key(k),
            Some(Overlay::Search(_)) => self.search_key(k),
            Some(Overlay::PlaylistName(..)) => self.name_key(k),
            Some(Overlay::Open(_)) => self.open_dialog_key(k),
            None => {}
        }
    }

    fn eq_key(&mut self, k: KeyEvent) {
        let on_button = self.key_focus.is_some();
        match k.code {
            KeyCode::Tab => self.eq_focus_step(1),
            KeyCode::BackTab => self.eq_focus_step(-1),
            KeyCode::Char(']') => self.eq_cycle_preset(1),
            KeyCode::Char('[') => self.eq_cycle_preset(-1),
            KeyCode::Char('s' | 'S') => self.eq_save_preset(),
            KeyCode::Char(' ') => self.run(Action::PlayPause),
            KeyCode::Char('n') => self.engine.next(),
            KeyCode::Char('A') => self.run(Action::NextAlbum),
            KeyCode::Char('p') => self.p_key(),
            KeyCode::Char('b') => self.engine.previous(),
            KeyCode::Esc | KeyCode::Char('q') => self.close_eq(),
            KeyCode::Enter if on_button => self.eq_press_focused(),
            KeyCode::Enter => self.close_eq(),
            KeyCode::Left | KeyCode::Char('h') if on_button => self.eq_button_step(-1),
            KeyCode::Right | KeyCode::Char('l') if on_button => self.eq_button_step(1),
            KeyCode::Up | KeyCode::Char('k') if on_button => self.key_focus = None,
            _ if on_button => {}
            KeyCode::Left | KeyCode::Char('h') => self.eq_band = self.eq_band.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => self.eq_band = (self.eq_band + 1).min(10),
            KeyCode::Up | KeyCode::Char('k') => self.eq_nudge(self.eq_band, 0.5),
            KeyCode::Down | KeyCode::Char('j') => self.eq_nudge(self.eq_band, -0.5),
            KeyCode::PageUp => self.eq_nudge(self.eq_band, 3.0),
            KeyCode::PageDown => self.eq_nudge(self.eq_band, -3.0),
            KeyCode::Char('0') => self.eq_set(self.eq_band, 0.0),
            KeyCode::Char('r') => self.eq_reset_song(),
            KeyCode::Char('e') => self.eq_toggle(),
            _ => {}
        }
    }

    fn theme_key(&mut self, k: KeyEvent) {
        let Some(Overlay::Theme(p)) = self.overlay.as_mut() else { return };
        let (row, page) = (p.selected, self.drawn.list_height);
        match k.code {
            KeyCode::Esc => self.theme_finish(false),
            KeyCode::Enter => self.theme_finish(true),
            KeyCode::Up => self.theme_select(row.saturating_sub(1)),
            KeyCode::Down => self.theme_select(row + 1),
            KeyCode::PageUp => self.theme_select(row.saturating_sub(page)),
            KeyCode::PageDown => self.theme_select(row + page),
            KeyCode::Backspace => {
                p.filter.pop();
                self.theme_filter();
            }
            KeyCode::Char(c) => {
                p.filter.push(c);
                self.theme_filter();
            }
            _ => {}
        }
    }

    fn name_key(&mut self, k: KeyEvent) {
        let Some(Overlay::PlaylistName(name, what)) = self.overlay.as_mut() else { return };
        match k.code {
            KeyCode::Esc if what.is_eq() => self.overlay = Some(Overlay::Equalizer),
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => self.submit_playlist_name(),
            KeyCode::Backspace => {
                name.pop();
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) && !c.is_control() => name.push(c),
            _ => {}
        }
    }

    fn open_dialog_key(&mut self, k: KeyEvent) {
        let Some(Overlay::Open(d)) = self.overlay.as_mut() else { return };
        if d.editing_path {
            return self.path_key(k);
        }
        let (row, importing) = (d.selected, d.mode == OpenMode::ImportPlaylists);
        match k.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => self.open_dialog_select(row.saturating_sub(1)),
            KeyCode::Down => self.open_dialog_select(row + 1),
            KeyCode::Right => self.open_dialog_enter(),
            KeyCode::Left | KeyCode::Backspace => {
                if let Some(parent) = d.dir.parent().map(Path::to_path_buf) {
                    self.open_dialog_go(&parent);
                }
            }
            KeyCode::Enter if importing => self.import_dialog_enter(),
            KeyCode::Char(' ') if importing => self.import_toggle(None),
            KeyCode::Enter => self.open_dialog_button(OpenButton::Open),
            KeyCode::Tab | KeyCode::Char('/' | '~') => {
                d.editing_path = true;
                if let KeyCode::Char(c) = k.code {
                    d.path = c.to_string();
                }
            }
            _ => {}
        }
    }

    fn path_key(&mut self, k: KeyEvent) {
        let Some(Overlay::Open(d)) = self.overlay.as_mut() else { return };
        match k.code {
            KeyCode::Esc => d.editing_path = false,
            KeyCode::Tab => {
                if let Some(path) = fsx::complete_path(&d.path) {
                    d.path = path;
                }
            }
            KeyCode::Backspace => {
                d.path.pop();
            }
            KeyCode::Enter => {
                let dir = PathBuf::from(fsx::expand_tilde(d.path.trim()));
                d.editing_path = false;
                if dir.is_dir() {
                    self.open_dialog_go(&dir);
                } else {
                    self.say("no such folder");
                }
            }
            KeyCode::Char(c) => d.path.push(c),
            _ => {}
        }
    }
}

fn arrows_for_emacs_keys(k: KeyEvent) -> KeyEvent {
    if !k.modifiers.contains(KeyModifiers::CONTROL) {
        return k;
    }
    let arrow = match k.code {
        KeyCode::Char('p') => KeyCode::Up,
        KeyCode::Char('n') => KeyCode::Down,
        KeyCode::Char('b') => KeyCode::Left,
        KeyCode::Char('f') => KeyCode::Right,
        _ => return k,
    };
    KeyEvent::new(arrow, KeyModifiers::NONE)
}
