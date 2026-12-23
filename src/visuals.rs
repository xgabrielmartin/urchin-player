use crate::bokeh::Bokeh;
use crate::club_lights::ClubLights;
use crate::galaxy::Galaxy;
use crate::lines::Lines;
use crate::picture::Picture;
use crate::scopes::Scopes;
use crate::settings::Visual;
use crate::spectrum::{Analyzer, Tap};
use crate::synthwave::Synthwave;
use crate::viz::Trace;

enum Slot {
    Spectrum(Box<Analyzer>),
    Scopes(Box<Scopes>),
    Picture(Visual, Box<dyn Picture>),
}

impl Slot {
    fn holds(&self, visual: Visual) -> bool {
        match self {
            Slot::Spectrum(_) => visual == Visual::Spectrum,
            Slot::Scopes(_) => visual.scope_mode().is_some(),
            Slot::Picture(v, _) => *v == visual,
        }
    }

    fn build(visual: Visual) -> Slot {
        let picture: Box<dyn Picture> = match visual {
            Visual::Spectrum => return Slot::Spectrum(Box::default()),
            Visual::Oscilloscope | Visual::Vectorscope | Visual::Spectroscope => return Slot::Scopes(Box::default()),
            Visual::Trace => Box::<Trace>::default(),
            Visual::Bokeh => Box::<Bokeh>::default(),
            Visual::BokehLight => Box::new(Bokeh::on_light()),
            Visual::Lines => Box::<Lines>::default(),
            Visual::Synthwave => Box::<Synthwave>::default(),
            Visual::SynthMoonWave => Box::new(Synthwave::moonlit()),
            Visual::Galaxy => Box::<Galaxy>::default(),
            Visual::ClubLights => Box::<ClubLights>::default(),
        };
        Slot::Picture(visual, picture)
    }
}

#[derive(Default)]
pub struct Visuals {
    slot: Option<Slot>,
}

impl Visuals {
    fn slot(&mut self, visual: Visual) -> &mut Slot {
        if !self.slot.as_ref().is_some_and(|s| s.holds(visual)) {
            self.slot = Some(Slot::build(visual));
        }
        self.slot.as_mut().expect("just filled")
    }

    pub fn spectrum(&mut self) -> &mut Analyzer {
        match self.slot(Visual::Spectrum) {
            Slot::Spectrum(a) => a,
            _ => unreachable!("built for Spectrum"),
        }
    }

    pub fn scopes(&mut self) -> &mut Scopes {
        match self.slot(Visual::Oscilloscope) {
            Slot::Scopes(s) => s,
            _ => unreachable!("built for a scope"),
        }
    }

    pub fn scopes_if_shown(&mut self) -> Option<&mut Scopes> {
        match self.slot.as_mut()? {
            Slot::Scopes(s) => Some(s),
            _ => None,
        }
    }

    pub fn picture(&mut self, visual: Visual) -> &mut dyn Picture {
        match self.slot(visual) {
            Slot::Picture(_, p) => p.as_mut(),
            _ => unreachable!("{visual:?} is not a picture visualizer"),
        }
    }

    pub fn is_active(&self, visual: Visual, tap: &Tap) -> bool {
        match &self.slot {
            Some(slot) if slot.holds(visual) => match slot {
                Slot::Spectrum(a) => a.is_active(),
                Slot::Scopes(s) => s.is_active(tap),
                Slot::Picture(_, p) => p.is_active(),
            },
            _ => false,
        }
    }
}
