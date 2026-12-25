//! Draws the dashboard: a grid of coloured characters, of which only the changed ones go to the terminal.

use crate::audio::View;
use crate::cars::CARS;
use crate::fx::{BASS, PLACES};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Attribute, Color, Print, SetAttribute, SetBackgroundColor, SetForegroundColor};
use std::io::Write;

type Rgb = (u8, u8, u8);
const DIAL: Rgb = (11, 13, 16);
const UNLIT: Rgb = (42, 47, 54);
const WHITE: Rgb = (243, 241, 234);
const GREY: Rgb = (169, 175, 182);
const RED: Rgb = (255, 75, 43);
const AMBER: Rgb = (255, 176, 46);
const ACROSS: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
const UPWARD: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
pub const MICS: [&str; 3] = ["Exhaust", "Engine bay", "Cabin"];
pub const MIN: (usize, usize) = (80, 24);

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
}

pub struct Screen { w: usize, h: usize, x0: usize, now: Vec<Cell>, old: Vec<Cell> }

fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let m = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t) as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}
fn thousands(n: i64) -> String {
    if n >= 1000 { format!("{},{:03}", n / 1000, n % 1000) } else { n.to_string() }
}
fn rgb(c: Rgb) -> Color { Color::Rgb { r: c.0, g: c.1, b: c.2 } }
fn clip(s: &str, w: usize) -> String { s.chars().take(w).collect() }
fn wrap(s: &str, w: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in s.split(' ') {
        let l = lines.last_mut().unwrap();
        if l.is_empty() {
            l.push_str(word);
        } else if l.chars().count() + 1 + word.chars().count() > w {
            lines.push(word.into());
        } else {
            l.push(' ');
            l.push_str(word);
        }
    }
    lines
}

impl Screen {
    pub fn new() -> Self { Screen { w: 0, h: 0, x0: 0, now: vec![], old: vec![] } }

