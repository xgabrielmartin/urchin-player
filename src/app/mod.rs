mod browser;
mod dialogs;
mod dividers;
mod equalizer;
mod focus;
mod keys;
mod menus;
mod mouse;
mod moves;
mod options;
mod session;
mod solo;
mod target;
mod ticks;
mod views;
mod visualizer;

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use crate::audio::{Engine, Repeat, State, Status};
use crate::eq::Store;
use crate::fsx;
use crate::library;
use crate::lock::Lock;
use crate::reveal;
use crate::settings::Settings;
use crate::theme::{self, Palette, THEMES};
use crate::ui;

pub use browser::Folders;
pub use dialogs::{NameFor, OpenDialog, OpenMode, Overlay};
pub use menus::{Action, Anchor, MENUS, MenuItem, OpenMenu, menu_title_x};
pub use mouse::Pointer;
#[cfg(test)]
pub use moves::refresh_stale_prints;
pub use solo::Solo;
pub use target::{Divider, Hit, OpenButton, Target, TickRow};
pub use views::View;
pub use visualizer::Visualizer;

use menus::{file_items, menu_title_at};
use moves::{Moves, folder_print_songs};
use session::{ReadingAlbums, Session};
use target::EQ_BUTTONS;

type Revealed = (PathBuf, reveal::Shown);

pub struct Drawn {
    pub hits: Vec<Hit>,
    pub dividers: ui::Dividers,
    pub content: Rect,
    pub free: Rect,
    pub panes: Rect,
    pub analyzer: Rect,
    pub seek: Rect,
    pub volume: Rect,
    pub eq: Rect,
    pub eq_preset_x: u16,
    pub toolbar_row: u16,
    pub screen_rows: u16,
    pub column_height: usize,
    pub list_height: usize,
}

impl Default for Drawn {
    fn default() -> Self {
        Drawn {
            hits: Vec::new(),
            dividers: Vec::new(),
            content: Rect::default(),
            free: Rect::default(),
            panes: Rect::default(),
            analyzer: Rect::default(),
            seek: Rect::default(),
            volume: Rect::default(),
            eq: Rect::default(),
            eq_preset_x: 0,
            toolbar_row: 0,
            screen_rows: 0,
            column_height: 10,
            list_height: 10,
        }
    }
}

#[derive(Default)]
pub struct Bars {
    pub menu_peek: bool,
    menu_held: bool,
    toolbar_woken: bool,
}

pub struct App {
    pub settings: Settings,
    pub engine: Engine,
    pub status: Status,
    pub eq_store: Arc<Mutex<Store>>,
    pub eq_band: usize,
    pub theme: usize,
    pub folders: Folders,
    pub view: View,
    pub menu: Option<OpenMenu>,
    pub overlay: Option<Overlay>,
    pub key_focus: Option<Target>,
    pub viz: Visualizer,
    pub solo: Solo,
    pub drawn: Drawn,
    pub pointer: Pointer,
    pub bars: Bars,
    pub osc_out: Vec<String>,
    pub toast: Option<(String, Instant)>,
    pub quit: bool,
    session: Session,
    follow: Option<(PathBuf, bool)>,
    moves: Option<Moves>,
    reveals: (Sender<Revealed>, Receiver<Revealed>),
    tag_cache: Option<PathBuf>,
    library_scan: Option<Arc<library::Scan>>,
    reading_albums: Option<ReadingAlbums>,
    last_p: Option<Instant>,
}

