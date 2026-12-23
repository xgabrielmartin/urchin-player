use std::path::PathBuf;
use std::sync::Arc;

use super::App;
use crate::audio::State;
use crate::scopes;
use crate::settings::Visual;
use crate::spectrum::Tap;
use crate::visuals::Visuals;

pub type LabelKey = (usize, u16, u16, u32);

pub struct Visualizer {
    pub tap: Arc<Tap>,
    pub visuals: Visuals,
    pub labels: Option<(LabelKey, Vec<(usize, u16)>)>,
    pub takes_keys: bool,
    pub(super) frozen: bool,
    paused_on: Option<(u64, usize, Option<PathBuf>)>,
    thawed: bool,
    seed_for: Option<(PathBuf, u64, u64)>,
}

impl Visualizer {
    pub(super) fn new(tap: Arc<Tap>) -> Visualizer {
        Visualizer { tap, visuals: Visuals::default(), labels: None, takes_keys: false, frozen: false, paused_on: None, thawed: false, seed_for: None }
    }
}

impl App {
    pub fn scope_mode(&self) -> Option<scopes::Mode> {
        self.settings.analyzer.then(|| self.settings.visual.scope_mode()).flatten()
    }

    pub(super) fn show_scope(&mut self, mode: scopes::Mode) {
        self.settings.visual = mode.into();
        self.settings.save();
    }

    pub(super) fn toggle_visual(&mut self, visual: Visual) {
        if (self.settings.analyzer, self.settings.visual) == (true, visual) {
            self.settings.analyzer = false;
        } else {
            self.settings.visual = visual;
            self.settings.analyzer = true;
        }
        self.settings.save();
    }

    pub fn trace_seed(&mut self) -> u64 {
        let length_ms = (self.status.duration * 1000.0) as u64;
        let Some(path) = self.status.current() else {
            return self.viz.seed_for.as_ref().map_or(0, |t| t.2);
        };
        if let Some((known, ms, seed)) = &self.viz.seed_for
            && known == path
            && *ms == length_ms
        {
            return *seed;
        }
        let size = std::fs::metadata(path).map_or(0, |m| m.len());
        let seed = crate::viz::song_seed(size, length_ms);
        self.viz.seed_for = Some((path.clone(), length_ms, seed));
        seed
    }

    pub(crate) fn follow_pause(&mut self) {
        let was = self.viz.frozen;
        let st = &self.status;
        if st.state == State::Paused && !st.output_lost {
            let song = (st.plays, st.index, st.current().cloned());
            let on = self.viz.paused_on.get_or_insert_with(|| song.clone());
            self.viz.frozen = *on == song;
        } else {
            self.viz.paused_on = None;
            self.viz.frozen = false;
        }
        if was && !self.viz.frozen {
            self.viz.thawed = true;
        }
    }

    pub fn viz_hold(&mut self) -> bool {
        let hold = self.viz.frozen || self.viz.thawed;
        self.viz.thawed = false;
        hold
    }
}
