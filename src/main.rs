mod audio;
mod cars;
mod fx;
mod sim;
mod ui;

use audio::{Audio, Msg};
use cars::CARS;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, style::ResetColor, terminal};
use sim::{Cmd, Sim};
use std::collections::HashSet;
use std::io::{stdout, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const HELP: &str = "BMW Engine Revs: rev and drive twelve BMW-engined cars in the terminal.

  cargo run --release                         start
  cargo run --release -- --car G90            start with a car (E30 E46 E92 E60 G80 G82 G90 McLaren 850CSi M760Li LMR Williams)
  cargo run --release -- --volume 50          start at 50% volume
  cargo run --release -- --render G90 a.wav   save a 34 second drive as a sound file
  cargo run --release -- --check              test the speakers without making noise";

fn main() {
    if let Err(e) = start() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn find(name: &str) -> Result<usize, String> {
    let n = name.to_lowercase();
    CARS.iter()
        .position(|c| c.car.to_lowercase().contains(&n) || c.code.to_lowercase() == n)
        .ok_or(format!("No car called {name}. Try E30, E46, E92, E60, G80, G82, G90, McLaren, 850CSi, M760Li, LMR or Williams."))
}

fn start() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut car, mut volume, mut only_check, mut i) = (1, 80, false, 0);
    while i < args.len() {
        let next = args.get(i + 1).ok_or(format!("{} needs a value\n\n{HELP}", args[i]));
        match args[i].as_str() {
            "--car" => {
                car = find(next?)?;
                i += 1;
            }
            "--volume" => {
                volume = next?.parse::<i32>().map_err(|_| "Volume is a number from 0 to 100")?.clamp(0, 100);
                i += 1;
            }
            "--check" => only_check = true,
            a @ ("--render" | "--render-raw") => {
                let file = args.get(i + 2).ok_or("Give a file name, like drive.wav")?;
                return render(find(next?)?, Path::new(file), a == "--render-raw");
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            a => return Err(format!("Unknown option {a}\n\n{HELP}")),
        }
        i += 1;
    }
    if only_check { return check(car); }
    let audio = audio::open(car)?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        restore();
        hook(p);
    }));
    terminal::enable_raw_mode().map_err(|e| format!("This needs a real terminal window: {e}"))?;
    let done = execute!(stdout(), terminal::EnterAlternateScreen, cursor::Hide, terminal::SetTitle("BMW Engine Revs"))
        .and_then(|_| App::new(audio, car, volume).run());
    restore();
    done.map_err(|e| e.to_string())
}

fn restore() {
    let _ = execute!(stdout(), ResetColor, terminal::LeaveAlternateScreen, cursor::Show);
    let _ = terminal::disable_raw_mode();
}

struct App {
    audio: Audio,
    s: ui::Settings,
    held: HashSet<KeyCode>,
    /// Gas held by a number key.
    hold: f64,
    refused: u32,
    note_until: Instant,
    rec_from: Instant,
    /// When each keycap key was last pressed, so a quick tap still lights it.
    tapped: [Instant; 6],
    quit: bool,
}

impl App {
    fn new(audio: Audio, car: usize, volume: i32) -> Self {
        let s = ui::Settings { car, auto: false, tc: true, demo: false, mic: 0, place: 0, bass: 1, volume, recording: None, clutch: 0.0, note: String::new(), keys: [false; 6] };
        let app = App { audio, s, held: HashSet::new(), hold: 0.0, refused: 0, note_until: Instant::now(), rec_from: Instant::now(), tapped: [Instant::now() - Duration::from_secs(1); 6], quit: false };
        app.send_all();
        app
    }
    fn send(&self, m: Msg) { let _ = self.audio.tx.send(m); }
    fn sim(&self, c: Cmd) { self.send(Msg::Sim(c)); }
    fn send_all(&self) {
        self.send(Msg::Volume(self.gain()));
        self.send(Msg::Place(self.s.place));
        self.send(Msg::Bass(self.s.bass));
        self.sim(Cmd::Mic(self.s.mic));
        self.sim(Cmd::Traction(self.s.tc));
        self.sim(Cmd::Auto(self.s.auto));
    }
    fn gain(&self) -> f64 { (self.s.volume as f64 / 100.0).powf(1.5) }
    fn note(&mut self, t: impl Into<String>, secs: u64) {
        self.s.note = t.into();
        self.note_until = Instant::now() + Duration::from_secs(secs);
    }