impl App {
    pub fn new(start: Option<PathBuf>) -> App {
        let settings = Settings::load();
        let theme = theme::index_of(&settings.theme).unwrap_or_else(theme::default_index);
        let eq_store = Arc::new(Mutex::new(Store::load()));
        let engine = Engine::start(settings.volume, eq_store.clone(), settings.eq_enabled);
        engine.set_repeat(settings.repeat);
        engine.set_crossfade(settings.crossfade);
        engine.set_replaygain(settings.replaygain);
        let root = settings.music_root.clone().filter(|p| p.is_dir()).unwrap_or_else(fsx::default_music_dir);
        let mut app = App {
            folders: Folders::new(root, settings.show_hidden),
            viz: Visualizer::new(engine.tap()),
            settings,
            engine,
            status: Status::default(),
            eq_store,
            eq_band: 1,
            theme,
            view: View::default(),
            menu: None,
            overlay: None,
            key_focus: None,
            solo: Solo::default(),
            drawn: Drawn::default(),
            pointer: Pointer::default(),
            bars: Bars::default(),
            osc_out: Vec::new(),
            toast: None,
            quit: false,
            session: Session::default(),
            follow: None,
            moves: None,
            reveals: mpsc::channel(),
            tag_cache: None,
            library_scan: None,
            reading_albums: None,
            last_p: None,
        };
        if !app.folders.levels[0].entries.is_empty() {
            app.folders.levels[0].selected = Some(0);
            app.sync_preview();
        }
        if let Some(dir) = start.filter(|p| p.is_dir()) {
            app.open_folder(&dir);
        }
        app
    }

    pub fn palette(&self) -> Palette {
        THEMES[self.theme].palette()
    }

    pub fn frame_interval(&self) -> Duration {
        let moving = self.viz.visuals.is_active(self.settings.visual, &self.viz.tap);
        let animating = self.settings.analyzer && !self.viz.frozen && (self.status.state == State::Playing || moving);
        let ms = if animating {
            33
        } else if !self.engine.caught_up(&self.status)
            || matches!(&self.overlay, Some(Overlay::Search(s)) if s.indexing())
            || self.view.library().is_some_and(library::View::reading)
        {
            20
        } else if self.status.state == State::Playing {
            250
        } else {
            500
        };
        Duration::from_millis(ms)
    }

    pub fn tick(&mut self) {
        self.status = self.engine.status();
        self.follow_pause();
        let (len, h) = (self.status.queue.len(), self.drawn.column_height);
        if let Some(v) = self.view.queue_mut() {
            v.clamp(len, h);
        }
        let h = self.drawn.column_height;
        if let Some(v) = self.view.library_mut() {
            v.poll();
            v.fit(h);
        }
        self.library_scan.take_if(|s| !s.is_reading());
        self.finish_reading_albums();
        self.poll_media();
        self.save_settled();
        self.track_left_off();
        self.continue_into_next_folder();
        self.reveal_results();
        self.follow_moves();
        self.watch_folders();
        self.check_solo();
        if let Some(s) = self.search_mut() {
            s.poll();
        }
        if let Some((_, t)) = &self.toast
            && t.elapsed() > Duration::from_secs(4)
        {
            self.toast = None;
        }
    }

    fn say(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn set_repeat(&mut self, repeat: Repeat) {
        self.settings.repeat = repeat;
        self.engine.set_repeat(repeat);
        self.settings.save();
    }

    fn set_volume(&mut self, v: f32) {
        let v = (v * 100.0).round() / 100.0;
        self.engine.set_volume(v);
        if v > 0.0 {
            self.settings.volume = v.clamp(0.0, 1.0);
        }
    }

    pub fn save_on_exit(&mut self) {
        self.status = self.engine.status();
        self.save_waiting();
        if self.session.kept.is_some() {
            self.save_left_off();
        }
        self.eq_store.locked().save_if_changed();
        let v = self.engine.volume();
        if v > 0.0 {
            self.settings.volume = v;
        }
        self.settings.save();
    }
}

pub fn short_name_cow(p: &Path) -> Cow<'_, str> {
    p.file_name().map_or_else(|| p.to_string_lossy(), |n| n.to_string_lossy())
}

pub fn short_name(p: &Path) -> String {
    short_name_cow(p).into_owned()
}

fn plural_songs(n: usize) -> String {
    if n == 1 { "1 song".to_string() } else { format!("{n} songs") }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { one.to_string() } else { many.replacen("the ", &format!("the {n} "), 1) }
}
