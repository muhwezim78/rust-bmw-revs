//! Draws the dashboard: a grid of coloured characters, of which only the changed ones go to the terminal.

use crate::audio::View;
use crate::cars::CARS;
use crate::fx::{BASS, PLACES};
use crate::sim::MODES;
use crate::voice::{State, View as VoiceView};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Attribute, Color, Print, SetAttribute, SetBackgroundColor, SetForegroundColor};
use std::io::Write;

type Rgb = (u8, u8, u8);
const BG: Rgb = (12, 14, 18);
const TEXT: Rgb = (232, 234, 237);
const DIM: Rgb = (126, 132, 140);
const FAINT: Rgb = (44, 49, 56);
const CAP: Rgb = (36, 41, 48);
const GREEN: Rgb = (92, 214, 140);
const AMBER: Rgb = (255, 176, 46);
const RED: Rgb = (255, 75, 43);
const RED_ZONE: Rgb = (72, 30, 26);
const BLUE: Rgb = (90, 170, 255);
const ACROSS: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
const UPWARD: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
pub const MICS: [&str; 3] = ["Exhaust", "Engine bay", "Cabin"];
pub const MIN: (usize, usize) = (80, 24);
/// The keys drawn as keycaps along the bottom, in the order of `Settings::keys`.
pub const CAPS: [(&str, &str); 6] = [("W", "gas"), ("S", "brake"), ("Z", "gear down"), ("X", "gear up"), ("←", "car"), ("→", "car")];

#[derive(Clone, Copy, PartialEq)]
struct Cell { c: char, fg: Rgb, bg: Rgb, bold: bool }

pub struct Settings {
    pub car: usize,
    pub auto: bool,
    pub tc: bool,
    pub demo: bool,
    pub mic: usize,
    pub place: usize,
    pub bass: usize,
    pub volume: i32,
    /// Seconds recorded so far.
    pub recording: Option<u64>,
    pub clutch: f64,
    pub note: String,
    /// Which of the `CAPS` keys are down right now.
    pub keys: [bool; 6],
    /// Drive mode, an index into `MODES`.
    pub mode: usize,
    /// What the car is doing by itself (cruise, launch...), if anything.
    pub task: String,
    pub voice: Option<VoiceView>,
    /// Words being typed to the car after pressing /.
    pub typing: Option<String>,
    /// Your best 0-100 km/h in this car, in seconds.
    pub best: Option<f64>,
}

pub struct Screen { w: usize, h: usize, x0: usize, y0: usize, now: Vec<Cell>, old: Vec<Cell> }

fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let m = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t.clamp(0.0, 1.0)) as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}
fn thousands(n: i64) -> String {
    if n >= 1000 { format!("{},{:03}", n / 1000, n % 1000) } else { n.to_string() }
}
fn rgb(c: Rgb) -> Color { Color::Rgb { r: c.0, g: c.1, b: c.2 } }
fn clip(s: &str, w: usize) -> String { s.chars().take(w).collect() }
fn len(s: &str) -> usize { s.chars().count() }

impl Screen {
    pub fn new() -> Self { Screen { w: 0, h: 0, x0: 0, y0: 0, now: vec![], old: vec![] } }

