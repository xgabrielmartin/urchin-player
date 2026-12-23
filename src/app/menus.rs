use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::options::{crossfade_label, replaygain_name};
use super::{App, NameFor, OpenMode, Overlay, View};
use crate::audio::{Repeat, ReplayGain, State};
use crate::fsx::{self, Entry, Kind};
use crate::playlists;
use crate::reveal;
use crate::settings::Visual;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    OpenFolder,
    ImportPlaylist,
    NewPlaylist,
    RenamePlaylist(PathBuf),
    DeletePlaylist(PathBuf),
    Playlists,
    Queue,
    Library,
    LibraryShowSongs,
    LibraryShow,
    Search,
    SearchPlay,
    SearchPlayNext,
    SearchAddToQueue,
    SearchShow,
    PlayNext,
    AddToQueue,
    QueuePlay,
    QueueMoveUp,
    QueueMoveDown,
    MoveSongUp,
    MoveSongDown,
    ResetOrder,
    QueueRemove,
    ClearQueue,
    ShuffleQueue,
    SaveQueue,
    AddToPlaylistMenu(PathBuf),
    AddToPlaylist { playlist: PathBuf, songs: Arc<[PathBuf]> },
    ClearTicks,
    OpenRecent(PathBuf),
    OpenPinned(PathBuf),
    ClearRecent,
    Quit,
    PlayPause,
    Next,
    NextAlbum,
    Previous,
    Stop,
    SeekBy(f64),
    VolumeBy(f32),
    ToggleRepeat(Repeat),
    ToggleShuffleAlbums,
    ToggleContinue,
    Reveal(PathBuf),
    CopyPath(PathBuf),
    Theme,
    Equalizer,
    EqPreset(u8),
    EqSavePreset,
    EqMyPresetMenu(u8),
    EqRenamePreset(u8),
    EqDeletePreset(u8),
    ToggleEq,
    CrossfadeMenu,
    SetCrossfade(u32),
    ReplayGainMenu,
    SetReplayGain(ReplayGain),
    SetFlipped(bool),
    ToggleCompact,
    ToggleVisual(Visual),
    MusicFolder,
    ToggleHidden,
    PlaySelection,
    ShuffleSelection,
    TogglePinSelection,
    OpenSelection,
    Help,
    About,
}

#[derive(Clone)]
pub struct MenuItem {
    pub label: String,
    pub shortcut: &'static str,
    pub action: Option<Action>,
    pub checked: Option<bool>,
    pub heading: bool,
}

impl MenuItem {
    pub(super) fn new(label: impl Into<String>, shortcut: &'static str, action: Action) -> MenuItem {
        MenuItem { label: label.into(), shortcut, action: Some(action), checked: None, heading: false }
    }
    pub(super) fn sep() -> MenuItem {
        MenuItem { label: String::new(), shortcut: "", action: None, checked: None, heading: false }
    }
    pub(super) fn heading(label: &str) -> MenuItem {
        MenuItem { label: label.into(), shortcut: "", action: None, checked: None, heading: true }
    }
    pub fn is_separator(&self) -> bool {
        self.action.is_none() && self.label.is_empty()
    }
}

pub const MENUS: &[&str] = &["File", "Playback", "Settings", "Help"];

pub struct OpenMenu {
    pub items: Vec<MenuItem>,
    pub anchor: Anchor,
    pub title_index: Option<usize>,
    pub hover: Option<usize>,
    pub offset: usize,
    pub clicked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    At { x: u16, y: u16 },
    Click { col: u16, row: u16 },
}

impl Anchor {
    pub(super) fn as_click(self) -> Anchor {
        match self {
            Anchor::At { x, y } => Anchor::Click { col: x, row: y.saturating_sub(1) },
            click => click,
        }
    }
}

impl OpenMenu {
    pub(super) fn hover_next(&mut self, step: isize) {
        let len = self.items.len();
        let Some(last) = len.checked_sub(1) else { return };
        let mut at = self.hover.unwrap_or(if step > 0 { last } else { 0 });
        for _ in 0..len {
            at = (at as isize + step).rem_euclid(len as isize) as usize;
            if self.items[at].action.is_some() {
                break;
            }
        }
        self.hover = Some(at);
    }

    pub fn new(items: Vec<MenuItem>, anchor: Anchor) -> OpenMenu {
        OpenMenu { items, anchor, title_index: None, hover: None, offset: 0, clicked: false }
    }
}

pub(super) fn file_items(path: &Path) -> [MenuItem; 2] {
    [MenuItem::new(reveal::label(), "", Action::Reveal(path.to_path_buf())), MenuItem::new("Copy Path", "", Action::CopyPath(path.to_path_buf()))]
}

pub fn menu_title_x(index: usize) -> u16 {
    let mut x = 2u16;
    for m in MENUS.iter().take(index) {
        x += m.chars().count() as u16 + 3;
    }
    x
}

