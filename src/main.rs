mod albums;
mod app;
mod audio;
mod bands;
mod bokeh;
mod club_lights;
mod decode;
mod eq;
mod fingerprint;
mod fsx;
mod galaxy;
mod library;
mod lines;
mod lock;
mod m3u;
mod marks;
mod mediakeys;
mod night_sky;
mod order;
mod picture;
mod playlists;
mod queue;
mod reveal;
mod ring;
#[rustfmt::skip]
mod scope_tui;
mod scopes;
mod scroll;
mod search;
mod settings;
mod slider;
mod spectrum;
mod synthwave;
mod theme;
mod trace;
mod ui;
mod visuals;
mod viz;
mod wav_info;

use std::ffi::OsStr;
use std::io::{self, Write, stdout};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::cursor::Show;
use crossterm::event::{self, DisableFocusChange, DisableMouseCapture, EnableFocusChange, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::style::Print;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::mediakeys::MediaEvent;

const FRAME_BUFFER: usize = 64 * 1024;

const MIN_REDRAW: Duration = Duration::from_millis(16);

const MOST_EVENTS: usize = 256;

#[cfg(unix)]
const LAST_SAVES: Duration = Duration::from_secs(1);

const IDLE_FRAME: &[u8] = b"\x1b[39m\x1b[49m\x1b[59m\x1b[0m\x1b[?25l";

struct FrameOut {
    frame: Vec<u8>,
    out: io::Stdout,
}

impl Write for FrameOut {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.frame.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.frame.is_empty() && self.frame != IDLE_FRAME {
            let mut out = self.out.lock();
            out.write_all(&self.frame)?;
            out.flush()?;
        }
        self.frame.clear();
        Ok(())
    }
}

fn restore_terminal() {
    let _ = execute!(stdout(), Print("\x1b[23;0t\x1b]22;default\x1b\\"));
    let _ = disable_raw_mode();
    let _ = execute!(stdout(), DisableFocusChange, DisableMouseCapture, LeaveAlternateScreen, Show);
}

struct Screen;

impl Screen {
    fn take() -> io::Result<Screen> {
        enable_raw_mode()?;
        let screen = Screen;
        execute!(stdout(), Print("\x1b[22;0t"), EnterAlternateScreen, EnableMouseCapture, EnableFocusChange, SetTitle("Urchin"))?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            restore_terminal();
        }
    }
}

fn main() -> anyhow::Result<()> {
    let arg = std::env::args_os().nth(1);
    let text = arg.as_deref().and_then(OsStr::to_str);
    if matches!(text, Some("-h" | "--help")) {
        return Ok(writeln!(stdout(), "usage: urchin [FOLDER]\n\nOpens Urchin Player at FOLDER (default: your music folder).")?);
    }
    if matches!(text, Some("-V" | "--version")) {
        return Ok(writeln!(stdout(), "Urchin Player {}", env!("CARGO_PKG_VERSION"))?);
    }
    let start = arg.as_ref().map(|a| {
        let p = text.map_or_else(|| PathBuf::from(a), |t| PathBuf::from(fsx::expand_tilde(t)));
        std::fs::canonicalize(&p).unwrap_or(p)
    });

    let main_id = std::thread::current().id();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        if thread.id() == main_id {
            restore_terminal();
            default_hook(info);
        } else {
            trace::tlog!("panic on thread {}: {info}", thread.name().unwrap_or("?"));
        }
    }));

    trace::init();
    let mut app = app::App::new(start);
    let (tx, incoming) = mpsc::channel();
    let media = tx.clone();
    app.enable_media_controls(move |event| {
        let _ = media.send(Incoming::Media(event));
    });
    app.restore_queue();
    app.restore_order();
    app.use_tag_cache();
    app.follow_moved_files();

    let screen = Screen::take()?;
    let out = FrameOut { frame: Vec::with_capacity(FRAME_BUFFER), out: stdout() };
    let mut terminal = Terminal::new(CrosstermBackend::new(out))?;
    terminal.hide_cursor()?;

    #[cfg(unix)]
    watch_signals(app.engine.muter(), tx.clone());
    input_thread(tx);
    let result = run(&mut terminal, &mut app, &incoming);
    trace::tlog!("quit: main loop ended ({})", if result.is_ok() { "normal" } else { "terminal error" });
    let _ = terminal.backend_mut().flush();

    app.engine.stop_now();
    app.save_on_exit();
    drop(screen);
    result
}