    /// Writes text and returns the column after it.
    fn put(&mut self, x: usize, y: usize, s: &str, fg: Rgb, bg: Rgb, bold: bool) -> usize {
        let mut col = x;
        let y = y + self.y0;
        for c in s.chars() {
            if col + self.x0 < self.w && y < self.h {
                self.now[y * self.w + col + self.x0] = Cell { c, fg, bg, bold };
            }
            col += 1;
        }
        col
    }
    fn dot(&mut self, x: usize, y: usize, c: char, fg: Rgb, bg: Rgb) {
        self.put(x, y, c.encode_utf8(&mut [0; 4]), fg, bg, false);
    }
    /// A bar filled to `val` (0 to 1) with eighth-cell precision.
    fn bar(&mut self, x: usize, y: usize, w: usize, val: f64, fg: Rgb) {
        let n = (val.clamp(0.0, 1.0) * w as f64 * 8.0).round() as usize;
        for k in 0..w {
            self.dot(x + k, y, ACROSS[n.saturating_sub(k * 8).min(8)], fg, FAINT);
        }
    }
    /// Lays out pairs left to right, wrapping at `w`: a bold key and its dim meaning, or with `label`
    /// a dim label and its bright value. Returns the number of lines used.
    fn flow(&mut self, y: usize, w: usize, items: &[(String, String)], label: bool, gap: usize) -> usize {
        let (mut x, mut line) = (0, 0);
        for (a, b) in items {
            let wide = len(a) + 1 + len(b);
            if x > 0 && x + gap + wide > w {
                (x, line) = (0, line + 1);
            } else if x > 0 {
                x += gap;
            }
            let (ac, bc) = if label { (DIM, TEXT) } else { (TEXT, DIM) };
            x = self.put(x, y + line, a, ac, BG, !label) + 1;
            x = self.put(x, y + line, b, bc, BG, false);
        }
        line + 1
    }
    /// A short label with a coloured background, like a warning light.
    fn badge(&mut self, x: usize, y: usize, s: &str, c: Rgb) -> usize {
        self.put(x, y, &format!(" {s} "), BG, c, true)
    }

