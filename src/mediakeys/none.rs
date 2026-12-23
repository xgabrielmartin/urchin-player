use super::{Change, Playing, Sender};

pub enum System {}

impl System {
    pub fn start(_send: Sender) -> Option<System> {
        None
    }

    pub fn pump(&mut self) {
        match *self {}
    }

    pub fn show(&mut self, _playing: &Playing, _change: Change) {
        match *self {}
    }
}
