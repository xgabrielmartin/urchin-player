use std::path::PathBuf;

use ratatui::layout::Rect;

use crate::library;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Menu(usize),
    MenuBar,
    Scope,
    MenuItem(usize),
    Back,
    Forward,
    Crumb(PathBuf),
    ToolShuffle,
    ToolPin,
    Column(usize),
    Row { col: usize, row: usize },
    Prev,
    Toggle,
    Next,
    Seek,
    Volume,
    Overlay,
    Backdrop,
    ThemeRow(usize),
    ThemeList,
    ThemeKeep,
    ThemeCancel,
    OpenPath,
    OpenPlace(usize),
    OpenRow(usize),
    OpenList,
    OpenButton(OpenButton),
    PlaylistPane(usize),
    PlaylistRow(usize),
    PlaylistSong(usize),
    QueuePane,
    QueueRow(usize),
    LibraryPane(usize),
    LibraryRow { col: usize, row: usize },
    LibraryOpen(usize),
    SearchList,
    SearchRow(usize),
    SearchPlay,
    SearchClose,
    EqBadge,
    EqBand(usize),
    EqReset,
    EqPreset,
    EqToggle,
    EqClose,
    PlaylistNameOk,
    AboutLink,
    PlaylistNameCancel,
    Divider(Divider),
    Tick(TickRow),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickRow {
    Folder { col: usize, row: usize },
    Queue(usize),
    Playlist(usize),
    Library(usize),
    Search(usize),
}

impl TickRow {
    pub fn row(self) -> usize {
        match self {
            TickRow::Folder { row, .. } | TickRow::Queue(row) | TickRow::Playlist(row) | TickRow::Library(row) | TickRow::Search(row) => row,
        }
    }

    pub(super) fn at(self, row: usize) -> TickRow {
        match self {
            TickRow::Folder { col, .. } => TickRow::Folder { col, row },
            TickRow::Queue(_) => TickRow::Queue(row),
            TickRow::Playlist(_) => TickRow::Playlist(row),
            TickRow::Library(_) => TickRow::Library(row),
            TickRow::Search(_) => TickRow::Search(row),
        }
    }

    pub fn row_target(self) -> Target {
        match self {
            TickRow::Folder { col, row } => Target::Row { col, row },
            TickRow::Queue(i) => Target::QueueRow(i),
            TickRow::Playlist(i) => Target::PlaylistSong(i),
            TickRow::Library(row) => Target::LibraryRow { col: library::SONGS, row },
            TickRow::Search(i) => Target::SearchRow(i),
        }
    }

    pub fn of(t: &Target) -> Option<TickRow> {
        match *t {
            Target::Tick(r) => Some(r),
            Target::Row { col, row } => Some(TickRow::Folder { col, row }),
            Target::QueueRow(i) => Some(TickRow::Queue(i)),
            Target::PlaylistSong(i) => Some(TickRow::Playlist(i)),
            Target::LibraryRow { col, row } if col == library::SONGS => Some(TickRow::Library(row)),
            Target::SearchRow(i) => Some(TickRow::Search(i)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Divider {
    Folders,
    Playlists,
    Library(usize),
    Visual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenButton {
    Open,
    Import,
    Play,
    Shuffle,
    Cancel,
}

pub struct Hit {
    pub rect: Rect,
    pub target: Target,
}

pub(super) const EQ_BUTTONS: [Target; 4] = [Target::EqPreset, Target::EqReset, Target::EqToggle, Target::EqClose];