    pub fn draw(&mut self, cols: usize, rows: usize, v: &View, s: &Settings, blink: bool) {
        let e = &CARS[s.car];
        if (cols, rows) != (self.w, self.h) {
            (self.w, self.h) = (cols, rows);
            self.old.clear();
        }
        self.now = vec![Cell { c: ' ', fg: TEXT, bg: BG, bold: false }; cols * rows];
        (self.x0, self.y0) = (0, 0);
        if cols < MIN.0 || rows < MIN.1 {
            self.put(1, 0, "Make this window bigger", TEXT, BG, true);
            self.put(1, 1, &format!("Needs {} x {}, now {cols} x {rows}", MIN.0, MIN.1), DIM, BG, false);
            return;
        }
        let w = (cols - 4).min(116);
        self.x0 = (cols - w) / 2;
        self.y0 = ((rows - MIN.1) / 2).min(3);
        let st = &v.st;

        // Title
        let x = self.put(0, 0, "BMW ENGINE REVS", TEXT, BG, true);
        self.put(x + 3, 0, "simulated live, no samples", DIM, BG, false);
        if w > 44 + len(e.src) {
            self.put(w - len(e.src), 0, e.src, DIM, BG, false);
        }
        self.put(0, 1, &"─".repeat(w), FAINT, BG, false);

        // Cars: two numbered columns, the chosen one lit in its own paint
        let cw = (w - 4) / 2;
        let half = CARS.len().div_ceil(2);
        for (i, c) in CARS.iter().enumerate() {
            let (x, y, on) = ((i / half) * (cw + 4), 2 + i % half, i == s.car);
            let (fg, bg, num) = if on { (e.ink, e.paint, e.ink) } else { (TEXT, BG, DIM) };
            self.put(x, y, &" ".repeat(cw), fg, bg, false);
            self.put(x, y, &format!("{:>3}", i + 1), num, bg, on);
            self.put(x + 5, y, c.car, fg, bg, true);
            self.put(x + cw - 1 - len(c.code), y, c.code, if on { fg } else { DIM }, bg, false);
        }

        // The chosen car
        let y = 3 + half;
        let x = self.put(0, y, "■", e.paint, BG, false) + 1;
        let x = self.put(x, y, e.car, TEXT, BG, true) + 2;
        let x = self.put(x, y, &clip(e.spec, w.saturating_sub(x)), DIM, BG, false);
        if x + 5 + len(e.paint_name) <= w {
            self.put(x + 2, y, &format!("·  {}", e.paint_name), DIM, BG, false);
        }
        self.put(2, y + 1, &clip(e.about, w - 2), DIM, BG, false);

        // One engine cycle: each cylinder lights as it fires, and a trace of the sound it makes
        let y = y + 2;
        let bx = 12;
        self.put(4, y, "firing", DIM, BG, false);
        for (k, d) in e.fire.iter().enumerate() {
            let since = (st.phase - d).rem_euclid(720.0);
            let b = if st.run && st.rpm > 50.0 { (-since / 110.0).exp() } else { 0.0 };
            let fg = if b > 0.45 { BG } else { DIM };
            self.put(bx + k * 4, y, &format!("{:^3}", e.order[k]), fg, mix(FAINT, GREEN, b), true);
        }
        let sx = bx + e.fire.len() * 4 + 3;
        if sx + 14 <= w {
            let sw = w - sx - 6;
            self.put(sx, y, "sound", DIM, BG, false);
            let top = v.trace.iter().fold(0.1f32, |a, b| a.max(b.abs()));
            for i in 0..sw {
                let t = (v.trace[i * v.trace.len() / sw] / top + 1.0) * 0.5;
                let n = if st.rpm < 1.0 { 1 } else { (t * 8.0).round().clamp(1.0, 8.0) as usize };
                self.dot(sx + 6 + i, y, UPWARD[n], if st.run { GREEN } else { FAINT }, BG);
            }
        }

        // Rev bar with a scale under it: amber near the redline, red past it, flashing on the limiter
        let y = y + 1;
        let max = ((e.red + 400.0) / 1000.0).ceil() * 1000.0;
        let bw = w - bx;
        let hot = st.run && st.rpm > e.red - 250.0;
        let fill = if hot && blink { RED } else if st.rpm >= e.red * 0.88 { AMBER } else { GREEN };
        self.put(0, y, &format!("{:>6}", thousands((st.rpm / 10.0).round() as i64 * 10)), TEXT, BG, true);
        self.put(7, y, "rpm", DIM, BG, false);
        let n = (st.rpm / max * bw as f64 * 8.0).round() as usize;
        for i in 0..bw {
            let past = i as f64 / bw as f64 * max >= e.red;
            self.dot(bx + i, y, ACROSS[n.saturating_sub(i * 8).min(8)], fill, if past { RED_ZONE } else { FAINT });
        }
        let step = if max > 12000.0 { 2 } else { 1 };
        for k in (0..(max / 1000.0) as usize).step_by(step) {
            let r = k as f64 * 1000.0;
            let at = bx + (r / max * bw as f64) as usize;
            self.put(at, y + 1, &k.to_string(), if r >= e.red { RED } else { DIM }, BG, false);
        }
        self.put(bx + bw - 4, y + 1, "×1000", DIM, BG, false);

        // Pedals
        let y = y + 2;
        let pw = w / 3;
        for (i, (name, val)) in [("gas", st.thr), ("brake", st.brake), ("clutch", s.clutch)].into_iter().enumerate() {
            let x = self.put(i * pw, y, name, DIM, BG, false) + 1;
            self.bar(x.max(i * pw + 7), y, pw - 9, val, GREEN);
        }

        // Gear and numbers
        let y = y + 1;
        let gear = if st.gear == 0 { "N".to_string() } else { st.gear.to_string() };
        let x = self.put(0, y, "gear", DIM, BG, false) + 1;
        let x = self.put(x, y, &format!(" {gear} "), BG, TEXT, true) + 3;
        let nums = [
            (format!("{:.0}", st.kmh), "km/h"),
            (format!("{:.0}", st.kw.max(0.0)), "kW"),
            (format!("{:.0}", st.net), "Nm"),
            (format!("{:.2}", st.map), "bar"),
            (format!("{:.0}", st.oil), "°C oil"),
        ];
        let mut x = x;
        for (a, b) in nums {
            x = self.put(x, y, &a, TEXT, BG, true) + 1;
            x = self.put(x, y, &b, DIM, BG, false) + 3;
        }

        // Settings
        let on = |b: bool| if b { "on" } else { "off" }.to_string();
        let mut set = vec![
            ("mode".to_string(), MODES[s.mode].name.to_string()),
            ("gearbox".to_string(), if s.auto { "automatic" } else { "manual" }.to_string()),
            ("traction".into(), on(s.tc)),
            ("mic".into(), MICS[s.mic].into()),
            ("place".into(), PLACES[s.place].into()),
            ("bass".into(), BASS[s.bass].into()),
            ("volume".into(), format!("{}%", s.volume)),
        ];
        if let Some(b) = s.best { set.push(("best 0-100".into(), format!("{b:.1} s"))); }
        let y = y + 1 + self.flow(y + 1, w, &set, true, 3);

        // Status line and warning lights
        let (dot, msg) = if !s.note.is_empty() {
            (AMBER, s.note.clone())
        } else if st.crank {
            (AMBER, "cranking".into())
        } else if !st.run {
            (DIM, "engine off. Press E to start, or A to watch it drive.".into())
        } else if s.demo {
            (GREEN, "driving for you. Press any pedal to take over.".into())
        } else if st.gear == 0 && !s.auto {
            (GREEN, "engine running. Neutral: hold W to rev, X for first gear.".into())
        } else {
            (GREEN, "engine running".into())
        };
        let x = self.put(0, y, "●", dot, BG, false) + 1;
        let mut x = self.put(x, y, &clip(&msg, w - 24), if dot == DIM { DIM } else { dot }, BG, false) + 3;
        if let Some(t) = s.recording {
            x = self.badge(x, y, &format!("● REC {}:{:02}", t / 60, t % 60), if blink { RED } else { (200, 60, 40) }) + 1;
        }
        if !s.task.is_empty() {
            x = self.badge(x, y, &s.task.to_uppercase(), BLUE) + 1;
        }
        if st.cut {
            self.badge(x, y, "REV LIMITER", RED);
        } else if st.tc {
            self.badge(x, y, "TRACTION", AMBER);
        } else if st.gear > 0 && st.rpm > e.red * 0.93 {
            self.badge(x, y, "CHANGE UP", AMBER);
        }

        // Keys: the ones not on a keycap, then the keycaps, lit while held
        let help: Vec<(String, String)> = [
            ("V", "clutch"), ("Space", "blip"), ("0-9", "hold gas"), ("E", "ignition"), ("A", "auto-drive"),
            ("G", "gearbox"), ("T", "traction"), ("C", "mic"), ("P", "place"), ("B", "bass"),
            ("R", "record"), ("M", "mode"), ("Tab", "talk"), ("/", "type"), ("+/-", "volume"), ("Q", "quit"),
        ].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let foot = MIN.1 - 1;
        if let Some(t) = &s.typing {
            let x = self.put(0, y + 1, " TYPE ", BG, AMBER, true) + 1;
            let shown = if len(t) + 1 > w - x - 30 { t.chars().skip(len(t) + 31 - (w - x)).collect() } else { t.clone() };
            let x = self.put(x, y + 1, &shown, TEXT, BG, false);
            self.put(x, y + 1, if blink { "█" } else { " " }, TEXT, BG, false);
            self.put(w - 26, y + 1, "Enter to send, Esc to stop", DIM, BG, false);
        } else if let Some(vv) = &s.voice {
            self.voice_line(y + 1, w, vv, blink);
        }
        self.flow(foot - 3, w, &help, false, 3);
        let mut x = 0;
        for (i, (k, name)) in CAPS.iter().enumerate() {
            let (fg, bg) = if s.keys[i] { (BG, GREEN) } else { (TEXT, CAP) };
            x = self.put(x, foot, &format!(" {k} "), fg, bg, true) + 1;
            x = self.put(x, foot, name, if s.keys[i] { GREEN } else { DIM }, BG, false) + 3;
        }
    }