    fn pedals(&mut self) {
        let down = |ks: &[KeyCode]| if ks.iter().any(|k| self.held.contains(k)) { 1.0 } else { 0.0 };
        let gas = f64::max(down(&[KeyCode::Char('w'), KeyCode::Up]), self.hold);
        let brake = down(&[KeyCode::Char('s'), KeyCode::Down]);
        let clutch = down(&[KeyCode::Char('v')]);
        self.s.clutch = clutch;
        self.sim(Cmd::Pedals { gas, brake, clutch });
    }
    /// Which keycap a key belongs to.
    fn cap(k: KeyCode) -> Option<usize> {
        use KeyCode::*;
        match k {
            Char('w') | Up => Some(0),
            Char('s') | Down => Some(1),
            Char('z') => Some(2),
            Char('x') => Some(3),
            Left => Some(4),
            Right => Some(5),
            _ => None,
        }
    }
    fn lit(&self) -> [bool; 6] {
        let mut keys = self.tapped.map(|t| t.elapsed() < Duration::from_millis(140));
        for k in &self.held {
            if let Some(i) = Self::cap(*k) { keys[i] = true; }
        }
        keys
    }
    fn take_over(&mut self) {
        if self.s.demo {
            self.s.demo = false;
            self.sim(Cmd::Demo(false));
        }
    }

    fn key(&mut self, k: KeyCode, repeat: bool) {
        use KeyCode::*;
        match k {
            Char('+' | '=' | '-') => {
                self.s.volume = (self.s.volume + if k == Char('-') { -5 } else { 5 }).clamp(0, 100);
                self.send(Msg::Volume(self.gain()));
            }
            _ if repeat => {}
            Char('w') | Up => {
                self.take_over();
                self.hold = 0.0;
                self.sim(Cmd::Start);
                self.pedals();
            }
            Char('s' | 'v') | Down => {
                self.take_over();
                self.pedals();
            }
            Char(c @ '0'..='9') => {
                self.take_over();
                self.hold = (c as u8 - b'0') as f64 / 10.0;
                if self.hold > 0.0 { self.sim(Cmd::Start); }
                self.pedals();
            }
            Char(' ') => {
                self.take_over();
                self.sim(Cmd::Start);
                self.sim(Cmd::Blip);
            }
            Char('x' | 'z') => {
                self.take_over();
                self.sim(Cmd::Shift(if k == Char('x') { 1 } else { -1 }));
            }
            Char('e') => {
                self.s.demo = false;
                self.hold = 0.0;
                self.pedals();
                self.sim(Cmd::Ignition);
            }
            Char('a') => {
                self.s.demo = !self.s.demo;
                self.hold = 0.0;
                self.pedals();
                self.sim(Cmd::Demo(self.s.demo));
            }
            Char('g') => {
                self.s.auto = !self.s.auto;
                self.sim(Cmd::Auto(self.s.auto));
            }
            Char('t') => {
                self.s.tc = !self.s.tc;
                self.sim(Cmd::Traction(self.s.tc));
            }
            Char('b') => {
                self.s.bass = (self.s.bass + 1) % 3;
                self.send(Msg::Bass(self.s.bass));
            }
            Char('c') => {
                self.s.mic = (self.s.mic + 1) % 3;
                self.sim(Cmd::Mic(self.s.mic));
            }
            Char('p') => {
                self.s.place = (self.s.place + 1) % 3;
                self.send(Msg::Place(self.s.place));
            }
            Left | Right => {
                self.s.car = (self.s.car + if k == Left { CARS.len() - 1 } else { 1 }) % CARS.len();
                self.sim(Cmd::Car(self.s.car));
            }
            Char('r') => self.record(),
            Char('q') | Esc => self.quit = true,
            _ => {}
        }
    }

    fn record(&mut self) {
        if self.s.recording.is_none() {
            if let Ok(mut t) = self.audio.take.lock() { t.clear(); }
            self.send(Msg::Record(true));
            self.rec_from = Instant::now();
            self.s.recording = Some(0);
            return;
        }
        self.send(Msg::Record(false));
        self.s.recording = None;
        let samples = self.audio.take.lock().map(|mut t| std::mem::take(&mut *t)).unwrap_or_default();
        let dir = PathBuf::from("recordings");
        let name = CARS[self.s.car].car.replace(' ', "-");
        let path = (1..).map(|n| dir.join(format!("{name}-{n:02}.wav"))).find(|p| !p.exists()).unwrap();
        match std::fs::create_dir_all(&dir).and_then(|_| audio::save_wav(&path, self.audio.rate, &samples)) {
            Ok(()) => self.note(format!("Saved {}", path.display()), 6),
            Err(e) => self.note(format!("Could not save the recording: {e}"), 6),
        }
    }