pub(super) fn menu_title_at(col: u16) -> Option<usize> {
    MENUS.iter().enumerate().find_map(|(i, name)| {
        let x = menu_title_x(i);
        (col + 1 >= x && col < x + name.chars().count() as u16 + 1).then_some(i)
    })
}

const VISUALIZER_MENU: [(&str, Visual); 12] = [
    ("Bokeh", Visual::Bokeh),
    ("Bokeh Light", Visual::BokehLight),
    ("Club Lights", Visual::ClubLights),
    ("Galaxy", Visual::Galaxy),
    ("Lines", Visual::Lines),
    ("Oscilloscope", Visual::Oscilloscope),
    ("Spectroscope", Visual::Spectroscope),
    ("Stereo", Visual::Spectrum),
    ("SynthMoonWave", Visual::SynthMoonWave),
    ("Synthwave", Visual::Synthwave),
    ("Trace", Visual::Trace),
    ("Vectorscope", Visual::Vectorscope),
];

impl App {
    pub fn file_menu_items(&self) -> Vec<MenuItem> {
        let mut v = vec![
            MenuItem::new("Open Folder…", "Ctrl+O", Action::OpenFolder),
            MenuItem::new("New Playlist…", "", Action::NewPlaylist),
            MenuItem::new("Add New Playlist…", "", Action::ImportPlaylist),
        ];
        if !self.settings.pinned.is_empty() {
            v.push(MenuItem::sep());
            for p in self.settings.pinned.iter().take(10) {
                v.push(MenuItem::new(format!("☆ {}", fsx::contract_tilde(&p.to_string_lossy())), "", Action::OpenPinned(p.clone())));
            }
        }
        v.push(MenuItem::sep());
        if self.settings.recent.is_empty() {
            v.push(MenuItem { label: "No Recent Folders".into(), shortcut: "", action: None, checked: None, heading: false });
        } else {
            for p in self.settings.recent.iter().take(10) {
                v.push(MenuItem::new(fsx::contract_tilde(&p.to_string_lossy()), "", Action::OpenRecent(p.clone())));
            }
            v.push(MenuItem::new("Clear Recent Folders", "", Action::ClearRecent));
        }
        v.push(MenuItem::sep());
        v.push(MenuItem::new("Quit", "Q", Action::Quit));
        v
    }

    pub fn menu_items(&self, index: usize) -> Vec<MenuItem> {
        match index {
            0 => self.file_menu_items(),
            1 => vec![
                MenuItem { checked: Some(matches!(self.view, View::Playlists(_))), ..MenuItem::new("Playlists", "", Action::Playlists) },
                MenuItem { checked: Some(matches!(self.view, View::Queue(_))), ..MenuItem::new("Queue", "Shift+W", Action::Queue) },
                MenuItem::new("Search…", "/", Action::Search),
                MenuItem { checked: Some(matches!(self.view, View::Library(_))), ..MenuItem::new("Library", "I", Action::Library) },
                MenuItem::sep(),
                MenuItem::new(if self.status.state == State::Playing { "Pause" } else { "Play" }, "Space", Action::PlayPause),
                MenuItem::new("Next", "N", Action::Next),
                MenuItem::new("Next Album", "Shift+A", Action::NextAlbum),
                MenuItem::new("Previous", "B", Action::Previous),
                MenuItem::new("Stop", "S", Action::Stop),
                MenuItem::sep(),
                MenuItem::new("Forward 10 Seconds", ".", Action::SeekBy(10.0)),
                MenuItem::new("Back 10 Seconds", ",", Action::SeekBy(-10.0)),
                MenuItem::new("Volume Up", "+", Action::VolumeBy(0.01)),
                MenuItem::new("Volume Down", "-", Action::VolumeBy(-0.01)),
                MenuItem::sep(),
                MenuItem { checked: Some(self.settings.repeat == Repeat::One), ..MenuItem::new("Repeat", "", Action::ToggleRepeat(Repeat::One)) },
                MenuItem { checked: Some(self.settings.repeat == Repeat::All), ..MenuItem::new("Repeat All", "", Action::ToggleRepeat(Repeat::All)) },
                MenuItem { checked: Some(self.settings.shuffle_albums), ..MenuItem::new("Shuffle Albums", "", Action::ToggleShuffleAlbums) },
                MenuItem { checked: Some(self.settings.continue_folders), ..MenuItem::new("Continue Into Next Folder", "", Action::ToggleContinue) },
                MenuItem::sep(),
                MenuItem::new("Shuffle Queue", "", Action::ShuffleQueue),
                MenuItem::new("Clear Queue", "", Action::ClearQueue),
                MenuItem::new("Save Queue as Playlist…", "", Action::SaveQueue),
            ],
            2 => vec![
                MenuItem::new("Equalizer…", "Ctrl+E", Action::Equalizer),
                MenuItem { checked: Some(self.settings.eq_enabled), ..MenuItem::new("Equalizer On", "", Action::ToggleEq) },
                MenuItem::new(crossfade_label(self.settings.crossfade), "›", Action::CrossfadeMenu),
                MenuItem::new(format!("ReplayGain: {}", replaygain_name(self.settings.replaygain)), "›", Action::ReplayGainMenu),
                MenuItem::sep(),
                MenuItem::new("Theme…", "Ctrl+T", Action::Theme),
                MenuItem { checked: Some(!self.settings.flipped), ..MenuItem::new("Standard View", "", Action::SetFlipped(false)) },
                MenuItem { checked: Some(self.settings.flipped), ..MenuItem::new("Flipped View", "", Action::SetFlipped(true)) },
                MenuItem { checked: Some(self.settings.compact), ..MenuItem::new("Minimalist View", "", Action::ToggleCompact) },
                MenuItem::sep(),
                MenuItem::heading("[ Visualizers ]"),
            ]
            .into_iter()
            .chain(VISUALIZER_MENU.iter().map(|&(label, visual)| MenuItem {
                checked: Some(self.settings.analyzer && self.settings.visual == visual),
                ..MenuItem::new(label, "", Action::ToggleVisual(visual))
            }))
            .chain([
                MenuItem::sep(),
                MenuItem::new("Music Folder…", "", Action::MusicFolder),
                MenuItem { checked: Some(self.settings.show_hidden), ..MenuItem::new("Show Hidden Folders", "", Action::ToggleHidden) },
            ])
            .collect(),
            _ => vec![MenuItem::new("Keyboard & Mouse", "F1", Action::Help), MenuItem::new("About Urchin Player", "", Action::About)],
        }
    }