#[cfg(unix)]
fn watch_signals(muter: audio::Muter, tx: mpsc::Sender<Incoming>) {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGHUP, SIGTERM, SIGINT]) else { return };
    let _ = std::thread::Builder::new().name("urchin-signals".into()).spawn(move || {
        if signals.forever().next().is_some() {
            muter.mute();
            let _ = tx.send(Incoming::Quit("signal (tab closed, or asked to stop)"));
            std::thread::sleep(LAST_SAVES);
            muter.save_eq();
            std::process::exit(0);
        }
    });
}

#[cfg(unix)]
fn terminal_watch() -> impl Fn() -> bool {
    use std::io::IsTerminal;
    use std::os::unix::process::parent_id;
    let parent = parent_id();
    move || parent_id() != parent || !io::stdin().is_terminal()
}

#[cfg(not(unix))]
fn terminal_watch() -> impl Fn() -> bool {
    || false
}

enum Incoming {
    Terminal(Event),
    Media(MediaEvent),
    Quit(&'static str),
}

fn input_thread(tx: mpsc::Sender<Incoming>) {
    std::thread::Builder::new()
        .name("urchin-input".into())
        .spawn(move || {
            while let Ok(ev) = event::read() {
                if tx.send(Incoming::Terminal(ev)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Incoming::Quit("terminal closed"));
        })
        .expect("input thread");
}

fn run(terminal: &mut Terminal<CrosstermBackend<FrameOut>>, app: &mut app::App, incoming: &mpsc::Receiver<Incoming>) -> anyhow::Result<()> {
    let terminal_gone = terminal_watch();
    let mut pointer = "default";
    loop {
        if terminal_gone() {
            trace::tlog!("quit: terminal gone");
            app.engine.stop_now();
            return Ok(());
        }
        app.tick();
        let drawn = Instant::now();
        terminal.draw(|f| ui::draw(f, app))?;
        if !app.osc_out.is_empty() {
            let out = terminal.backend_mut();
            for s in app.osc_out.drain(..) {
                let _ = write!(out, "{s}");
            }
            let _ = out.flush();
        }
        let shape = app.pointer_shape();
        if shape != pointer {
            pointer = shape;
            let out = terminal.backend_mut();
            let _ = write!(out, "\x1b]22;{shape}\x1b\\");
            let _ = out.flush();
        }
        let mut wait = app.frame_interval();
        for _ in 0..MOST_EVENTS {
            match incoming.recv_timeout(wait) {
                Ok(Incoming::Terminal(Event::Key(k))) if k.kind != KeyEventKind::Release => app.on_key(k),
                Ok(Incoming::Terminal(Event::Mouse(m))) => app.on_mouse(m),
                Ok(Incoming::Terminal(Event::FocusGained)) => app.on_focus(),
                Ok(Incoming::Terminal(Event::FocusLost)) => app.on_focus_lost(),
                Ok(Incoming::Terminal(_)) => {}
                Ok(Incoming::Media(event)) => app.on_media(event),
                Err(_) => break,
                Ok(Incoming::Quit(why)) => {
                    trace::tlog!("quit: {why}");
                    app.engine.stop_now();
                    return Ok(());
                }
            }
            if app.quit {
                return Ok(());
            }
            wait = MIN_REDRAW.saturating_sub(drawn.elapsed());
        }
    }
}

#[cfg(test)]
mod tests;
