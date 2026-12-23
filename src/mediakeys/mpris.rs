use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Poll, Waker};

use zbus::connection::Builder;
use zbus::fdo::RequestNameFlags;
use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, Variant, fdo, interface};

use super::{Change, MediaEvent, Playing, Sender};
use crate::audio::{Repeat, State};
use crate::lock::Lock;

const PATH: &str = "/org/mpris/MediaPlayer2";
const NAME: &str = "org.mpris.MediaPlayer2.urchin";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

struct Board {
    playing: Playing,
    news: Change,
    closed: bool,
    waiting: Option<Waker>,
}

struct Shared(Mutex<Board>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Board> {
        self.0.locked()
    }

    fn write(&self, f: impl FnOnce(&mut Board)) {
        let mut board = self.lock();
        f(&mut board);
        let waiting = board.waiting.take();
        drop(board);
        if let Some(waker) = waiting {
            waker.wake();
        }
    }

    async fn news(&self) -> Option<Change> {
        std::future::poll_fn(|cx| {
            let mut board = self.lock();
            if board.closed {
                return Poll::Ready(None);
            }
            let news = std::mem::take(&mut board.news);
            if news != Change::default() {
                return Poll::Ready(Some(news));
            }
            board.waiting = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

fn micros(seconds: f64) -> i64 {
    (seconds * 1e6) as i64
}

fn seconds(micros: i64) -> f64 {
    micros as f64 / 1e6
}

fn track_id(playing: &Playing) -> String {
    match &playing.song {
        Some(_) => format!("/org/urchin/play/{}/song/{}", playing.track.0, playing.track.1),
        None => NO_TRACK.into(),
    }
}

struct Root {
    send: Sender,
}

#[interface(name = "org.mpris.MediaPlayer2", spawn = false, introspection_docs = false)]
impl Root {
    fn raise(&self) {}

    fn quit(&self) {
        (self.send)(MediaEvent::Quit);
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &'static str {
        "Urchin Player"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    shared: Arc<Shared>,
    send: Sender,
}

impl Player {
    fn now(&self) -> Playing {
        self.shared.lock().playing.clone()
    }

    fn has_songs(&self) -> bool {
        self.shared.lock().playing.state != State::Stopped
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player", spawn = false, introspection_docs = false)]
impl Player {
    fn next(&self) {
        (self.send)(MediaEvent::Next);
    }

    fn previous(&self) {
        (self.send)(MediaEvent::Previous);
    }

    fn pause(&self) {
        (self.send)(MediaEvent::Pause);
    }

    fn play_pause(&self) {
        (self.send)(MediaEvent::Toggle);
    }

    fn stop(&self) {
        (self.send)(MediaEvent::Stop);
    }

    fn play(&self) {
        (self.send)(MediaEvent::Play);
    }

    fn seek(&self, offset: i64) {
        (self.send)(MediaEvent::SeekBy(seconds(offset)));
    }

    #[expect(clippy::needless_pass_by_value)]
    fn set_position(&self, track: ObjectPath<'_>, position: i64) {
        let now = self.now();
        let to = seconds(position);
        if track.as_str() == track_id(&now) && to >= 0.0 && (now.duration <= 0.0 || to <= now.duration) {
            (self.send)(MediaEvent::SeekTo(to));
        }
    }

    fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported("Urchin plays the songs in its own window".into()))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &'static str {
        match self.shared.lock().playing.state {
            State::Playing => "Playing",
            State::Paused => "Paused",
            State::Stopped => "Stopped",
        }
    }

    #[zbus(property)]
    fn loop_status(&self) -> &'static str {
        match self.shared.lock().playing.repeat {
            Repeat::Off => "None",
            Repeat::One => "Track",
            Repeat::All => "Playlist",
        }
    }

    #[zbus(property)]
    fn set_loop_status(&self, status: &str) -> fdo::Result<()> {
        let repeat = match status {
            "None" => Repeat::Off,
            "Track" => Repeat::One,
            "Playlist" => Repeat::All,
            _ => return Err(fdo::Error::InvalidArgs(format!("{status} is not a loop status"))),
        };
        self.shared.lock().playing.repeat = repeat;
        (self.send)(MediaEvent::Repeat(repeat));
        Ok(())
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<&'static str, Variant<'static>> {
        let now = self.now();
        let mut all = HashMap::new();
        if let Ok(id) = ObjectPath::try_from(track_id(&now)) {
            all.insert("mpris:trackid", Variant::new(id));
        }
        if let Some(song) = &now.song {
            all.insert("xesam:url", Variant::new(crate::reveal::file_uri(song)));
        }
        if now.duration > 0.0 {
            all.insert("mpris:length", Variant::new(micros(now.duration)));
        }
        let meta = now.meta;
        if !meta.title.is_empty() {
            all.insert("xesam:title", Variant::new(meta.title));
        }
        if !meta.artist.is_empty() {
            all.insert("xesam:artist", Variant::new(vec![meta.artist]));
        }
        if !meta.album.is_empty() {
            all.insert("xesam:album", Variant::new(meta.album));
        }
        all
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        (f64::from(self.shared.lock().playing.volume) * 100.0).round() / 100.0
    }

    #[zbus(property)]
    fn set_volume(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0) as f32;
        self.shared.lock().playing.volume = volume;
        (self.send)(MediaEvent::Volume(volume));
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        micros(self.shared.lock().playing.position())
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.has_songs()
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.has_songs()
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.has_songs()
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.has_songs()
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.has_songs()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

async fn serve(bus: Builder<'_>, shared: Arc<Shared>, send: Sender) -> zbus::Result<()> {
    let bus = bus.build().await?;
    let server = bus.object_server();
    server.at(PATH, Root { send: send.clone() }).await?;
    server.at(PATH, Player { shared: shared.clone(), send }).await?;
    let politely = RequestNameFlags::DO_NOT_QUEUE;
    if let Err(zbus::Error::NameTaken) = bus.request_name_with_flags(NAME, politely).await {
        let own = format!("{NAME}.instance{}", std::process::id());
        bus.request_name_with_flags(own, politely).await?;
    }

    let player = server.interface::<_, Player>(PATH).await?;
    let to = player.signal_emitter();
    let mut had_songs = false;
    while let Some(news) = shared.news().await {
        let now = player.get().await;
        if news.track {
            now.metadata_changed(to).await?;
        }
        if news.state {
            now.playback_status_changed(to).await?;
        }
        if now.has_songs() != had_songs {
            had_songs = !had_songs;
            now.can_go_next_changed(to).await?;
            now.can_go_previous_changed(to).await?;
            now.can_play_changed(to).await?;
            now.can_pause_changed(to).await?;
            now.can_seek_changed(to).await?;
        }
        if news.position && !news.track {
            Player::seeked(to, now.position()).await?;
        }
        if news.volume {
            now.volume_changed(to).await?;
        }
        if news.repeat {
            now.loop_status_changed(to).await?;
        }
    }
    Ok(())
}

pub struct System {
    shared: Arc<Shared>,
}

impl System {
    pub fn start(send: Sender) -> Option<System> {
        System::start_on(Builder::session(), send)
    }

    fn start_on(bus: Builder<'static>, send: Sender) -> Option<System> {
        let board = Board { playing: Playing::nothing(), news: Change::default(), closed: false, waiting: None };
        let shared = Arc::new(Shared(Mutex::new(board)));
        let served = shared.clone();
        std::thread::Builder::new()
            .name("urchin-mpris".into())
            .spawn(move || {
                if let Err(e) = zbus::block_on(serve(bus, served, send)) {
                    crate::trace::tlog!("media keys: no longer on the session bus: {e}");
                }
            })
            .ok()?;
        Some(System { shared })
    }

    pub fn pump(&mut self) {}

    pub fn show(&mut self, playing: &Playing, change: Change) {
        self.shared.write(|board| {
            board.playing = playing.clone();
            board.news = Change {
                track: board.news.track || change.track,
                state: board.news.state || change.state,
                position: board.news.position || change.position,
                volume: board.news.volume || change.volume,
                repeat: board.news.repeat || change.repeat,
            };
        });
    }
}

impl Drop for System {
    fn drop(&mut self) {
        self.shared.write(|board| board.closed = true);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    use zbus::Connection;

    use super::*;
    use crate::audio::{Status, TrackMeta};
    use crate::mediakeys::Media;

    struct Bus {
        daemon: Child,
        address: String,
    }

    impl Bus {
        fn start() -> Bus {
            let mut daemon = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("dbus-daemon");
            let mut address = String::new();
            BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address).unwrap();
            Bus { daemon, address: address.trim().to_string() }
        }

        fn media(&self) -> (Media, mpsc::Receiver<MediaEvent>) {
            let (tx, rx) = mpsc::channel();
            let send = move |event| tx.send(event).unwrap();
            let system = System::start_on(Builder::address(self.address.as_str()), Arc::new(send)).unwrap();
            (Media { system, told: Playing::nothing() }, rx)
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    fn playing(index: usize, position: f64) -> Status {
        Status {
            state: State::Playing,
            queue: Arc::new(vec!["/Music/a.flac".into(), "/Music/b.flac".into()]),
            index,
            position,
            duration: 180.0,
            meta: TrackMeta { title: format!("Song {index}"), artist: "Artist".into(), album: String::new() },
            plays: 1,
            ..Status::default()
        }
    }

    #[test]
    #[ignore]
    fn a_desktop_sees_and_controls_the_player() {
        let daemon = Bus::start();
        let (mut media, events) = daemon.media();
        media.update(&playing(1, 60.0), 0.8, Repeat::All);
        zbus::block_on(async {
            let bus = Builder::address(daemon.address.as_str()).build().await.unwrap();
            let get = async |property: &str| property_of(&bus, NAME, property).await;
            for _ in 0..200 {
                if get("PlaybackStatus").await.is_some_and(|v| v == "Playing") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(get("PlaybackStatus").await.as_deref(), Some("Playing"));
            assert_eq!(get("LoopStatus").await.as_deref(), Some("Playlist"));
            let at = position_of(&bus).await;
            assert!((60.0..65.0).contains(&at), "{at}");
            std::thread::sleep(Duration::from_millis(300));
            assert!(position_of(&bus).await > at + 0.2);

            media.update(&playing(1, 120.0), 0.8, Repeat::All);
            assert!((120.0..125.0).contains(&position_of(&bus).await));

            let player = zbus::Proxy::new(&bus, NAME, PATH, "org.mpris.MediaPlayer2.Player").await.unwrap();
            player.call_method("PlayPause", &()).await.unwrap();
            player.call_method("Seek", &(-5_000_000_i64)).await.unwrap();
            let here = ObjectPath::try_from("/org/urchin/play/1/song/1").unwrap();
            let elsewhere = ObjectPath::try_from("/org/urchin/play/1/song/0").unwrap();
            for (track, to) in [(&elsewhere, 1_000_000_i64), (&here, 500_000_000), (&here, 90_000_000)] {
                player.call_method("SetPosition", &(track, to)).await.unwrap();
            }
            player.set_property("Volume", 7.0).await.unwrap();
        });
        let got: Vec<MediaEvent> = (0..4).map(|_| events.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert_eq!(got, [MediaEvent::Toggle, MediaEvent::SeekBy(-5.0), MediaEvent::SeekTo(90.0), MediaEvent::Volume(1.0)]);
        assert!(events.try_recv().is_err());
    }

    #[test]
    #[ignore]
    fn a_second_player_gets_a_name_of_its_own() {
        let daemon = Bus::start();
        let (mut first, _a) = daemon.media();
        first.update(&playing(0, 0.0), 1.0, Repeat::Off);
        zbus::block_on(async {
            let bus = Builder::address(daemon.address.as_str()).build().await.unwrap();
            let names = async || -> Vec<String> {
                let all = fdo::DBusProxy::new(&bus).await.unwrap().list_names().await.unwrap();
                all.iter().map(ToString::to_string).filter(|n| n.starts_with(NAME)).collect()
            };
            let mut second = None;
            for _ in 0..500 {
                let count = names().await.len();
                if count == 1 && second.is_none() {
                    second = Some(daemon.media());
                } else if count == 2 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut both = names().await;
            both.sort();
            assert_eq!(both, [NAME.to_string(), format!("{NAME}.instance{}", std::process::id())]);
            assert_eq!(property_of(&bus, NAME, "PlaybackStatus").await.as_deref(), Some("Playing"));
        });
    }

    async fn property_of(bus: &Connection, name: &str, property: &str) -> Option<String> {
        let player = zbus::Proxy::new(bus, name.to_string(), PATH, "org.mpris.MediaPlayer2.Player").await.ok()?;
        player.get_property::<String>(property).await.ok()
    }

    async fn position_of(bus: &Connection) -> f64 {
        let player = zbus::Proxy::new(bus, NAME, PATH, "org.mpris.MediaPlayer2.Player").await.unwrap();
        seconds(player.get_property::<i64>("Position").await.unwrap())
    }

    #[test]
    fn only_what_changed_is_news() {
        let send: Sender = Arc::new(|_| {});
        let mut media = Media { system: System::start_on(Builder::address("unix:path=/nowhere/at/all"), send).unwrap(), told: Playing::nothing() };
        let mut news = |status: &Status, volume: f32, repeat: Repeat| {
            media.update(status, volume, repeat);
            std::mem::take(&mut media.system.shared.lock().news)
        };
        let nothing = Change::default();
        assert!(news(&Status::default(), 1.0, Repeat::Off) == nothing);
        assert!(news(&playing(0, 0.0), 1.0, Repeat::Off) == Change { track: true, state: true, ..nothing });
        assert!(news(&playing(0, 0.1), 1.0, Repeat::Off) == nothing, "playing on is not news");
        assert!(news(&playing(0, 30.0), 1.0, Repeat::Off) == Change { position: true, ..nothing });
        assert!(news(&playing(0, 30.0), 0.5, Repeat::One) == Change { volume: true, repeat: true, ..nothing });
        assert!(news(&playing(1, 0.0), 0.5, Repeat::One).track);
        let paused = Status { state: State::Paused, ..playing(1, 0.0) };
        assert!(news(&paused, 0.5, Repeat::One) == Change { state: true, ..nothing });
        let stopped = Status { state: State::Stopped, ..paused.clone() };
        assert!(news(&stopped, 0.5, Repeat::One) == nothing, "stopped with songs waiting can still be played");
    }
}