    pub(super) fn order_items(&self) -> Vec<MenuItem> {
        let c = &self.folders.levels[self.folders.focus];
        let Some(i) = c.selected else { return Vec::new() };
        let song = |i: usize| c.entries.get(i).is_some_and(|e| e.kind == Kind::Track);
        let mut v = Vec::new();
        if i > 0 && song(i - 1) {
            v.push(MenuItem::new("Move Up", "Shift+K", Action::MoveSongUp));
        }
        if song(i + 1) {
            v.push(MenuItem::new("Move Down", "Shift+J", Action::MoveSongDown));
        }
        if self.folders.order.is_custom(&c.dir) {
            v.push(MenuItem::new("Reset Order", "", Action::ResetOrder));
        }
        if !v.is_empty() {
            v.insert(0, MenuItem::sep());
        }
        v
    }

    pub(super) fn context_items(&self, e: &Entry) -> Vec<MenuItem> {
        let mut v = vec![
            MenuItem::new("Shuffle", "", Action::ShuffleSelection),
            MenuItem::new("Play Next", "Shift+N", Action::PlayNext),
            MenuItem::new("Add to Queue", "Shift+Q", Action::AddToQueue),
        ];
        if e.kind == Kind::Track {
            v.push(MenuItem::new("Add to Playlist", "›", Action::AddToPlaylistMenu(e.path.clone())));
            v.extend(self.order_items());
        }
        if e.kind == Kind::Folder {
            v.push(MenuItem::new("Open", "→", Action::OpenSelection));
            let pinned = self.settings.pinned.contains(&e.path);
            v.push(MenuItem::new(if pinned { "Unpin" } else { "Pin" }, "", Action::TogglePinSelection));
        }
        v.push(MenuItem::sep());
        v.extend(file_items(&e.path));
        v
    }

    pub fn open_menu(&mut self, index: usize, x: u16) {
        let items = self.menu_items(index);
        self.menu = Some(OpenMenu { title_index: Some(index), ..OpenMenu::new(items, Anchor::At { x, y: 1 }) });
    }

    pub(super) fn put_away_menu_bar(&mut self) {
        self.menu = None;
        if self.settings.compact {
            self.bars.menu_peek = false;
            self.bars.menu_held = true;
        }
    }

    pub(super) fn click_menu(&mut self, index: usize) {
        self.open_menu(index, menu_title_x(index));
        if let Some(m) = self.menu.as_mut() {
            m.clicked = true;
        }
    }

