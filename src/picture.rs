use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::spectrum::Tap;

const STALE: Duration = Duration::from_millis(200);
const SILENCE_HOLD: f32 = 0.12;
const FADE_OUT: f32 = 2.5;
const FADE_IN: f32 = 0.35;
const MIN_STEP: f32 = 0.028;
const MAX_STEP: f32 = 0.25;
pub const AT_REST: f32 = 0.004;

pub trait Picture {
    fn use_theme(&mut self, _theme: usize) {}
    fn is_active(&self) -> bool;
    fn hold(&mut self, now: Instant);
    fn update(&mut self, tap: &Tap, columns: usize, rows: u16, seed: u64, now: Instant);
    fn paint(&mut self, buf: &mut Buffer, area: Rect);
}

#[derive(Default)]
pub struct Feed {
    last_written: usize,
    quiet_since: Option<Instant>,
}

impl Feed {
    pub fn is_stale(&mut self, written: usize, now: Instant) -> bool {
        if written != self.last_written {
            self.last_written = written;
            self.quiet_since = None;
        } else {
            self.quiet_since.get_or_insert(now);
        }
        written == 0 || self.quiet_since.is_some_and(|since| now.saturating_duration_since(since) >= STALE)
    }

    pub fn is_news(&self, written: usize) -> bool {
        written != self.last_written
    }

    pub fn hold(&mut self) {
        self.quiet_since = None;
    }
}

pub struct Step {
    pub dt: f32,
    pub stale: bool,
}

pub struct Fade {
    last: Option<Instant>,
    feed: Feed,
    quiet_for: f32,
    presence: f32,
}

impl Default for Fade {
    fn default() -> Self {
        Fade { last: None, feed: Feed::default(), quiet_for: SILENCE_HOLD, presence: 0.0 }
    }
}

impl Fade {
    pub fn step(&mut self, tap: &Tap, now: Instant) -> Option<Step> {
        let dt = match self.last.map(|last| now.saturating_duration_since(last).as_secs_f32()) {
            Some(dt) if dt < MIN_STEP => return None,
            Some(dt) => dt.min(MAX_STEP),
            None => 0.0,
        };
        self.last = Some(now);
        Some(Step { dt, stale: self.feed.is_stale(tap.written(), now) })
    }

    pub fn hear(&mut self, quiet: bool, dt: f32) {
        self.quiet_for = if quiet { (self.quiet_for + dt).min(10.0) } else { 0.0 };
        self.presence = if self.is_silent() { (self.presence - dt / FADE_OUT).max(0.0) } else { (self.presence + dt / FADE_IN).min(1.0) };
    }

    pub fn hold(&mut self, now: Instant) {
        self.last = Some(now);
        self.feed.hold();
    }

    pub fn is_silent(&self) -> bool {
        self.quiet_for >= SILENCE_HOLD
    }

    pub fn is_moving(&self) -> bool {
        if self.is_silent() { self.presence > 0.0 } else { self.presence < 1.0 }
    }

    pub fn is_gone(&self) -> bool {
        self.is_silent() && self.presence <= 0.0
    }

    pub fn presence(&self) -> f32 {
        self.presence
    }

    pub fn shows(&self) -> f32 {
        self.presence * self.presence * (3.0 - 2.0 * self.presence)
    }

    #[cfg(test)]
    pub fn full() -> Fade {
        Fade { quiet_for: 0.0, presence: 1.0, ..Fade::default() }
    }
}

pub struct Canvas<'a> {
    buf: &'a mut Buffer,
    area: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(buf: &'a mut Buffer, area: Rect, columns: usize, rows: u16) -> Option<Canvas<'a>> {
        let area = area.intersection(buf.area);
        let fits = !area.is_empty() && area.width as usize == columns && area.height == rows;
        fits.then_some(Canvas { buf, area })
    }

    #[inline]
    pub fn put(&mut self, x: usize, y: usize, glyph: char, fg: Color, bg: Color) {
        let whole = self.buf.area;
        let column = (self.area.x - whole.x) as usize + x;
        let row = (self.area.y - whole.y) as usize + y;
        let cell = &mut self.buf.content[row * whole.width as usize + column];
        cell.reset();
        if glyph != ' ' {
            cell.set_char(glyph);
        }
        cell.fg = fg;
        cell.bg = bg;
    }

    pub fn fill(&mut self, color: Color) {
        for y in 0..self.area.height as usize {
            for x in 0..self.area.width as usize {
                self.put(x, y, ' ', color, color);
            }
        }
    }
}

pub fn step_of(share: f32, steps: usize) -> usize {
    ((share * steps as f32 + 0.5) as usize).min(steps)
}

pub fn sticky(shown: &mut u8, want: usize, top: usize) -> usize {
    let have = *shown as usize;
    let now = if want == 0 || want == top || want.abs_diff(have) >= 2 { want } else { have };
    *shown = now as u8;
    now
}

pub fn braille(dots: u8) -> char {
    char::from_u32(0x2800 + dots as u32).unwrap_or(' ')
}