    fn run(&mut self) -> std::io::Result<()> {
        let mut out = BufWriter::with_capacity(1 << 16, stdout());
        let mut screen = ui::Screen::new();
        let born = Instant::now();
        while !self.quit {
            let due = Instant::now() + Duration::from_millis(25);
            while let Some(left) = due.checked_duration_since(Instant::now()) {
                if !event::poll(left)? { break; }
                match event::read()? {
                    Event::Key(k) => {
                        let code = match k.code {
                            KeyCode::Char(c) => KeyCode::Char(c.to_ascii_lowercase()),
                            c => c,
                        };
                        if k.kind == KeyEventKind::Release {
                            if self.held.remove(&code) { self.pedals(); }
                        } else if k.modifiers.contains(KeyModifiers::CONTROL) {
                            self.quit |= code == KeyCode::Char('c');
                        } else {
                            // Windows sends a held key again and again: only the first one counts.
                            let repeat = !self.held.insert(code);
                            if let Some(i) = Self::cap(code) { self.tapped[i] = Instant::now(); }
                            self.key(code, repeat);
                        }
                    }
                    Event::FocusLost => {
                        self.held.clear();
                        self.pedals();
                    }
                    Event::Resize(..) => screen.repaint(),
                    _ => {}
                }
            }
            if self.audio.lost.load(Ordering::Relaxed) { self.reopen(); }
            if Instant::now() > self.note_until { self.s.note.clear(); }
            if self.s.recording.is_some() {
                let t = self.rec_from.elapsed().as_secs();
                self.s.recording = Some(t);
                if t >= 600 { self.record(); }
            }
            let view = *self.audio.view.lock().unwrap_or_else(|e| e.into_inner());
            if view.st.refused > self.refused { self.note("Too fast for that gear", 2); }
            self.refused = view.st.refused;
            self.s.keys = self.lit();
            let (cols, rows) = terminal::size()?;
            screen.draw(cols as usize, rows as usize, &view, &self.s, born.elapsed().as_millis() / 70 % 2 == 0);
            screen.flush(&mut out)?;
        }
        if self.s.recording.is_some() { self.record(); }
        Ok(())
    }

    /// The speakers went away, for example when headphones are unplugged: use whatever is there now.
    fn reopen(&mut self) {
        match audio::open(self.s.car) {
            Ok(a) => {
                self.audio = a;
                self.s.demo = false;
                self.s.recording = None;
                self.refused = 0;
                self.send_all();
                self.note(format!("Now playing on {}. Press E to start again.", self.audio.device), 5);
            }
            Err(e) => {
                self.note(e, 2);
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Opens the speakers at zero volume, revs the engine and reports what happened.
fn check(car: usize) -> Result<(), String> {
    let a = audio::open(car)?;
    let _ = a.tx.send(Msg::Volume(0.0));
    let _ = a.tx.send(Msg::Sim(Cmd::Start));
    std::thread::sleep(Duration::from_millis(2500));
    let _ = a.tx.send(Msg::Sim(Cmd::Pedals { gas: 1.0, brake: 0.0, clutch: 0.0 }));
    std::thread::sleep(Duration::from_millis(1500));
    let rpm = a.view.lock().map_or(0.0, |v| v.st.rpm);
    if rpm < 3000.0 || a.lost.load(Ordering::Relaxed) {
        return Err(format!("{} opened, but the engine did not run ({rpm:.0} rpm)", a.device));
    }
    println!("OK: {} at {} Hz. The {} revved to {rpm:.0} rpm.", a.device, a.rate, CARS[car].car);
    Ok(())
}

/// Makes a sound file without using the speakers: start, idle, rev, then a run through the gears.
/// `raw` leaves out bass, space and limiter, to compare the engine itself with the web version.
fn render(car: usize, path: &Path, raw: bool) -> Result<(), String> {
    let sr = 48000.0;
    let (mut sim, mut fx) = (Sim::new(sr, car), fx::Fx::new(sr));
    fx.volume = 1.0;
    let p = |gas, brake| Cmd::Pedals { gas, brake, clutch: 0.0 };
    let plan = [(0.2, Cmd::Start), (4.0, p(1.0, 0.0)), (6.5, p(0.0, 0.0)), (10.0, Cmd::Auto(true)), (10.1, p(1.0, 0.0)), (24.0, p(0.0, 0.0)), (25.5, p(0.0, 0.8))];
    let mut plan = plan.into_iter().peekable();
    let mut s = Vec::with_capacity(48000 * 68);
    for i in 0..48000 * 34 {
        if i % 480 == 0 {
            while let Some((_, c)) = plan.next_if(|c| c.0 <= i as f64 / sr) { sim.command(c); }
        }
        let dry = sim.next();
        let (l, r) = if raw { (dry.0 as f32, dry.1 as f32) } else { fx.run(dry, sim.rpm(), sim.phase(), sim.load()) };
        s.extend([l, r]);
    }
    audio::save_wav(path, 48000, &s).map_err(|e| format!("Could not save {}: {e}", path.display()))?;
    println!("Saved {}", path.display());
    Ok(())
}
