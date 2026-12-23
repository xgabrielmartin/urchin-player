use super::{Action, Anchor, App, MenuItem, OpenMenu};
use crate::audio::{MAX_CROSSFADE, ReplayGain};
use crate::settings::Settings;

const CROSSFADE_CHOICES: [u32; 7] = [0, 2, 4, 6, 8, 10, MAX_CROSSFADE];

pub(super) fn crossfade_label(seconds: u32) -> String {
    if seconds == 0 { "Crossfade: Off".to_string() } else { format!("Crossfade: {seconds} s") }
}

pub(super) fn replaygain_name(mode: ReplayGain) -> &'static str {
    match mode {
        ReplayGain::Off => "Off",
        ReplayGain::Track => "Track",
        ReplayGain::Album => "Album",
    }
}

impl App {
    pub(super) fn change(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        self.settings.save();
    }

    pub(super) fn toggle_continue(&mut self) {
        self.change(|s| s.continue_folders = !s.continue_folders);
        self.say(if self.settings.continue_folders { "when a folder ends, the next folder plays" } else { "playback stops when the folder ends" });
    }

    pub(super) fn toggle_shuffle_albums(&mut self) {
        self.change(|s| s.shuffle_albums = !s.shuffle_albums);
        self.say(if self.settings.shuffle_albums { "shuffle now mixes whole albums" } else { "shuffle now mixes single songs" });
    }

    pub(super) fn show_crossfade_menu(&mut self, at: Anchor) {
        let item = |&seconds: &u32| MenuItem {
            checked: Some(self.settings.crossfade == seconds),
            ..MenuItem::new(if seconds == 0 { "Off".to_string() } else { format!("{seconds} seconds") }, "", Action::SetCrossfade(seconds))
        };
        self.menu = Some(OpenMenu::new(CROSSFADE_CHOICES.iter().map(item).collect(), at));
    }

    pub(super) fn set_crossfade(&mut self, seconds: u32) {
        self.engine.set_crossfade(seconds);
        self.change(|s| s.crossfade = seconds);
        self.say(if seconds == 0 { "crossfade off: songs join without a gap".to_string() } else { format!("crossfade: {seconds} seconds between songs") });
    }

    pub(super) fn show_replaygain_menu(&mut self, at: Anchor) {
        let item = |mode: ReplayGain| MenuItem {
            checked: Some(self.settings.replaygain == mode),
            ..MenuItem::new(replaygain_name(mode), "", Action::SetReplayGain(mode))
        };
        self.menu = Some(OpenMenu::new([ReplayGain::Off, ReplayGain::Track, ReplayGain::Album].map(item).into(), at));
    }

    pub(super) fn set_replaygain(&mut self, mode: ReplayGain) {
        self.engine.set_replaygain(mode);
        self.change(|s| s.replaygain = mode);
        self.say(match mode {
            ReplayGain::Off => "ReplayGain off: songs play as they are",
            ReplayGain::Track => "ReplayGain: every song at the same loudness",
            ReplayGain::Album => "ReplayGain: every album at the same loudness",
        });
    }
}