pub fn hash01(seed: u64, a: u64, b: u64) -> f32 {
    let mut z = seed
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(a.wrapping_mul(0xBF58_476D_1CE4_E5B9))
        .wrapping_add(b.wrapping_mul(0x94D0_49BB_1331_11EB).wrapping_add(0x2545_F491_4F6C_DD1D));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 11) as f64 / (1u64 << 53) as f64) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(tap: &Tap) {
        tap.writer().push(0.5);
    }

    #[test]
    fn a_fade_is_eased_at_both_ends_and_only_ever_rises() {
        let shows = |presence: f32| Fade { presence, ..Fade::default() }.shows();
        assert_eq!((shows(0.0), shows(1.0)), (0.0, 1.0));
        assert!((shows(0.5) - 0.5).abs() < 1e-6);
        assert!(shows(0.05) < 0.01 && shows(0.95) > 0.99);
        let mut last = 0.0;
        for i in 0..=1000 {
            let v = shows(i as f32 / 1000.0);
            assert!(v >= last, "{i}: {v} after {last}");
            last = v;
        }
    }

    #[test]
    fn a_picture_comes_in_quickly_and_goes_out_slowly() {
        let mut fade = Fade::default();
        assert!(fade.is_silent() && fade.is_gone() && !fade.is_moving());
        for _ in 0..11 {
            fade.hear(false, 0.033);
        }
        assert!(fade.presence() == 1.0 && !fade.is_moving() && !fade.is_gone());
        fade.hear(true, 0.033);
        assert!(!fade.is_silent() && fade.presence() == 1.0, "one quiet frame is not silence");
        for _ in 0..4 {
            fade.hear(true, 0.033);
        }
        assert!(fade.is_silent() && fade.is_moving() && !fade.is_gone());
        for _ in 0..77 {
            fade.hear(true, 0.033);
        }
        assert!(fade.is_gone() && !fade.is_moving(), "still {} showing", fade.presence());
    }

    #[test]
    fn a_step_waits_its_turn_and_never_makes_up_for_a_long_gap() {
        let (tap, mut fade, start) = (Tap::new(), Fade::default(), Instant::now());
        assert_eq!(fade.step(&tap, start).map(|s| s.dt), Some(0.0));
        assert!(fade.step(&tap, start + Duration::from_millis(10)).is_none());
        let next = fade.step(&tap, start + Duration::from_millis(40)).unwrap();
        assert!((next.dt - 0.04).abs() < 1e-6);
        assert_eq!(fade.step(&tap, start + Duration::from_secs(9)).map(|s| s.dt), Some(MAX_STEP));
    }

    #[test]
    fn sound_goes_stale_only_once_nothing_new_has_come_for_a_while() {
        let (tap, mut feed, start) = (Tap::new(), Feed::default(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        assert!(feed.is_stale(tap.written(), at(0)), "nothing has ever been played");
        write(&tap);
        assert!(feed.is_news(tap.written()));
        assert!(!feed.is_stale(tap.written(), at(10)) && !feed.is_news(tap.written()));
        assert!(!feed.is_stale(tap.written(), at(20)) && !feed.is_stale(tap.written(), at(219)));
        assert!(feed.is_stale(tap.written(), at(220)));
        feed.hold();
        assert!(!feed.is_stale(tap.written(), at(230)), "a held picture starts counting again");
        write(&tap);
        assert!(!feed.is_stale(tap.written(), at(900)));
    }

    #[test]
    fn a_background_level_holds_until_the_wanted_one_is_two_steps_away() {
        let mut shown = 5u8;
        assert_eq!((sticky(&mut shown, 6, 16), shown), (5, 5));
        assert_eq!((sticky(&mut shown, 4, 16), shown), (5, 5));
        assert_eq!((sticky(&mut shown, 7, 16), shown), (7, 7));
        assert_eq!((sticky(&mut shown, 3, 16), shown), (3, 3));
        assert_eq!((sticky(&mut shown, 0, 16), shown), (0, 0));
        assert_eq!((sticky(&mut shown, 1, 16), shown), (0, 0));
        shown = 15;
        assert_eq!((sticky(&mut shown, 16, 16), shown), (16, 16));
        let mut shown = 8u8;
        for want in [8, 9, 8, 9, 9, 8, 7, 8, 9, 7, 9] {
            assert_eq!(sticky(&mut shown, want, 16), 8);
        }
    }

    #[test]
    fn a_canvas_paints_only_the_area_it_was_made_for() {
        let mut buf = Buffer::empty(Rect::new(2, 1, 10, 6));
        let area = Rect::new(4, 2, 5, 3);
        assert!(Canvas::new(&mut buf, area, 6, 3).is_none() && Canvas::new(&mut buf, area, 5, 2).is_none(), "another size");
        assert!(Canvas::new(&mut buf, Rect::new(30, 30, 5, 3), 5, 3).is_none(), "off the screen");
        let mut canvas = Canvas::new(&mut buf, area, 5, 3).unwrap();
        canvas.fill(Color::Red);
        canvas.put(4, 2, '•', Color::Blue, Color::Green);
        for (x, y) in (2..12).flat_map(|x| (1..7).map(move |y| (x, y))) {
            let cell = &buf[(x, y)];
            let want = match (area.contains((x, y).into()), (x, y) == (8, 4)) {
                (_, true) => ("•", Color::Blue, Color::Green),
                (true, _) => (" ", Color::Red, Color::Red),
                _ => (" ", Color::Reset, Color::Reset),
            };
            assert_eq!((cell.symbol(), cell.fg, cell.bg), want, "{x},{y}");
        }
    }
}
