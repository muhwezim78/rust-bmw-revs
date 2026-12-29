//! What the car does when spoken to: carrying out actions, driving tasks that take a while
//! (cruise, launch control, "take me to a hundred"), and what it says back.

use crate::audio::Msg;
use crate::cars::CARS;
use crate::fx::{BASS, PLACES};
use crate::sim::{Cmd, Status, MODES};
use crate::ui::MICS;
use crate::voice::brain::{self, Act, Parsed, Query};
use crate::voice::{Event as VoiceEvent, State};
use crate::profile::Lap;
use crate::App;
use std::time::{Duration, Instant};

/// Something the car keeps doing on its own until it is finished or the driver takes over.
pub enum Task {
    Hold { rpm: f64 },
    RevTo { rpm: f64, until: Instant },
    Limiter { until: Instant },
    Brake { until: Instant },
    Stop,
    Cruise { kmh: f64, i: f64 },
    SpeedTo { kmh: f64, t0: Instant, from_rest: bool },
    /// Launch control: revs held on the clutch until "go", then timed to 100 km/h.
    Launch { rpm: f64, go: Option<Instant> },
}

impl Task {
    pub fn label(&self) -> String {
        match self {
            Task::Hold { rpm } => format!("holding {rpm:.0} rpm"),
            Task::RevTo { rpm, .. } => format!("revving to {rpm:.0}"),
            Task::Limiter { .. } => "on the limiter".into(),
            Task::Brake { .. } => "braking".into(),
            Task::Stop => "stopping".into(),
            Task::Cruise { kmh, .. } => format!("cruise {kmh:.0} km/h"),
            Task::SpeedTo { kmh, .. } => format!("to {kmh:.0} km/h"),
            Task::Launch { go: None, .. } => "LAUNCH: say go".into(),
            Task::Launch { .. } => "launch".into(),
        }
    }
}

fn thousands(n: f64) -> String {
    let n = n.round() as i64;
    if n >= 1000 { format!("{},{:03}", n / 1000, n % 1000) } else { n.to_string() }
}
const GEAR_WORDS: [&str; 9] = ["neutral", "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth"];

impl App {
    fn status(&self) -> Status { self.audio.view.lock().map(|v| v.st).unwrap_or_default() }

    fn pick(&mut self, options: &[&str]) -> String {
        self.turn = self.turn.wrapping_add(1);
        options[self.turn % options.len()].to_string()
    }

    pub fn set_mode(&mut self, m: usize) {
        self.s.mode = m % MODES.len();
        self.sim(Cmd::Mode(self.s.mode));
        self.s.tc = self.s.mode != 2;
        self.sim(Cmd::Traction(self.s.tc));
        self.send(Msg::Volume(self.gain()));
    }

    pub fn live(&self) -> brain::Live {
        let st = self.status();
        brain::Live {
            car: self.s.car, run: st.run, mode: MODES[self.s.mode].name, auto: self.s.auto, tc: self.s.tc, gear: st.gear,
            kmh: st.kmh, rpm: st.rpm, oil: st.oil, kw: st.kw, task: self.task.as_ref().map(|t| t.label()).unwrap_or_default(),
            memory: self.memory_line(),
        }
    }

    /// What the car remembers, for the language model.
    fn memory_line(&self) -> String {
        let p = &self.profile;
        let mut m = vec![];
        if let Some(n) = &p.name { m.push(format!("the driver is called {n}")); }
        if let Some(f) = p.favourite { m.push(format!("their favourite car is the {}", CARS[f].car)); }
        let r = &p.cars[self.s.car];
        if let Some(t) = r.best100 { m.push(format!("their best 0-100 km/h in this car is {t:.1} s")); }
        if let Some((i, t)) = p.quickest() { m.push(format!("their quickest 0-100 overall is {t:.1} s in the {}", CARS[i].car)); }
        let km: f64 = p.cars.iter().map(|r| r.km).sum();
        if km >= 1.0 { m.push(format!("they have driven {km:.0} km with you")); }
        m.join("; ")
    }

    fn set_task(&mut self, t: Task) {
        if self.s.demo {
            self.s.demo = false;
            self.sim(Cmd::Demo(false));
        }
        self.sim(Cmd::Start);
        self.task = Some(t);
    }
    pub fn end_task(&mut self) {
        self.task = None;
        self.hold = 0.0;
        self.vbrake = 0.0;
        self.vclutch = 0.0;
        self.pedals();
    }
    fn auto_on(&mut self) {
        if !self.s.auto {
            self.s.auto = true;
            self.sim(Cmd::Auto(true));
        }
    }