    /// The assistant: what it is doing, what it heard and what it said.
    fn voice_line(&mut self, y: usize, w: usize, v: &VoiceView, blink: bool) {
        let (label, c) = match v.state {
            State::Off => ("VOICE OFF", FAINT),
            State::Starting => ("VOICE", DIM),
            State::Idle if !v.mic => ("TYPE /", CAP),
            State::Idle => ("HEY BMW", CAP),
            State::Listening => ("LISTENING", if blink || v.follow { GREEN } else { (60, 150, 100) }),
            State::Hearing => ("HEARING", GREEN),
            State::Thinking => ("THINKING", AMBER),
            State::Speaking => ("SPEAKING", BLUE),
        };
        let fg = if matches!(v.state, State::Idle | State::Off | State::Starting) { TEXT } else { BG };
        let mut x = self.put(0, y, &format!(" {label} "), fg, c, true) + 1;
        if matches!(v.state, State::Hearing | State::Listening) {
            self.bar(x, y, 6, v.level as f64, GREEN);
            x += 7;
        }
        let right = if v.note.is_empty() { String::new() } else { clip(&v.note, (w.saturating_sub(x) / 3).max(12)) };
        let room = w.saturating_sub(x + len(&right) + 2);
        let talk = if v.heard.is_empty() && v.said.is_empty() {
            if v.mic { "say \"Hey BMW\" or press Tab, then talk. / to type".to_string() } else { "press / to type to the car".to_string() }
        } else {
            let mut t = String::new();
            if !v.heard.is_empty() { t += &format!("you: {}", v.heard); }
            if !v.said.is_empty() { if !t.is_empty() { t += "  ·  "; } t += &format!("car: {}", v.said); }
            t
        };
        // Show the end of long text: the newest words matter most.
        let n = len(&talk);
        let shown: String = if n > room { "…".to_string() + &talk.chars().skip(n + 1 - room.max(1)).collect::<String>() } else { talk };
        self.put(x, y, &shown, if v.state == State::Idle { DIM } else { TEXT }, BG, false);
        if !right.is_empty() { self.put(w - len(&right), y, &right, DIM, BG, false); }
    }

