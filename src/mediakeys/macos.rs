use std::time::Duration;

use core_foundation::runloop::{CFRunLoop, kCFRunLoopDefaultMode};
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection};

use super::{Change, MediaEvent, Playing, Sender};
use crate::audio::State;

pub struct System {
    controls: MediaControls,
}

fn translate(event: &MediaControlEvent) -> Option<MediaEvent> {
    Some(match event {
        MediaControlEvent::Toggle => MediaEvent::Toggle,
        MediaControlEvent::Play => MediaEvent::Play,
        MediaControlEvent::Pause => MediaEvent::Pause,
        MediaControlEvent::Next => MediaEvent::Next,
        MediaControlEvent::Previous => MediaEvent::Previous,
        MediaControlEvent::Stop => MediaEvent::Stop,
        MediaControlEvent::SeekBy(SeekDirection::Forward, by) => MediaEvent::SeekBy(by.as_secs_f64()),
        MediaControlEvent::SeekBy(SeekDirection::Backward, by) => MediaEvent::SeekBy(-by.as_secs_f64()),
        MediaControlEvent::SetPosition(to) => MediaEvent::SeekTo(to.0.as_secs_f64()),
        _ => return None,
    })
}

fn known(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

impl System {
    pub fn start(send: Sender) -> Option<System> {
        let config = PlatformConfig { dbus_name: "urchin", display_name: "Urchin Player", hwnd: None };
        let mut controls = MediaControls::new(config).ok()?;
        controls
            .attach(move |event: MediaControlEvent| {
                if let Some(event) = translate(&event) {
                    send(event);
                }
            })
            .ok()?;
        Some(System { controls })
    }

    #[expect(unsafe_code)]
    pub fn pump(&mut self) {
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::ZERO, true);
    }

    pub fn show(&mut self, playing: &Playing, change: Change) {
        if (change.track || change.state) && playing.state != State::Stopped {
            let _ = self.controls.set_metadata(MediaMetadata {
                title: known(&playing.meta.title),
                artist: known(&playing.meta.artist),
                album: known(&playing.meta.album),
                cover_url: None,
                duration: Duration::try_from_secs_f64(playing.duration).ok().filter(|d| !d.is_zero()),
            });
        }
        if change.track || change.state || change.position {
            let progress = Duration::try_from_secs_f64(playing.position()).ok().map(MediaPosition);
            let _ = self.controls.set_playback(match playing.state {
                State::Playing => MediaPlayback::Playing { progress },
                State::Paused => MediaPlayback::Paused { progress },
                State::Stopped => MediaPlayback::Stopped,
            });
        }
    }
}