    /// Carries out one action and returns what to say about it.
    pub fn act(&mut self, a: Act) -> String {
        let st = self.status();
        let e = &CARS[self.s.car];
        match a {
            Act::Engine(true) => {
                if st.run || st.crank { return self.pick(&["She's already running.", "Already awake."]); }
                self.sim(Cmd::Start);
                self.pick(&["Starting up.", "Waking her up.", "Here we go."])
            }
            Act::Engine(false) => {
                self.end_task();
                self.s.demo = false;
                if !st.run && !st.crank { return "The engine's already off.".into(); }
                self.sim(Cmd::Ignition);
                self.pick(&["Engine off.", "Shutting down.", "Rest time."])
            }
            Act::Gas(x) => {
                if matches!(self.task, Some(Task::Launch { go: None, .. })) && x >= 0.7 { return self.act(Act::Go); }
                self.end_task();
                self.take_over();
                self.hold = x;
                self.sim(Cmd::Start);
                self.pedals();
                if x >= 1.0 { self.pick(&["Flat out!", "Everything she's got.", "Foot down."]) } else { format!("Holding {:.0} percent throttle.", x * 100.0) }
            }
            Act::Lift => {
                self.end_task();
                self.pick(&["Off the gas.", "Lifting.", "Easing off."])
            }
            Act::Blip => {
                self.end_task();
                self.sim(Cmd::Start);
                self.sim(Cmd::Blip);
                String::new()
            }
            Act::RevTo(r) => {
                let rpm = if r <= 0.0 { e.red * 0.97 } else { r.min(e.lim + 200.0) };
                if r > e.lim + 200.0 { return format!("The {} stops at {} r p m. That's the limiter.", e.car, thousands(e.lim)); }
                self.set_task(Task::RevTo { rpm, until: Instant::now() + Duration::from_secs(4) });
                String::new()
            }
            Act::HoldRpm(r) => {
                let rpm = r.clamp(e.idle, e.red);
                self.set_task(Task::Hold { rpm });
                format!("Holding {} r p m.", thousands(rpm))
            }
            Act::Limiter => {
                self.set_task(Task::Limiter { until: Instant::now() + Duration::from_millis(1700) });
                String::new()
            }
            Act::Brake => {
                self.set_task(Task::Brake { until: Instant::now() + Duration::from_millis(1500) });
                self.hold = 0.0;
                String::new()
            }
            Act::StopCar => {
                if st.kmh < 1.0 {
                    self.end_task();
                    return self.pick(&["We're standing still.", "Already stopped."]);
                }
                self.set_task(Task::Stop);
                self.pick(&["Bringing her to a stop.", "Stopping."])
            }
            Act::Shift(d) => {
                self.take_over();
                self.sim(Cmd::Shift(d));
                String::new()
            }
            Act::Gear(g) => {
                if g > e.gears.len() { return format!("The {} only has {} gears.", e.car, e.gears.len()); }
                self.take_over();
                self.sim(Cmd::Shift(g as i32 - st.gear as i32));
                format!("{} gear.", capital(GEAR_WORDS[g]))
            }
            Act::Neutral => {
                self.take_over();
                self.sim(Cmd::Shift(-(st.gear as i32)));
                "Neutral.".into()
            }
            Act::Cruise(v) => {
                let kmh = match v { Some(k) => k, None if st.kmh > 10.0 => (st.kmh / 5.0).round() * 5.0, None => return "Give me a speed, like cruise at eighty.".into() };
                self.auto_on();
                self.set_task(Task::Cruise { kmh, i: 0.25 });
                format!("Cruising at {kmh:.0} km/h.")
            }
            Act::CruiseOff => {
                self.end_task();
                "Cruise off.".into()
            }
            Act::SpeedTo(kmh) => {
                if st.kmh >= kmh { return format!("We're already doing {:.0}.", st.kmh); }
                self.auto_on();
                self.set_task(Task::SpeedTo { kmh, t0: Instant::now(), from_rest: st.kmh < 2.0 });
                self.pick(&["Hold on.", "Here we go.", "Brace yourself."])
            }
            Act::Launch => {
                if st.kmh > 3.0 { return "Launch control needs us standing still.".into(); }
                self.auto_on();
                let rpm = e.red * if self.s.mode == 2 { 0.62 } else { 0.5 };
                self.set_task(Task::Launch { rpm, go: None });
                "Launch control ready. Say go, or press W.".into()
            }
            Act::Go => {
                if let Some(Task::Launch { go, .. }) = &mut self.task {
                    if go.is_none() { *go = Some(Instant::now()); }
                    return String::new();
                }
                self.act(Act::Gas(0.8))
            }
            Act::Mode(m) => {
                self.set_mode(m);
                match m {
                    0 => self.pick(&["Comfort mode. Nice and relaxed.", "Comfort. Smooth and quiet."]),
                    1 => self.pick(&["Sport mode. Sharper throttle, later shifts.", "Sport. Now we're talking."]),
                    _ => self.pick(&["Sport plus. Traction control off and the exhaust wide open. Be brave.", "Sport plus. No nannies. Let's have some fun."]),
                }
            }
            Act::Auto(on) => {
                self.s.auto = on;
                self.sim(Cmd::Auto(on));
                if on { "Automatic gearbox.".into() } else { "Manual. The shifts are yours.".into() }
            }
            Act::Traction(on) => {
                self.s.tc = on;
                self.sim(Cmd::Traction(on));
                if on { "Traction control on.".into() } else { "Traction control off. Careful now.".into() }
            }
            Act::Demo(on) => {
                self.end_task();
                self.s.demo = on;
                self.sim(Cmd::Demo(on));
                if on { self.pick(&["I'll drive. Sit back and listen.", "Leave it to me."]) } else { "Over to you.".into() }
            }
            Act::Car(i) => {
                self.which = None;
                if i == self.s.car { return format!("I'm already the {}.", e.car); }
                self.end_task();
                self.s.car = i;
                self.sim(Cmd::Car(i));
                let c = &CARS[i];
                format!("The {}. {}.", c.car, c.spec)
            }
            Act::NextCar(d) => {
                let n = CARS.len();
                let i = if d == 0 { (self.s.car + 1 + self.turn * 5 % (n - 1)) % n } else { (self.s.car as i32 + d).rem_euclid(n as i32) as usize };
                self.act(Act::Car(i))
            }
            Act::WhichCar(list) => {
                let names: Vec<&str> = list.iter().map(|&i| CARS[i].car).collect();
                self.which = Some(list);
                format!("Which one? The {}?", join_or(&names))
            }
            Act::Volume(d) => {
                self.s.volume = (self.s.volume + d).clamp(0, 100);
                self.send(Msg::Volume(self.gain()));
                format!("Volume {}.", self.s.volume)
            }
            Act::VolumeSet(v) => {
                self.s.volume = v.clamp(0, 100);
                self.send(Msg::Volume(self.gain()));
                if v == 0 { "Muted. Say volume up to bring it back.".into() } else { format!("Volume {}.", self.s.volume) }
            }
            Act::Record(on) => {
                if on == self.s.recording.is_some() { return if on { "Already recording.".into() } else { "I'm not recording.".into() }; }
                self.record();
                if on { "Recording.".into() } else { "Saved the recording.".into() }
            }
            Act::Mic(m) => {
                self.s.mic = m.unwrap_or((self.s.mic + 1) % 3);
                self.sim(Cmd::Mic(self.s.mic));
                format!("{} microphone.", MICS[self.s.mic])
            }
            Act::Place(p) => {
                self.s.place = p.unwrap_or((self.s.place + 1) % 3);
                self.send(Msg::Place(self.s.place));
                format!("{}.", PLACES[self.s.place])
            }
            Act::Bass(b) => {
                self.s.bass = b.unwrap_or((self.s.bass + 1) % 3);
                self.send(Msg::Bass(self.s.bass));
                format!("{} bass.", BASS[self.s.bass])
            }
            Act::Ask(q) => self.answer(q, &st),
            Act::SetName(n) => {
                let again = self.profile.name.as_deref() == Some(n.as_str());
                self.profile.name = Some(n.clone());
                if again { format!("I know, {n}. I never forget a driver.") } else { self.pick(&[&format!("Nice to meet you, {n}. I'll remember that."), &format!("{n}. Got it. Welcome aboard.")]) }
            }
            Act::Name => match &self.profile.name {
                Some(n) => format!("You're {n}, of course."),
                None => "You haven't told me yet. Say, my name is, and then your name.".into(),
            },
            Act::ForgetName => {
                self.profile.name = None;
                "Done. You're a mystery to me again.".into()
            }
            Act::SetFavourite(c) => {
                let i = c.unwrap_or(self.s.car);
                self.profile.favourite = Some(i);
                format!("The {} is your favourite. Say, my favourite, and I'll bring it out.", CARS[i].car)
            }
            Act::Favourite => match self.profile.favourite {
                Some(i) => format!("The {}.", CARS[i].car),
                None => "You haven't picked one. Say, this is my favourite, in the car you love.".into(),
            },
            Act::GoFavourite => match self.profile.favourite {
                Some(i) if i == self.s.car => format!("You're already in it. The {}.", CARS[i].car),
                Some(i) => self.act(Act::Car(i)),
                None => "You haven't picked a favourite yet. Say, this is my favourite, in the car you love.".into(),
            },
            Act::Times(cars) => {
                let cars = if cars.is_empty() { vec![self.s.car] } else { cars };
                let lines: Vec<String> = cars.iter().map(|&i| {
                    let r = &self.profile.cars[i];
                    match (r.best100, r.best200) {
                        (Some(a), Some(b)) => format!("In the {}: nought to 100 in {a:.1} seconds, and 200 in {b:.1}.", CARS[i].car),
                        (Some(a), None) => format!("In the {}: nought to 100 in {a:.1} seconds.", CARS[i].car),
                        _ => format!("No time in the {} yet.", CARS[i].car),
                    }
                }).collect();
                let mut out = lines.join(" ");
                if cars.len() == 1 && self.profile.cars[cars[0]].best100.is_none() { out += " Say launch control to set one."; }
                out
            }
            Act::Leaderboard => {
                let mut list: Vec<(usize, f64)> = self.profile.cars.iter().enumerate().filter_map(|(i, r)| r.best100.map(|t| (i, t))).collect();
                list.sort_by(|a, b| a.1.total_cmp(&b.1));
                match list.len() {
                    0 => "No times yet. Say launch control, or take me to a hundred, to set one.".into(),
                    n => {
                        let top: Vec<String> = list.iter().take(3).map(|(i, t)| format!("the {} in {t:.1}", CARS[*i].car)).collect();
                        format!("Your quickest to 100: {}.{}", join_and(&top.iter().map(|s| s.as_str()).collect::<Vec<_>>()), if n > 3 { format!(" {n} cars timed in all.") } else { String::new() })
                    }
                }
            }
            Act::TopSpeed(cars) => {
                let cars = if cars.is_empty() { vec![self.s.car] } else { cars };
                let lines: Vec<String> = cars.iter().map(|&i| {
                    let t = self.profile.cars[i].top;
                    if t < 1.0 { format!("You haven't driven the {} yet.", CARS[i].car) } else { format!("{:.0} km/h in the {}.", t, CARS[i].car) }
                }).collect();
                lines.join(" ")
            }
            Act::Distance => {
                let all: f64 = self.profile.cars.iter().map(|r| r.km).sum();
                let here = self.profile.cars[self.s.car].km;
                if all < 0.1 { "We haven't gone anywhere yet. Shall we?".into() }
                else { format!("{} in total, {} of it in the {}.", km_words(all), km_words(here), e.car) }
            }
            Act::ResetTimes => {
                if self.reset_asked.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) {
                    self.reset_asked = None;
                    for r in &mut self.profile.cars { r.best100 = None; r.best200 = None; r.top = 0.0; r.runs = 0; }
                    "All times wiped. A clean sheet.".into()
                } else {
                    self.reset_asked = Some(Instant::now());
                    "That wipes every time for every car. Say reset my times again to confirm.".into()
                }
            }
            Act::Help => "Try: sport mode, start the engine, cruise at eighty, launch control, switch to the McLaren, what's my best time, or tell me your name. Or just ask me something.".into(),
            Act::Hello => self.pick(&["Hello! Ready when you are.", "Hi there. Where are we going?", "Hello. Shall we make some noise?"]),
            Act::Thanks => self.pick(&["Any time.", "My pleasure.", "Always."]),
            Act::Sleep => {
                if let Some(v) = &self.voice { v.sleep(); }
                self.pick(&["Call me if you need me.", "I'll be here."])
            }
            Act::Quit => {
                self.quit = true;
                String::new()
            }
        }
    }

    fn answer(&mut self, q: Query, st: &Status) -> String {
        let e = &CARS[self.s.car];
        match q {
            Query::Speed => if st.kmh < 1.0 { "We're standing still.".into() } else { format!("{:.0} km/h.", st.kmh) },
            Query::Rpm => if !st.run { "The engine's off.".into() } else { format!("{} r p m. The redline is {}.", thousands((st.rpm / 50.0).round() * 50.0), thousands(e.red)) },
            Query::Gear => if st.gear == 0 { "Neutral.".into() } else { format!("{} gear.", capital(GEAR_WORDS[st.gear.min(8)])) },
            Query::Oil => {
                let t = st.oil.round();
                if t < 45.0 { format!("The oil's still cold, {t} degrees. Go gently until it warms up.") }
                else if t < 80.0 { format!("Warming up. The oil's at {t} degrees.") }
                else { format!("Oil's at {t} degrees. Fully warm. Go for it.") }
            }
            Query::Power => {
                if !st.run { return format!("Engine off. When she's running: {}.", e.spec); }
                format!("{:.0} kilowatts and {:.0} newton metres right now. Peak is {}.", st.kw.max(0.0), st.net.max(0.0), e.spec)
            }
            Query::Car => format!("I'm the {}, with the {} engine. {}.", e.car, e.code, e.spec),
            Query::About => format!("{} {}.", e.about, e.spec),
            Query::Mode => format!("{} mode, {} gearbox, traction control {}.", MODES[self.s.mode].name, if self.s.auto { "automatic" } else { "manual" }, if self.s.tc { "on" } else { "off" }),
            Query::Status => {
                if !st.run { return format!("The {}, engine off, in {} mode.", e.car, MODES[self.s.mode].name); }
                let oil = if st.oil < 60.0 { "oil still warming" } else { "oil warm" };
                format!("The {} in {} mode. {:.0} km/h, {}, {} r p m, {}.", e.car, MODES[self.s.mode].name, st.kmh,
                    if st.gear == 0 { "neutral".to_string() } else { format!("{} gear", GEAR_WORDS[st.gear.min(8)]) }, thousands(st.rpm), oil)
            }
            Query::Cars => {
                let names: Vec<&str> = CARS.iter().map(|c| c.car).collect();
                format!("I can be any of twelve: {}.", join_and(&names))
            }
            Query::Fastest => {
                let peak = |i: usize| CARS[i].tq.iter().fold(0.0f64, |a, t| a.max(t.1));
                let rev = (0..CARS.len()).max_by(|&a, &b| CARS[a].red.total_cmp(&CARS[b].red)).unwrap();
                let tq = (0..CARS.len()).max_by(|&a, &b| peak(a).total_cmp(&peak(b))).unwrap();
                format!("The {} revs highest, to {} r p m. The {} has the most torque, {:.0} newton metres.", CARS[rev].car, thousands(CARS[rev].red), CARS[tq].car, peak(tq))
            }
        }
    }

    /// Runs the current task for one frame.
    pub fn task_tick(&mut self, st: &Status) {
        let Some(task) = &mut self.task else { return };
        let e = &CARS[self.s.car];
        let now = Instant::now();
        let mut done: Option<String> = None;
        let mut first_gear = false;
        let (mut gas, mut brake, mut clutch) = (0.0, 0.0, 0.0);
        match task {
            Task::Hold { rpm } => gas = if st.run { ((*rpm - st.rpm) / 900.0 + 0.12).clamp(0.0, 1.0) } else { 0.0 },
            Task::RevTo { rpm, until } => {
                gas = 1.0;
                if (st.run && st.rpm >= *rpm - 120.0) || st.cut || now > *until { done = Some(String::new()); }
            }
            Task::Limiter { until } => { gas = 1.0; if now > *until { done = Some(String::new()); } }
            Task::Brake { until } => { brake = 0.6; if now > *until { done = Some(String::new()); } }
            Task::Stop => {
                brake = 0.85;
                if st.kmh < 0.5 { done = Some("Stopped.".into()); }
            }
            Task::Cruise { kmh, i } => {
                if st.run {
                    let err = *kmh - st.kmh;
                    *i = (*i + err * 0.0006).clamp(0.0, 0.8);
                    gas = (*i + err * 0.06).clamp(0.0, 1.0);
                    if err < -6.0 { brake = ((-err - 6.0) * 0.04).min(0.5); gas = 0.0; }
                }
            }
            Task::SpeedTo { kmh, t0, from_rest } => {
                gas = 1.0;
                if st.kmh >= *kmh {
                    let secs = t0.elapsed().as_secs_f64();
                    done = Some(if *from_rest && (*kmh == 100.0 || *kmh == 200.0) { String::new() } else if *from_rest { format!("Nought to {:.0} in {:.1} seconds.", kmh, secs) } else { format!("That's {kmh:.0}.") });
                } else if t0.elapsed() > Duration::from_secs(60) {
                    done = Some(format!("I can't get to {kmh:.0} in this one. Top speed reached."));
                }
            }
            Task::Launch { rpm, go } => match go {
                None => {
                    clutch = 1.0;
                    first_gear = st.run && st.gear == 0;
                    gas = if st.run { ((*rpm - st.rpm) / 700.0 + 0.1).clamp(0.0, 1.0) } else { 0.0 };
                }
                Some(t0) => {
                    gas = 1.0;
                    if st.kmh >= 100.0 {
                        let _ = t0;
                        done = Some(String::new());
                    } else if t0.elapsed() > Duration::from_secs(25) {
                        done = Some(String::new());
                    }
                }
            },
        }
        let _ = e;
        if first_gear { self.sim(Cmd::Shift(1)); }
        self.hold = gas;
        self.vbrake = brake;
        self.vclutch = clutch;
        self.pedals();
        if let Some(say) = done {
            self.end_task();
            self.speak(&say);
        }
    }

    /// Times runs and keeps the profile, once a frame. Runs the car was asked to time are always
    /// read out; others only when they beat your best.
    pub fn track(&mut self, st: &Status) {
        let dt = self.last_track.elapsed().as_secs_f64().min(0.2);
        self.last_track = Instant::now();
        let asked = matches!(self.task, Some(Task::Launch { go: Some(_), .. }) | Some(Task::SpeedTo { from_rest: true, .. }));
        if let Some(lap) = self.watch.tick(&mut self.profile, self.s.car, st.kmh, st.brake, self.s.demo, dt) {
            // Compared as spoken, to a tenth: 5.88 after 5.91 is "your best", not "0.0 quicker".
            let best = lap.previous.is_none_or(|p| tenths(lap.secs) < tenths(p));
            if asked || best {
                let say = self.lap_words(&lap);
                self.speak(&say);
            }
        }
        self.s.best = self.profile.cars[self.s.car].best100;
        self.persist(false);
    }

    fn lap_words(&mut self, l: &Lap) -> String {
        let e = &CARS[l.car];
        let head = format!("Nought to {} in {:.1} seconds.", l.to, l.secs);
        let name = self.profile.name.clone();
        match l.previous {
            None => format!("{head} Your first time in the {}.", e.car),
            Some(p) if tenths(l.secs) < tenths(p) => {
                let cheer = match &name { Some(n) if self.turn % 2 == 0 => format!(" Well driven, {n}."), _ => String::new() };
                self.turn += 1;
                format!("{head} A new personal best, {:.1} quicker!{cheer}", p - l.secs)
            }
            Some(p) if tenths(l.secs) == tenths(p) => format!("{head} That matches your best."),
            Some(p) => format!("{head} Your best is {p:.1}."),
        }
    }

    /// Saves the profile when something in it changed, at most every few seconds unless `now`.
    pub fn persist(&mut self, now: bool) {
        if !self.save_profile { return; }
        if !now && self.saved_at.elapsed() < Duration::from_secs(3) { return; }
        self.saved_at = Instant::now();
        let s = &self.s;
        self.profile.saved = crate::profile::Saved { car: s.car, mode: s.mode, volume: s.volume, auto: s.auto, tc: s.tc, mic: s.mic, place: s.place, bass: s.bass };
        let text = self.profile.to_json().to_string();
        if text != self.saved_text {
            if self.profile.save().is_ok() { self.saved_text = text; }
        }
    }

    /// Says hello once the voice is up: by name when it knows you.
    fn greet(&mut self) {
        let car = CARS[self.s.car].car;
        let say = match self.profile.name.clone() {
            Some(n) => {
                let best = self.profile.cars[self.s.car].best100.map(|t| format!(" Your best in her is {t:.1} seconds.")).unwrap_or_default();
                format!("{} The {car} is ready.{best}", self.pick(&[&format!("Welcome back, {n}."), &format!("Hello again, {n}."), &format!("Good to see you, {n}.")]))
            }
            None if !self.profile.met => "Hello, I'm your BMW. Say Hey BMW, or press Tab, and talk to me. You could start by telling me your name.".into(),
            None => format!("Hello again. The {car} is ready."),
        };
        self.profile.met = true;
        self.speak(&say);
    }

    pub fn speak(&mut self, text: &str) {
        if text.is_empty() { return; }
        if let Some(v) = &self.voice { v.say(text); }
    }

    /// What the driver said.
    pub fn heard(&mut self, text: &str) {
        // Answering "which one?"
        if let Some(list) = self.which.take() {
            if let Some(Act::Car(i)) = brain::car_in(text) { let r = self.act(Act::Car(i)); self.speak(&r); return; }
            if let Some(&i) = list.iter().find(|&&i| text.contains(&CARS[i].car[..3].to_lowercase())) {
                let r = self.act(Act::Car(i));
                self.speak(&r);
                return;
            }
        }
        match brain::parse(text) {
            Parsed::Acts(acts) => {
                let said: Vec<String> = acts.into_iter().map(|a| self.act(a)).filter(|s| !s.is_empty()).collect();
                self.speak(&said.join(" "));
            }
            Parsed::Chat => {
                // Do the clear commands in it at once, and tell the model they are done.
                let done: Vec<String> = brain::salvage(text).into_iter().map(|a| { let d = format!("{a:?}"); let _ = self.act(a); d }).collect();
                let live = self.live();
                let ask = if done.is_empty() { text.to_string() } else { format!("{text}\n[Already done: {}]", done.join(", ")) };
                let asked = self.voice.as_ref().is_some_and(|v| v.chat(&ask, &live));
                if !asked {
                    let msg = if crate::voice::assets::have_part(crate::voice::assets::Part::Llm) {
                        "Give me a moment, my language model is still loading. Commands work already."
                    } else {
                        "I can only do driving commands until my language model has downloaded. Say help to hear some."
                    };
                    self.speak(msg);
                }
            }
        }
    }

    /// Voice events, ducking and the voice panel, once a frame.
    pub fn voice_tick(&mut self) {
        let Some(v) = &self.voice else { return };
        v.speaking.store(self.audio.speaking.load(std::sync::atomic::Ordering::Relaxed), std::sync::atomic::Ordering::Relaxed);
        let events = v.events();
        let view = v.view();
        if !self.greeted && view.state != State::Starting {
            self.greeted = true;
            self.greet();
        }
        for ev in events {
            match ev {
                VoiceEvent::Woke => {
                    self.send(Msg::Hush);
                    self.send(Msg::Chime(0));
                }
                VoiceEvent::Heard(t) => {
                    if view.full { self.send(Msg::Chime(1)); }
                    self.heard(&t);
                }
                VoiceEvent::Audio(a, r) => match &mut self.silent {
                    Some(secs) => *secs += a.len() as f64 / r as f64,
                    None => self.send(Msg::Speak(a, r)),
                },
                VoiceEvent::Hush => self.send(Msg::Hush),
                VoiceEvent::Acts(list) => {
                    for p in list {
                        if let Parsed::Acts(acts) = brain::parse(&p) {
                            for a in acts { let _ = self.act(a); }
                        }
                    }
                }
            }
        }
        // Turn the engine down while listening and talking, so both can be heard.
        let duck = match view.state {
            State::Listening if view.follow => 0.45,
            State::Listening | State::Hearing => 0.12,
            State::Thinking => 0.4,
            State::Speaking => 0.3,
            _ => 1.0,
        };
        if (duck - self.duck).abs() > 0.01 {
            self.duck = duck;
            self.send(Msg::Duck(duck));
        }
        self.s.task = self.task.as_ref().map(|t| t.label()).unwrap_or_default();
        self.s.voice = Some(view);
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
fn join_with(names: &[&str], word: &str) -> String {
    match names.len() {
        0 => String::new(),
        1 => names[0].to_string(),
        n => format!("{} {word} {}", names[..n - 1].join(", "), names[n - 1]),
    }
}
fn join_or(names: &[&str]) -> String { join_with(names, "or") }
fn join_and(names: &[&str]) -> String { join_with(names, "and") }

fn tenths(s: f64) -> i64 { (s * 10.0).round() as i64 }

fn km_words(km: f64) -> String {
    if km < 1.0 { format!("{:.0} metres", km * 1000.0) } else if km < 10.0 { format!("{km:.1} kilometres") } else { format!("{km:.0} kilometres") }
}