    /// The picture as plain text, for tests.
    #[cfg(test)]
    fn text(&self) -> String {
        self.now.chunks(self.w).map(|r| r.iter().map(|c| c.c).collect::<String>() + "\n").collect()
    }

    pub fn repaint(&mut self) { self.old.clear(); }

    pub fn flush(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        let full = self.old.len() != self.now.len();
        let mut style: Option<Cell> = None;
        let mut run = String::new();
        for y in 0..self.h {
            let mut next = usize::MAX;
            for x in 0..self.w {
                let i = y * self.w + x;
                let c = self.now[i];
                if !full && self.old[i] == c { continue; }
                let same = style.is_some_and(|s| (s.fg, s.bg, s.bold) == (c.fg, c.bg, c.bold));
                if x != next || !same {
                    if !run.is_empty() {
                        queue!(out, Print(&run))?;
                        run.clear();
                    }
                    if x != next { queue!(out, MoveTo(x as u16, y as u16))?; }
                    if !same {
                        queue!(out, SetAttribute(if c.bold { Attribute::Bold } else { Attribute::NormalIntensity }), SetForegroundColor(rgb(c.fg)), SetBackgroundColor(rgb(c.bg)))?;
                        style = Some(c);
                    }
                }
                run.push(c.c);
                next = x + 1;
            }
            if !run.is_empty() {
                queue!(out, Print(&run))?;
                run.clear();
            }
        }
        std::mem::swap(&mut self.old, &mut self.now);
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_every_car_at_every_size() {
        for car in 0..CARS.len() {
            for (c, r) in [(20, 5), (80, 24), (120, 30), (200, 60)] {
                let mut v = View::default();
                v.st = crate::sim::Status { rpm: 7900.0, run: true, gear: 4, kmh: 199.0, map: 2.39, oil: 92.0, thr: 1.0, kw: 535.0, net: 1000.0, ..v.st };
                let voice = Some(VoiceView { state: State::Speaking, heard: "sport plus and launch control".into(), said: "Sport plus. Launch control ready.".into(), note: "downloading Llama 3.2 3B model 41% of 2.3 GB".into(), ..Default::default() });
                let s = Settings { car, auto: false, tc: true, demo: false, mic: 1, place: 0, bass: 2, volume: 100, recording: Some(12), clutch: 0.0, note: String::new(), keys: [true, false, false, false, false, true], mode: 2, task: "cruise 80 km/h".into(), voice, typing: None, best: Some(3.42) };
                let mut screen = Screen::new();
                screen.draw(c, r, &v, &s, true);
                let t = screen.text();
                assert_eq!(t.contains("100%"), c >= 80, "settings row is cut off at {c} columns:\n{t}");
                assert_eq!(t.contains("Q quit"), c >= 80, "help is cut off at {c} columns:\n{t}");
                assert_eq!(t.contains("→  car"), c >= 80, "keycaps are cut off at {c} columns:\n{t}");
                assert_eq!(t.contains("SPEAKING"), c >= 80, "voice line is missing at {c} columns:\n{t}");
                assert_eq!(t.contains("best 0-100 3.4 s"), c >= 80, "best time is missing at {c} columns:\n{t}");
                if car == 11 && c == 80 { println!("{t}"); }
            }
        }
    }
}