    pub fn run(&mut self, action: Action) {
        let at = self.menu.take().map_or(Anchor::Click { col: 2, row: 2 }, |m| m.anchor.as_click());
        match action {
            Action::AddToPlaylistMenu(song) => self.show_playlist_menu(self.ticked_songs().unwrap_or_else(|| vec![song]), at),
            Action::AddToPlaylist { playlist, songs } => self.add_to_playlist(&playlist, &songs),
            Action::ClearTicks => {
                self.clear_ticks();
            }
            Action::OpenFolder => self.show_open(OpenMode::Open),
            Action::ImportPlaylist => self.show_open(OpenMode::ImportPlaylists),
            Action::MusicFolder => self.show_open(OpenMode::MusicFolder),
            Action::NewPlaylist => self.overlay = Some(Overlay::PlaylistName(String::new(), NameFor::New)),
            Action::RenamePlaylist(path) => self.overlay = Some(Overlay::PlaylistName(playlists::name_of(&path), NameFor::Rename(path))),
            Action::DeletePlaylist(path) => self.delete_playlist(&path),
            Action::Playlists if matches!(self.view, View::Playlists(_)) => self.view = View::Folders,
            Action::Playlists => self.open_playlists(None),
            Action::Queue if matches!(self.view, View::Queue(_)) => self.view = View::Folders,
            Action::Queue => self.open_queue(),
            Action::Library if matches!(self.view, View::Library(_)) => self.view = View::Folders,
            Action::Library => self.open_library(),
            Action::LibraryShowSongs => self.library_show_songs(),
            Action::LibraryShow => self.library_show(),
            Action::Search => self.show_search(),
            Action::SearchPlay => self.search_play(),
            Action::SearchPlayNext => self.search_enqueue(true),
            Action::SearchAddToQueue => self.search_enqueue(false),
            Action::SearchShow => self.search_show(),
            Action::PlayNext => self.enqueue_selection(true),
            Action::AddToQueue => self.enqueue_selection(false),
            Action::QueuePlay => self.queue_play(),
            Action::QueueMoveUp => self.queue_move(-1),
            Action::QueueMoveDown => self.queue_move(1),
            Action::MoveSongUp => self.move_song(-1),
            Action::MoveSongDown => self.move_song(1),
            Action::ResetOrder => self.reset_order(),
            Action::QueueRemove => self.queue_remove(),
            Action::ClearQueue => self.clear_queue(),
            Action::ShuffleQueue => self.shuffle_queue(),
            Action::SaveQueue => self.save_queue(),
            Action::OpenRecent(dir) | Action::OpenPinned(dir) => self.open_known_folder(&dir),
            Action::ClearRecent => self.change(|s| s.recent.clear()),
            Action::Quit => self.quit = true,
            Action::PlayPause => self.play_pause(),
            Action::Next => self.engine.next(),
            Action::NextAlbum => self.next_album(),
            Action::Previous => self.engine.previous(),
            Action::Stop => {
                self.reading_albums = None;
                self.engine.stop();
            }
            Action::SeekBy(seconds) => self.engine.seek_by(seconds),
            Action::VolumeBy(by) => self.set_volume(self.engine.volume() + by),
            Action::Reveal(path) => self.reveal(path),
            Action::CopyPath(path) => self.copy_path(&path, "copied the path"),
            Action::ToggleContinue => self.toggle_continue(),
            Action::ToggleShuffleAlbums => self.toggle_shuffle_albums(),
            Action::ToggleRepeat(mode) => self.set_repeat(if self.settings.repeat == mode { Repeat::Off } else { mode }),
            Action::Theme => self.show_theme_picker(),
            Action::Equalizer => self.overlay = Some(Overlay::Equalizer),
            Action::ToggleEq => self.eq_toggle(),
            Action::CrossfadeMenu => self.show_crossfade_menu(at),
            Action::SetCrossfade(seconds) => self.set_crossfade(seconds),
            Action::ReplayGainMenu => self.show_replaygain_menu(at),
            Action::SetReplayGain(mode) => self.set_replaygain(mode),
            Action::EqPreset(id) => self.eq_preset(id),
            Action::EqSavePreset => self.eq_save_preset(),
            Action::EqMyPresetMenu(id) => self.my_preset_menu(id, Anchor::At { x: self.drawn.eq_preset_x, y: self.drawn.eq.y }),
            Action::EqRenamePreset(id) => self.eq_rename_preset(id),
            Action::EqDeletePreset(id) => self.eq_delete_preset(id),
            Action::SetFlipped(flipped) => self.change(|s| s.flipped = flipped),
            Action::ToggleCompact => self.change(|s| s.compact = !s.compact),
            Action::ToggleVisual(visual) => self.toggle_visual(visual),
            Action::ToggleHidden => {
                self.change(|s| s.show_hidden = !s.show_hidden);
                self.refresh();
            }
            Action::PlaySelection => self.play_ticked_or_here(false),
            Action::ShuffleSelection => self.play_ticked_or_here(true),
            Action::OpenSelection => self.enter_selected(),
            Action::TogglePinSelection => self.toggle_pin_here(),
            Action::Help => self.overlay = Some(Overlay::Help),
            Action::About => self.overlay = Some(Overlay::About),
        }
    }
}
