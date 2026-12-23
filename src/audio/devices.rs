use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{DeviceId, Host};

use super::follower::{self, Follower};
use super::output::{Output, default_output_id, device_name, listed_outputs, output_name, trace_outputs};
use crate::trace::{self, tlog};

#[cfg(any(target_os = "macos", target_os = "windows"))]
const DEVICE_CHECK: Duration = Duration::from_secs(1);
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const DEVICE_CHECK: Duration = Duration::from_secs(5);
const DEFAULT_POLL: Duration = Duration::from_millis(250);
const UNLISTED: Duration = Duration::from_secs(2);

pub(super) enum Look {
    Stay,
    Vanished,
    Follow(String),
    Unreachable(String),
}

struct Left {
    id: DeviceId,
    name: String,
    at: Instant,
    looked: Instant,
}

pub(super) struct Devices {
    follower: Follower<DeviceId>,
    checked: Instant,
    default: Option<DeviceId>,
    default_polled: Instant,
    unlisted_since: Option<Instant>,
    left: Option<Left>,
    noted: String,
}

impl Devices {
    pub(super) fn new(host: &Host) -> Devices {
        let now = Instant::now();
        let follower = Follower::new(listed_outputs(host).map(|(ids, _)| ids).unwrap_or_default());
        if trace::on() {
            trace_outputs(host);
        }
        Devices { follower, checked: now, default: default_output_id(host), default_polled: now, unlisted_since: None, left: None, noted: String::new() }
    }

    pub(super) fn opened(&mut self) {
        self.checked = Instant::now();
    }

    pub(super) fn moved_off(&mut self, id: Option<DeviceId>, name: String) {
        let now = Instant::now();
        self.left = id.map(|id| Left { id, name, at: now, looked: now });
    }

    pub(super) fn left_behind(&mut self, host: &Host) -> Option<String> {
        let left = self.left.as_mut()?;
        if left.at.elapsed() >= follower::LEFT_BEHIND {
            self.left = None;
            return None;
        }
        if left.looked.elapsed() < DEFAULT_POLL {
            return None;
        }
        left.looked = Instant::now();
        let (present, unreadable) = listed_outputs(host)?;
        if unreadable || present.contains(&left.id) {
            return None;
        }
        let why = format!("{} went away just after the system moved the output off it", left.name);
        self.left = None;
        Some(why)
    }

    pub(super) fn check_due(&mut self, host: &Host) -> bool {
        if self.checked.elapsed() >= DEVICE_CHECK {
            return true;
        }
        let now = Instant::now();
        if now.duration_since(self.default_polled) < DEFAULT_POLL {
            return false;
        }
        self.default_polled = now;
        let default = default_output_id(host);
        let changed = default != self.default;
        if changed && trace::on() {
            let name = default.as_ref().map_or_else(|| "none".into(), |id| output_name(host, id));
            tlog!("the system default output changed to {name}");
        }
        self.default = default;
        changed || self.follower.confirm_due(now)
    }

    pub(super) fn check(&mut self, host: &Host, out: &Output) -> Look {
        self.checked = Instant::now();
        match self.look_around(host, out.id.as_ref()) {
            Look::Unreachable(name) => {
                let since = *self.unlisted_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= UNLISTED { Look::Unreachable(name) } else { Look::Stay }
            }
            look => {
                self.unlisted_since = None;
                look
            }
        }
    }

    fn look_around(&mut self, host: &Host, current: Option<&DeviceId>) -> Look {
        let Some((present, unreadable)) = listed_outputs(host) else { return Look::Stay };
        if trace::on() {
            let now = Instant::now();
            for id in present.iter().filter(|id| self.follower.seen_for(id, now).is_none()) {
                tlog!("output connected: {} [{id}]", output_name(host, id));
            }
            for id in self.follower.listed().filter(|id| !present.contains(id)) {
                tlog!("output left the device list: [{id}]");
            }
        }
        if current.is_some_and(|id| !unreadable && !present.contains(id)) {
            return Look::Vanished;
        }
        let default = host.default_output_device();
        let default_id = default.as_ref().and_then(|d| d.id().ok());
        let default_name = || default.as_ref().and_then(device_name);
        let now = Instant::now();
        if self.follower.check(&present, default_id.as_ref(), current, now).is_some() {
            return Look::Follow(default_name().unwrap_or_else(|| "the new default output".into()));
        }
        if trace::on() {
            self.note_not_following(host, default_id.as_ref(), current, now);
        }
        match (default_id.as_ref(), current) {
            (Some(d), Some(c)) if d != c && !present.contains(d) => Look::Unreachable(default_name().unwrap_or_else(|| d.to_string())),
            _ => Look::Stay,
        }
    }

    fn note_not_following(&mut self, host: &Host, default: Option<&DeviceId>, current: Option<&DeviceId>, now: Instant) {
        let note = match (default, current) {
            (Some(d), Some(c)) if d != c => {
                let why = match self.follower.seen_for(d, now) {
                    None => "not moving there, it isn't in the output list",
                    Some(Some(age)) if age <= follower::NEW_DEVICE => "it was just connected, moving there",
                    Some(_) => "it was already connected, moving there in 1 s if this output is still listed",
                };
                format!("the system default output is {} [{d}]; {why}", output_name(host, d))
            }
            _ => String::new(),
        };
        if note != self.noted {
            if !note.is_empty() {
                tlog!("{note}");
            }
            self.noted = note;
        }
    }
}