    /// Writes text and returns the column after it.
    fn put(&mut self, x: usize, y: usize, s: &str, fg: Rgb, bg: Rgb, bold: bool) -> usize {
        let mut col = x;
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

    pub fn draw(&mut self, cols: usize, rows: usize, v: &View, s: &Settings, blink: bool) {
        let e = &CARS[s.car];
        let (paint, ink) = (e.paint, e.ink);
        if (cols, rows) != (self.w, self.h) {
            (self.w, self.h) = (cols, rows);
            self.old.clear();
        }
        self.now = vec![Cell { c: ' ', fg: ink, bg: paint, bold: false }; cols * rows];
        self.x0 = 0;
        if cols < MIN.0 || rows < MIN.1 {
            self.put(1, 0, "Make this window bigger", ink, paint, true);
            self.put(1, 1, &format!("Needs {} x {}, now {cols} x {rows}", MIN.0, MIN.1), ink, paint, false);
            return;
        }
        let w = (cols - 4).min(116);
        self.x0 = (cols - w) / 2;
        let st = &v.st;
        let (soft, dim) = (mix(paint, ink, 0.14), mix(paint, ink, 0.82));

        // Title and cars
        self.put(0, 0, "BMW ENGINE REVS", ink, paint, true);
        let tag = e.src;
        self.put(w - tag.len(), 0, tag, dim, paint, false);
        let cw = w / 4;
        for (i, c) in CARS.iter().enumerate() {
            let (x, y, on) = (i % 4 * cw, 1 + i / 4, i == s.car);
            let (fg, bg) = if on { (paint, ink) } else { (ink, soft) };
            self.put(x, y, &" ".repeat(cw - 1), fg, bg, false);
            let n = self.put(x + 1, y, c.car, fg, bg, true);
            if n + 1 + c.code.len() < x + cw {
                self.put(n + 1, y, c.code, if on { fg } else { dim }, bg, false);
            }
        }

        // The selected car
        let n = self.put(0, 5, e.car, ink, paint, true) + 2;
        self.put(n, 5, &clip(&format!("{}. {}", e.spec, e.paint_name), w - n), ink, paint, false);
        for (i, l) in wrap(e.about, w).iter().take(2).enumerate() {
            self.put(0, 6 + i, l, dim, paint, false);
        }

        // Instrument panel
        for y in 8..15 {
            self.put(0, y, &" ".repeat(w), DIAL, DIAL, false);
        }
        let max = ((e.red + 400.0) / 1000.0).ceil() * 1000.0;
        let (bx, bw) = (2, w - 4);
        let at = |r: f64| bx + ((r / max * bw as f64) as usize).min(bw - 1);
        // Warm-up lights: amber until the oil is hot, like the E46 M3 cluster. All flash at the redline.
        let warm = e.red * (0.58 + 0.42 * ((st.oil - 20.0) / 65.0).clamp(0.0, 1.0));
        let hot = st.run && st.rpm > e.red - 250.0;
        let mut r = (e.red * 0.55 / 500.0).ceil() * 500.0;
        let step = if max > 12000.0 { 2 } else { 1 };
        while r < max {
            let past = r >= e.red;
            let lit = st.run && if hot { blink } else { r >= warm || past };
            self.dot(at(r), 8, '●', if !lit { UNLIT } else if past { RED } else { AMBER }, DIAL);
            r += 500.0 * step as f64;
        }
        for k in (0..=(max / 1000.0) as usize).step_by(step) {
            let r = k as f64 * 1000.0;
            self.put(at(r).min(bx + bw - k.to_string().len()), 9, &k.to_string(), if r >= e.red { RED } else { WHITE }, DIAL, true);
        }
        let n = (st.rpm / max * bw as f64 * 8.0).round() as usize;
        for i in 0..bw {
            let r = i as f64 / bw as f64 * max;
            let on = if r >= e.red { RED } else if r >= e.red * 0.88 { AMBER } else { WHITE };
            let off = if r >= e.red { (74, 28, 22) } else { UNLIT };
            for y in 10..12 {
                self.dot(bx + i, y, ACROSS[n.saturating_sub(i * 8).min(8)], on, off);
            }
        }
        let gear = if st.gear == 0 { " N ".to_string() } else { format!(" {} ", st.gear) };
        let x = self.put(2, 13, &gear, DIAL, WHITE, true) + 2;
        let x = self.put(x, 13, &format!("{:>6} rpm", thousands((st.rpm / 10.0).round() as i64 * 10)), WHITE, DIAL, true) + 3;
        let x = self.put(x, 13, &format!("{:>3.0} km/h", st.kmh), WHITE, DIAL, true) + 3;
        let (t, c) = if st.cut {
            (" REV LIMITER ", RED)
        } else if st.tc {
            (" TRACTION CONTROL ", AMBER)
        } else if st.gear > 0 && st.rpm > e.red * 0.93 {
            (" CHANGE UP ", AMBER)
        } else {
            ("", DIAL)
        };
        self.put(x, 13, t, DIAL, c, true);
        self.put(2, 14, &format!("{:>3.0} kW   {:>4.0} Nm   manifold {:.2} bar   oil {:.0} °C", st.kw.max(0.0), st.net, st.map, st.oil), GREY, DIAL, false);

        // Pedals
        let pw = w / 3;
        for (i, (name, val)) in [("Gas", st.thr), ("Brake", st.brake), ("Clutch", s.clutch)].into_iter().enumerate() {
            let len = pw - 9;
            self.put(i * pw, 16, name, ink, paint, true);
            let n = (val.clamp(0.0, 1.0) * len as f64 * 8.0).round() as usize;
            for k in 0..len {
                self.dot(i * pw + 7 + k, 16, ACROSS[n.saturating_sub(k * 8).min(8)], ink, mix(paint, ink, 0.2));
            }
        }

        // One full engine cycle: the cylinders firing, and the sound they make
        let foot = rows - 5;
        let wave = (foot - 18 - (rows > 24) as usize).clamp(1, 7);
        self.put(0, 17, "Firing", ink, paint, true);
        self.put(0, 18, "Sound", ink, paint, true);
        let ww = w - 9;
        for (k, d) in e.fire.iter().enumerate() {
            let since = (st.phase - d).rem_euclid(720.0);
            let b = if st.rpm > 50.0 { (-since / 110.0).exp() } else { 0.0 };
            let x = 7 + (d / 720.0 * ww as f64) as usize;
            self.put(x, 17, &format!("{:^3}", e.order[k]), if b > 0.45 { paint } else { ink }, mix(soft, ink, b), true);
        }
        let top = v.trace.iter().fold(0.1f32, |a, b| a.max(b.abs()));
        for i in 0..ww {
            let t = (v.trace[i * 360 / ww] / top + 1.0) * 0.5;
            let n = if st.rpm < 1.0 { 1 } else { (t * (wave * 8) as f32).round().max(1.0) as usize };
            for r in 0..wave {
                self.dot(7 + i, 18 + r, UPWARD[n.saturating_sub((wave - 1 - r) * 8).min(8)], ink, paint);
            }
        }

        // Settings, message, keys
        let on = |b: bool| if b { "on" } else { "off" }.to_string();
        let mut x = 0;
        let wide = w >= 92;
        for (k, name, val) in [
            ("G", "Auto", on(s.auto)), ("T", "Traction", on(s.tc)), ("B", "Bass", BASS[s.bass].into()),
            ("C", "Mic", MICS[s.mic].into()), ("P", "Place", PLACES[s.place].into()), ("+-", "", format!("{}%", s.volume)),
        ] {
            let (key, text) = if wide { (format!(" {k} "), format!(" {name} {val}  ")) } else { (k.to_string(), format!(" {name} {val} ").replace("Traction", "Trac")) };
            x = self.put(x, foot, &key, paint, ink, true);
            x = self.put(x, foot, &text.replace("  ", " "), ink, paint, false);
        }
        let msg = if !s.note.is_empty() {
            s.note.clone()
        } else if let Some(t) = s.recording {
            format!("Recording {}:{:02}. Press R to stop and save.", t / 60, t % 60)
        } else if st.crank {
            "Cranking".into()
        } else if !st.run {
            "Press E to start, then hold W. Or press A and watch it drive.".into()
        } else if s.demo {
            "Driving for you. Press any pedal to take over.".into()
        } else if st.gear > 0 {
            "Engine running".into()
        } else if s.auto {
            "Hold W to pull away.".into()
        } else {
            "Neutral. Hold W to rev, or press X for first gear.".into()
        };
        self.put(0, foot + 1, &clip(&msg, w), ink, paint, true);
        self.put(0, foot + 3, "W ↑ gas   S ↓ brake   V clutch   Space blip   1-9 hold gas   0 let go", dim, paint, false);
        self.put(0, foot + 4, "X/Z gear up/down   ← → car   E start/stop   A demo   R record   Q quit", dim, paint, false);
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
                let s = Settings { car, auto: false, tc: true, demo: false, mic: 1, place: 0, bass: 2, volume: 100, recording: None, clutch: 0.0, note: String::new() };
                let mut screen = Screen::new();
                screen.draw(c, r, &v, &s, true);
                let t = screen.text();
                assert_eq!(t.contains("100%"), c >= 80, "settings row is cut off at {c} columns:\n{t}");
                assert_eq!(t.contains("Q quit"), c >= 80);
                if car == 11 && c == 80 { println!("{t}"); }
            }
        }
    }
}
