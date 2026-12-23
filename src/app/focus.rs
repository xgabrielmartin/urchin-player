use super::{Action, App, Target, menu_title_x};

impl App {
    pub(super) fn focus_stops(&self) -> Vec<Target> {
        let mut found: Vec<(u16, u16, Target)> = self
            .drawn
            .hits
            .iter()
            .filter(|h| {
                matches!(
                    h.target,
                    Target::Menu(_)
                        | Target::Back
                        | Target::Forward
                        | Target::EqBadge
                        | Target::ToolShuffle
                        | Target::ToolPin
                        | Target::Prev
                        | Target::Toggle
                        | Target::Next
                        | Target::Scope
                )
            })
            .map(|h| (h.rect.y, h.rect.x, h.target.clone()))
            .collect();
        found.sort_by_key(|f| (f.0, f.1));
        found.into_iter().map(|f| f.2).collect()
    }

    pub(super) fn focus_step(&mut self, dir: isize) {
        let stops = self.focus_stops();
        if stops.is_empty() {
            return;
        }
        let n = stops.len() as isize;
        let next = match self.key_focus.as_ref().and_then(|t| stops.iter().position(|s| s == t)) {
            Some(i) => (i as isize + dir).rem_euclid(n),
            None if dir > 0 => 0,
            None => n - 1,
        };
        self.key_focus = Some(stops[next as usize].clone());
    }

    pub(super) fn press_focused(&mut self) {
        match self.key_focus.take() {
            Some(Target::Menu(i)) => self.open_menu(i, menu_title_x(i)),
            Some(Target::Scope) => self.viz.takes_keys = self.scope_mode().is_some(),
            Some(target) => {
                self.press_button(&target);
            }
            None => {}
        }
    }

    pub(super) fn press_button(&mut self, target: &Target) -> bool {
        match target {
            Target::Back | Target::Forward if self.in_view() => self.leave_view(),
            Target::Back => self.nav_back(),
            Target::Forward => self.nav_forward(),
            Target::ToolShuffle => self.run(Action::ShuffleSelection),
            Target::ToolPin if self.in_view() => {}
            Target::ToolPin => self.toggle_pin_here(),
            Target::Prev => self.engine.previous(),
            Target::Toggle => self.run(Action::PlayPause),
            Target::Next => self.engine.next(),
            Target::EqBadge => self.run(Action::Equalizer),
            _ => return false,
        }
        true
    }
}
