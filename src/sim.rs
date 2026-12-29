//! The simulator: drivetrain physics plus sound, one sample at a time.
//! A straight port of the web version, checked against it sample by sample.

use crate::cars::{Car, CARS};
use std::f64::consts::{PI, TAU};

const RPM: f64 = 30.0 / PI;
const BLOCK: i32 = 32;
const SUB: usize = 6;

#[derive(Clone, Copy, Debug)]
pub enum Cmd {
    Pedals { gas: f64, brake: f64, clutch: f64 },
    Car(usize),
    Shift(i32),
    Ignition,
    Start,
    Blip,
    Mic(usize),
    Traction(bool),
    Auto(bool),
    Demo(bool),
    /// Drive mode: an index into `MODES`.
    Mode(usize),
}

/// How a drive mode changes the car: throttle response, auto shift points and exhaust pops.
pub struct Mode { pub name: &'static str, pub throttle: f64, pub shift: f64, pub pops: f64, pub loud: f64 }
pub const MODES: [Mode; 3] = [
    Mode { name: "Comfort", throttle: 0.07, shift: 0.8, pops: 0.35, loud: 0.82 },
    Mode { name: "Sport", throttle: 0.028, shift: 1.0, pops: 1.0, loud: 1.0 },
    Mode { name: "Sport+", throttle: 0.014, shift: 1.04, pops: 2.1, loud: 1.12 },
];

#[derive(Clone, Copy, Default, Debug)]
pub struct Status {
    pub rpm: f64, pub phase: f64, pub run: bool, pub crank: bool, pub thr: f64, pub brake: f64,
    pub map: f64, pub net: f64, pub kw: f64, pub oil: f64, pub gear: usize, pub kmh: f64,
    pub tc: bool, pub cut: bool,
    /// Counts refused downshifts, so the screen can show each one.
    pub refused: u32,
}

#[derive(Clone, Copy)]
struct Band { sr: f64, b0: f64, a1: f64, a2: f64, x1: f64, x2: f64, y1: f64, y2: f64 }
impl Band {
    fn new(sr: f64, f: f64, q: f64) -> Self {
        let mut b = Band { sr, b0: 0.0, a1: 0.0, a2: 0.0, x1: 0.0, x2: 0.0, y1: 0.0, y2: 0.0 };
        b.set(f, q);
        b
    }
    fn set(&mut self, f: f64, q: f64) {
        let w = TAU * f.min(self.sr * 0.45) / self.sr;
        let al = w.sin() / (2.0 * q);
        let a0 = 1.0 + al;
        self.b0 = al / a0;
        self.a1 = -2.0 * w.cos() / a0;
        self.a2 = (1.0 - al) / a0;
    }
    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * (x - self.x2) - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y + 1e-20;
        y
    }
}

/// One cylinder's exhaust pulse.
#[derive(Clone, Copy)]
struct Pulse { a: f64, d: f64, first: f64, amp: f64, wait: i32, bank: usize, on: bool, k: f64, header: i32 }

struct Delay { buf: [f32; 1024], d: usize, lp: f64 }
impl Delay {
    fn new(ms: f64, sr: f64) -> Self { Delay { buf: [0.0; 1024], d: (ms * sr / 1000.0).round() as usize, lp: 0.0 } }
    #[inline]
    fn read(&self, i: usize) -> f64 { self.buf[i.wrapping_sub(self.d) & 1023] as f64 }
}
struct Pipe { a: Delay, b: Delay, i: usize, g: f64 }

pub struct Sim {
    sr: f64, dt: f64, pr_a: f64, seed: i32,
    e: &'static Car, cap_max: f64,
    pulses: Vec<Pulse>, pipes: [Pipe; 2], peaks: [[Band; 3]; 2], intake: [Band; 2], mech: Band, blow_band: Band,
    // controls
    gas: f64, brake: f64, clutch: f64, tc: bool, auto: bool, demo: bool, mic: usize, tc_on: bool, refused: u32, mode: usize,
    // engine and car
    w: f64, phase: f64, ni: usize, thr: f64, run: bool, crank: f64, flare: f64, fill: f64, map: f64, net: f64, boost: f64, oil: f64,
    gear: usize, v: f64, ww: f64, cl: f64, lock: bool, sh: f64, sh_to: usize, sh_dir: i32, tc_r: f64, cut_t: f64, cut: bool,
    over: f64, blip: f64, blow: f64, d_t: f64, d_s: u8, auto_t: f64, tm: f64, em_t: f64, em_p: f64,
    // sound
    ka: f64, kd: f64, edge: f64, dps: f64, amp: f64, lp_a: f64, rr: f64, sp: f64, tp: f64, tk: f64, pop_e: f64, pop_b: usize, pn: f64, c: i32,
    dx: [f64; 2], dy: [f64; 2], pr: [f64; 2], hx: [f64; 2], hy: [f64; 2], l1: [f64; 2], l2: [f64; 2], cab_l: [f64; 2], cab_m: [f64; 2],
    pub trace: [f32; 360], t_acc: [f32; 360], t_n: [u16; 360], last_bin: usize,
}

/// Exhaust, intake and mechanical levels for each microphone.
const MICS: [(f64, f64, f64); 3] = [(1.0, 0.3, 0.1), (0.4, 1.25, 0.8), (0.75, 0.65, 0.12)];

impl Sim {
    pub fn new(sr: f64, car: usize) -> Self {
        let e = &CARS[car];
        let zero = Band::new(sr, 1000.0, 1.0);
        let pipe = || Pipe { a: Delay::new(1.0, sr), b: Delay::new(1.0, sr), i: 0, g: 1.0 };
        let mut s = Sim {
            sr, dt: BLOCK as f64 / sr, pr_a: 1.0 - (-TAU * 1100.0 / sr).exp(), seed: 22222, e, cap_max: 0.0,
            pulses: vec![], pipes: [pipe(), pipe()], peaks: [[zero; 3]; 2], intake: [zero; 2],
            mech: Band::new(sr, 5200.0, 0.8), blow_band: Band::new(sr, 1900.0, 0.9),
            gas: 0.0, brake: 0.0, clutch: 0.0, tc: true, auto: false, demo: false, mic: 0, tc_on: false, refused: 0, mode: 1,
            w: 0.0, phase: 0.0, ni: 0, thr: 0.0, run: false, crank: 0.0, flare: 0.0, fill: 0.0, map: 1.0, net: 0.0, boost: 0.0, oil: 20.0,
            gear: 0, v: 0.0, ww: 0.0, cl: 0.0, lock: false, sh: 0.0, sh_to: 0, sh_dir: 0, tc_r: 1.0, cut_t: 0.0, cut: false,
            over: 0.0, blip: 0.0, blow: 0.0, d_t: 0.0, d_s: 0, auto_t: 0.0, tm: 0.0, em_t: 0.0, em_p: 0.0,
            ka: 0.0, kd: 0.0, edge: 0.0, dps: 0.0, amp: 0.0, lp_a: 0.0, rr: 0.0, sp: 0.0, tp: 0.0, tk: 0.0, pop_e: 0.0, pop_b: 0, pn: 0.0, c: 0,
            dx: [0.0; 2], dy: [0.0; 2], pr: [0.0; 2], hx: [0.0; 2], hy: [0.0; 2], l1: [0.0; 2], l2: [0.0; 2], cab_l: [0.0; 2], cab_m: [0.0; 2],
            trace: [0.0; 360], t_acc: [0.0; 360], t_n: [0; 360], last_bin: 0,
        };
        s.set_car(car);
        s
    }

    #[inline]
    fn rnd(&mut self) -> f64 {
        let mut s = self.seed;
        s ^= s << 13;
        s ^= ((s as u32) >> 17) as i32;
        s ^= s << 5;
        self.seed = s;
        s as f64 / 2147483648.0
    }
    fn chance(&mut self, p: f64) -> bool { self.rnd() * 0.5 + 0.5 < p }

    fn torque(&self, r: f64) -> f64 {
        let t = self.e.tq;
        for p in t.windows(2) {
            if r <= p[1].0 {
                return p[0].1 + (p[1].1 - p[0].1) * (r - p[0].0) / (p[1].0 - p[0].0);
            }
        }
        t[t.len() - 1].1 * 0.6
    }
    fn friction(&self, r: f64) -> f64 { self.e.vol * (8.0 + 14.0 * r / self.e.red) }
    fn pumping(&self) -> f64 { self.e.vol * 8.0 }
    /// Overall ratio in gear `g`; 0 in neutral.
    fn ratio(&self, g: usize) -> f64 { if g == 0 { 0.0 } else { self.e.gears[g - 1] * self.e.fd } }

    fn set_car(&mut self, i: usize) {
        self.e = &CARS[i];
        let (e, v, sr) = (self.e, &self.e.v, self.sr);
        self.ni = 0;
        self.phase = 0.0;
        self.gear = self.gear.min(e.gears.len());
        self.w = self.w.min(e.red / RPM);
        self.boost = 0.0;
        self.sh = 0.0;
        self.cap_max = e.tq.iter().fold(0.0, |a: f64, t| a.max(t.1)) * 1.6;
        self.pulses = (0..e.fire.len()).map(|k| {
            let kf = k as f64;
            Pulse { a: 0.0, d: 0.0, first: 1.0, amp: 0.0, wait: 0, bank: e.bank[k], on: false, k: 1.0 + v.vary * (kf * 2.4 + 1.0).sin(),
                header: ((0.5 + 0.5 * (kf * 1.7).sin()) * v.hd * 0.001 * sr).round() as i32 }
        }).collect();
        self.pipes = [0.0, 1.0].map(|b| Pipe {
            a: Delay::new(v.d1 * (1.0 + b * v.un), sr), b: Delay::new(v.d2 * (1.0 + b * v.un * 0.7), sr), i: 0,
            g: if b > 0.0 { 1.0 - v.un * 1.6 } else { 1.0 },
        });
        self.peaks = [v.pk.map(|p| Band::new(sr, p[0], p[1])); 2];
        self.intake = [Band::new(sr, v.intake[0], 1.7), Band::new(sr, v.intake[1], 2.2)];
    }

    fn shift(&mut self, d: i32) {
        if self.sh > 0.0 { return; }
        let g = self.gear as i32 + d;
        if g < 0 || g > self.e.gears.len() as i32 { return; }
        let g = g as usize;
        if d < 0 && g > 0 && self.ww * self.ratio(g) * RPM > self.e.red + 100.0 {
            self.refused += 1;
            return;
        }
        self.sh_to = g;
        self.sh_dir = d;
        self.sh = if self.gear == 0 || g == 0 { 0.05 } else { self.e.shift };
        self.lock = false;
    }
    fn start(&mut self) { if !self.run && self.crank <= 0.0 { self.crank = 0.8; } }

    pub fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Pedals { gas, brake, clutch } => { self.gas = gas; self.brake = brake; self.clutch = clutch; }
            Cmd::Car(i) => self.set_car(i),
            Cmd::Shift(d) => self.shift(d),
            Cmd::Ignition => if self.run || self.crank > 0.0 { self.run = false; self.crank = 0.0; self.demo = false; } else { self.start() },
            Cmd::Start => self.start(),
            Cmd::Blip => self.blip = 0.24,
            Cmd::Mic(i) => self.mic = i,
            Cmd::Traction(on) => self.tc = on,
            Cmd::Auto(on) => self.auto = on,
            Cmd::Demo(on) => { self.demo = on; self.d_s = 0; self.d_t = 0.0; if on { self.start(); } }
            Cmd::Mode(m) => self.mode = m.min(MODES.len() - 1),
        }
    }

    /// Two blips, launch, run up the gears, lift, brake to a stop, repeat. Returns (gas, brake).
    fn demo_step(&mut self) -> (f64, f64) {
        self.d_t += self.dt;
        let t = self.d_t;
        let (mut g, mut b, mut next) = (0.0, 0.0, false);
        match self.d_s {
            0 => { if self.gear > 0 { self.shift(-1); } next = self.run && t > 1.6; }
            1 => { if t < 0.28 { g = 1.0; } next = t > 1.1; }
            2 => { if t < 0.45 { g = 1.0; } next = t > 1.7; }
            3 => { if self.gear == 0 { self.shift(1); } next = t > 0.4; }
            4 => { g = 1.0; next = (self.gear >= 4 && self.w * RPM > self.e.red * 0.93) || t > 22.0; }
            5 => next = t > 1.1,
            6 => { b = 0.75; next = self.v < 0.6; }
            _ => {
                if self.gear > 0 && t < 0.6 && self.sh <= 0.0 { self.sh_to = 0; self.sh_dir = -1; self.sh = 0.05; self.lock = false; }
                if t > 1.8 { self.d_s = 0; self.d_t = 0.6; }
            }
        }
        if next { self.d_s += 1; self.d_t = 0.0; }
        (g, b)
    }

    fn physics(&mut self) {
        let (e, dt, sr) = (self.e, self.dt, self.sr);
        let top = e.gears.len();
        let md = &MODES[self.mode];
        self.tm += dt;
        let (mut gas, mut brk) = (self.gas, self.brake);
        let r0 = self.w * RPM;
        if self.demo { (gas, brk) = self.demo_step(); }
        if self.blip > 0.0 { self.blip -= dt; gas = 1.0; }
        if self.auto && !self.demo && self.run && self.sh <= 0.0 && self.gear == 0 && gas > 0.05 && self.blip <= 0.0 { self.shift(1); }
        self.auto_t -= dt;
        if (self.auto || self.demo) && self.gear > 0 && self.sh <= 0.0 && self.auto_t < 0.0 && self.clutch < 0.5 {
            let up = (e.red * (0.34 + 0.645 * (gas * 1.05).min(1.0)) * md.shift).min(e.red * 0.995);
            let wr = self.ww * self.ratio(self.gear) * RPM;
            if r0 > up && self.lock && self.gear < top && brk < 0.1 {
                self.shift(1);
                self.auto_t = 0.45;
            } else if self.gear > 1 {
                let lo = self.ww * self.ratio(self.gear - 1) * RPM;
                if (lo < up * 0.8 && gas > 0.1) || (brk > 0.1 && lo < e.red * 0.72) || wr < e.idle * 1.35 {
                    self.shift(-1);
                    self.auto_t = 0.38;
                }
            }
        }
        if self.crank > 0.0 {
            self.crank -= dt;
            if self.crank <= 0.0 { self.run = true; self.flare = 0.38; }
        }
        self.flare -= dt;
        let mut cp = self.clutch;
        if self.sh > 0.0 {
            self.sh -= dt;
            cp = 1.0;
            if self.sh_dir > 0 && self.gear > 0 { gas = 0.0; }
            if self.sh_dir < 0 && self.sh_to > 0 && self.run { gas = if r0 < self.ww * self.ratio(self.sh_to) * RPM { 0.75 } else { 0.0 }; }
            if self.sh <= 0.0 {
                if self.sh_dir > 0 && self.gear > 0 && (self.demo || self.gas > 0.7) { self.pop_e = self.pop_e.max((0.2 + 0.6 * e.v.pop) * md.pops.min(1.3)); }
                self.gear = self.sh_to;
                self.cl = 0.0;
            }
        }
        let pt = self.thr;
        self.thr += (gas - self.thr) * (1.0 - (-dt / md.throttle).exp());
        let thr = self.thr;
        if pt > 0.25 && thr <= 0.25 { self.over = 1.5; }
        self.over -= dt;

        // Air: how full the cylinders get for this pedal position and speed.
        let full = self.torque(r0) + self.friction(r0);
        let mut f = (thr.powf(2.2) * 1.3 / (r0.max(300.0) / e.red)).min(1.0);
        let base = (self.friction(e.idle) + self.pumping()) / (self.torque(e.idle) + self.friction(e.idle));
        let gov = if self.run {
            (base + (e.idle * if self.oil < 45.0 { 1.18 } else { 1.0 } - r0) * 0.0011 + if self.flare > 0.0 { 0.4 } else { 0.0 }).clamp(0.0, 0.75)
        } else { 0.0 };
        let driven = f > 0.03;
        f = f.max(gov);
        if self.cut {
            self.cut_t -= dt;
            if self.cut_t <= 0.0 && r0 < e.lim - 190.0 { self.cut = false; }
        } else if r0 > e.lim { self.cut = true; self.cut_t = 0.045; }
        self.tc_on = false;
        if self.tc && self.gear > 0 && self.ww * e.wheel - self.v > 0.09 * self.v + 0.7 {
            self.tc_r = (self.tc_r - dt * 14.0).max(0.12);
            self.tc_on = true;
        } else { self.tc_r = (self.tc_r + dt * 3.5).min(1.0); }
        let mut charge = 1.0;
        if e.boost > 0.0 {
            let bt = e.boost * ((r0 - 1300.0) / 1900.0).clamp(0.0, 1.0) * (thr * 1.3).min(1.0);
            if pt > 0.4 && thr <= 0.4 && self.boost > 0.45 { self.blow = 1.0; }
            self.boost += (bt - self.boost) * (1.0 - (-dt / if bt > self.boost { 0.3 } else { 0.12 }).exp());
            charge = ((1.0 + self.boost) / (1.0 + e.boost)).max(0.62);
        }
        self.fill = if self.run && !self.cut { f * charge * self.tc_r } else { 0.0 };
        self.map = if r0 < 60.0 { 1.0 } else { (0.12 + 0.88 * f).clamp(0.0, 1.0) } + if e.boost > 0.0 { self.boost * (f * 1.2).min(1.0) } else { 0.0 };

        // Clutch: closes by itself when pulling away, opens for shifts and when nearly stopped.
        let ratio = self.ratio(self.gear);
        let in_gear = self.gear > 0;
        let wg_r = self.ww * ratio * RPM;
        if self.lock && (wg_r < e.idle * 1.05 || cp > 0.3) { self.lock = false; }
        let mut ct = if !in_gear || !self.run { 0.0 } else if self.lock { 1.0 } else { ((r0 - e.idle * 1.05) / (700.0 + thr * 2300.0)).clamp(0.0, 1.0) };
        ct *= 1.0 - cp;
        if !self.lock && in_gear && cp < 0.1 && wg_r > e.idle * 1.12 && ((self.w - self.ww * ratio).abs() < 14.0 || self.cl > 0.5 && ct > 0.5) { self.lock = true; }
        self.cl += (ct - self.cl).clamp(-dt * 25.0, dt * 13.0);
        self.em_t = match e.motor {
            Some((nm, kw)) if self.run && in_gear && cp < 0.5 => nm.min(kw * 1000.0 / (self.ww * ratio).max(1.0)) * thr.powf(1.5) * self.tc_r,
            _ => 0.0,
        };

        let h = dt / SUB as f64;
        let (cap, grip, drag) = (self.cap_max * self.cl, e.mass * 9.81 * e.grip, 0.5 * 1.2 * 0.66);
        self.net = if r0 > 5.0 { full * self.fill - self.friction(r0) - self.pumping() * (1.0 - (f * 1.5).min(1.0)) } else { 0.0 };
        for _ in 0..SUB {
            let mut te = self.net;
            if !self.run { te -= 18.0; }
            if self.crank > 0.0 { te = (235.0 / RPM - self.w) * 22.0; }
            let tc = if in_gear { cap * ((self.w - self.ww * ratio) / 10.0).tanh() } else { 0.0 };
            self.w = (self.w + (te - tc) / e.j * h).max(0.0);
            let push = grip * ((self.ww * e.wheel - self.v) * 1.6).tanh();
            let stop = brk * e.mass * 9.5 * (self.v * 2.0).min(1.0);
            self.ww = (self.ww + ((tc + self.em_t) * ratio * 0.92 - push * e.wheel) / 4.0 * h).max(0.0);
            self.v = (self.v + (push - stop - drag * self.v * self.v - if self.v > 0.05 { 170.0 } else { 0.0 }) / e.mass * h).max(0.0);
        }
        if !self.run && self.crank <= 0.0 { self.net = 0.0; }
        self.oil += if self.run {
            if self.oil < 92.0 { dt * (0.5 + 2.6 * self.w * RPM / e.red * (1.0 + thr)) } else { 0.0 }
        } else if self.oil > 20.0 { -dt * 0.15 } else { 0.0 };

        // Sound settings that follow the engine.
        let v = &e.v;
        let r = self.w * RPM;
        let x = r / e.red;
        let td = (0.00016 + 36.0 / (6.0 * r.max(150.0))) * v.wd;
        let ta = td * v.atk + 0.00004;
        self.rr = r;
        self.dps = r * 6.0 / sr;
        self.kd = (-1.0 / (td * sr)).exp();
        self.ka = (-1.0 / (ta * sr)).exp();
        self.amp = if self.run && !self.cut { 0.17 + 0.83 * self.fill.powf(0.75) } else { 0.09 + 0.08 * x };
        self.edge = v.rs * self.fill.powf(0.7) * (0.25 + 0.75 * x);
        self.amp *= 1.0 - (1.0 - v.il) * (1.0 - self.fill.sqrt());
        if self.run && !driven && r > e.idle * 1.9 { self.amp = 0.1 + 0.12 * x; }
        let fc = (v.fc * (0.45 + 0.75 * x) + v.fl * self.fill.powf(0.8) * (0.25 + 0.75 * x)).clamp(200.0, sr * 0.4);
        self.lp_a = 1.0 - (-TAU * fc / sr).exp();
        self.intake[0].set(v.intake[0] * (0.85 + 0.3 * x), 1.7);
        self.intake[1].set(v.intake[1] * (0.8 + 0.45 * x), 2.2);
    }

    /// A cylinder fires: start its exhaust pulse, `late` samples after the exact crank angle.
    fn fire(&mut self, k: usize, late: f64) {
        let (e, v) = (self.e, &self.e.v);
        let bank = self.pulses[k].bank;
        let jit = self.rnd() * v.jit * if self.rr < e.idle * 1.7 { 1.5 } else { 0.45 };
        let mut a = self.amp * self.pulses[k].k * (1.0 + jit);
        if self.run && self.tc_r < 0.95 && self.chance((1.0 - self.tc_r) * 0.6) { a *= 0.12; }
        if self.run && !self.cut && self.over > 0.0 && self.thr < 0.1 && self.rr > e.idle * 2.2 && self.chance(v.pop * 0.16 * self.over * MODES[self.mode].pops) {
            self.pop_e = 0.35 + 0.55 * self.rnd().abs();
            self.pop_b = bank;
        }
        if self.cut && self.chance(v.pop * 0.1 * MODES[self.mode].pops) { self.pop_e = 0.6; self.pop_b = bank; }
        let (ka, kd) = (self.ka.powf(late), self.kd.powf(late));
        let p = &mut self.pulses[k];
        p.amp = a;
        p.wait = p.header;
        p.a = ka;
        p.d = kd;
        p.first = late.min(1.0); // the first sample only counts for the part it covers
        p.on = true;
        self.tk = 1.0;
    }

    /// Makes one stereo sample.
    pub fn next(&mut self) -> (f64, f64) {
        let (e, v, sr) = (self.e, &self.e.v, self.sr);
        if self.c <= 0 { self.physics(); self.c = BLOCK - 1; } else { self.c -= 1; }
        self.phase += self.dps;
        loop {
            if self.ni < e.fire.len() {
                let at = e.fire[self.ni];
                if self.phase < at { break; }
                let late = if self.dps > 0.0 { ((self.phase - at) / self.dps).min(8.0) } else { 0.0 };
                self.fire(self.ni, late);
                self.ni += 1;
            } else if self.phase >= 720.0 { self.phase -= 720.0; self.ni = 0; } else { break; }
        }
        let ns = self.rnd();
        self.pn += 0.35 * (ns - self.pn);
        let pn = self.pn;
        let mut bx = [0.0f64; 2];
        for s in self.pulses.iter_mut().filter(|s| s.on) {
            if s.wait > 0 { s.wait -= 1; continue; }
            let p = (s.d - s.a + self.edge * s.a) * s.amp * s.first;
            s.first = 1.0;
            s.d *= self.kd;
            s.a *= self.ka;
            bx[s.bank] += p * (1.0 + v.nz * pn * 2.0);
            if s.d < 2e-4 { s.on = false; }
        }
        if self.pop_e > 0.003 {
            bx[self.pop_b] += self.pop_e * (ns * 1.5 + 0.6);
            self.pop_e *= 1.0 - 1.0 / (0.0045 * sr);
        }
        let raw = bx[0] + bx[1];

        // First pipe section, then the banks mix.
        let mut o = [0.0f64; 2];
        for b in 0..2 {
            let p = &mut self.pipes[b];
            let z = p.a.read(p.i);
            p.a.lp += 0.5 * (z - p.a.lp);
            o[b] = bx[b] * p.g + v.g1 * p.a.lp;
            p.a.buf[p.i & 1023] = o[b] as f32;
        }
        o = [o[0] * (1.0 - v.x) + o[1] * v.x, o[1] * (1.0 - v.x) + o[0] * v.x];

        let (me, mi, mm) = MICS[self.mic];
        let x = self.rr / e.red;
        let intake = (self.intake[0].run(raw * (1.0 + pn * 0.5)) * 1.3 + self.intake[1].run(raw * (1.0 + pn)) * 1.1) * v.ig * (0.12 + 0.88 * self.thr) * (0.35 + 0.65 * x);
        self.tk *= 0.9965;
        let mech = self.mech.run(ns) * (0.05 + 0.22 * x) * (0.4 + 0.6 * self.tk) * if self.rr > 40.0 { 1.0 } else { 0.0 };
        let mut ex = 0.0;
        if e.boost > 0.0 {
            let bn = self.boost / e.boost;
            self.sp += (2400.0 + 4600.0 * bn + self.rr * 0.15) / sr;
            if self.sp > 1.0 { self.sp -= 1.0; }
            ex = (TAU * self.sp).sin() * 0.016 * bn.powf(1.6) * (1.0 + pn);
            if self.blow > 0.002 {
                ex += self.blow_band.run(ns) * self.blow * 0.75 * (0.7 + 0.3 * (self.tm * TAU * 26.0).sin());
                self.blow *= 1.0 - 1.0 / (0.11 * sr);
            }
        }
        if let Some((nm, _)) = e.motor {
            if self.v > 0.3 {
                self.em_p += (180.0 + self.ww * 14.0) / sr;
                if self.em_p > 1.0 { self.em_p -= 1.0; }
                ex += (TAU * self.em_p).sin() * (0.004 + 0.016 * self.em_t / nm) * (self.v / 3.0).min(1.0);
            }
        }
        if self.crank > 0.0 {
            self.tp += (self.rr * 2.1 + 40.0) / sr;
            if self.tp > 1.0 { self.tp -= 1.0; }
            ex += (self.tp * 2.0 - 1.0) * 0.05 + (TAU * self.tp).sin() * 0.07 + ns * 0.012;
        }

        // Second pipe section, muffler and exhaust body.
        for b in 0..2 {
            let p = &mut self.pipes[b];
            let z = p.b.read(p.i);
            p.b.lp += 0.62 * (z - p.b.lp);
            let mut y = o[b] + v.g2 * p.b.lp;
            p.b.buf[p.i & 1023] = y as f32;
            p.i += 1;
            self.l1[b] += self.lp_a * (y - self.l1[b]);
            self.l2[b] += self.lp_a * (self.l1[b] - self.l2[b]);
            y = self.l2[b];
            self.pr[b] += self.pr_a * (y - self.pr[b]);
            let mut q = y * 0.5 + v.hi * (y - self.pr[b]);
            for j in 0..3 { q += self.peaks[b][j].run(y) * v.pk[j][2] * 1.5; }
            let h = q - self.hx[b] + 0.9962 * self.hy[b]; // removes the steady pressure
            self.hx[b] = q;
            self.hy[b] = h;
            o[b] = (h * v.drv * 0.7).tanh() / v.drv * 1.7;
        }
        let mid = (o[0] + o[1]) * 0.5;
        for b in 0..2 {
            let mut y = (mid + (o[b] - mid) * 0.6) * me + intake * mi + mech * mm + ex * if self.mic == 1 { 1.5 } else { 0.8 };
            if self.mic == 2 {
                self.cab_l[b] += 0.16 * (y - self.cab_l[b]);
                self.cab_m[b] += 0.3 * (self.cab_l[b] - self.cab_m[b]);
                y = self.cab_m[b] * 1.5 + y * 0.06;
            }
            let u = y - self.dx[b] + 0.9975 * self.dy[b];
            self.dx[b] = y;
            self.dy[b] = u;
            o[b] = (u * v.g).tanh();
        }
        self.trace_sample(mid);
        (o[0], o[1])
    }

    /// Collects the sound wave by crank angle, so the picture stands still at any speed.
    #[inline]
    fn trace_sample(&mut self, mid: f64) {
        if self.dps <= 0.0 { return; }
        let bin = ((self.phase * 0.5) as usize).min(359);
        if bin < self.last_bin {
            for j in 0..360 {
                if self.t_n[j] > 0 {
                    self.trace[j] += 0.5 * (self.t_acc[j] / self.t_n[j] as f32 - self.trace[j]);
                    self.t_acc[j] = 0.0;
                    self.t_n[j] = 0;
                }
            }
        }
        self.last_bin = bin;
        self.t_acc[bin] += mid as f32;
        self.t_n[bin] = self.t_n[bin].saturating_add(1);
    }

    pub fn rpm(&self) -> f64 { self.rr }
    pub fn phase(&self) -> f64 { self.phase }
    /// How hard the engine is working, 0 to 1.
    pub fn load(&self) -> f64 { self.fill }

    pub fn status(&self) -> Status {
        Status {
            rpm: self.rr, phase: self.phase, run: self.run, crank: self.crank > 0.0, thr: self.thr,
            brake: if self.demo && self.d_s == 6 { 0.75 } else { self.brake }, map: self.map, net: self.net + self.em_t,
            kw: (self.net * self.w + self.em_t * self.ww * self.ratio(self.gear)) / 1000.0, oil: self.oil,
            gear: if self.sh > 0.0 { self.sh_to } else { self.gear }, kmh: self.v * 3.6, tc: self.tc_on, cut: self.cut, refused: self.refused,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut Sim, secs: f64) -> f64 {
        (0..(secs * 48000.0) as usize).fold(0.0, |m: f64, _| {
            let (l, r) = s.next();
            assert!(l.is_finite() && r.is_finite());
            m.max(l.abs())
        })
    }

    #[test]
    fn every_car_starts_revs_and_drives() {
        for (i, car) in CARS.iter().enumerate() {
            let mut s = Sim::new(48000.0, i);
            s.command(Cmd::Start);
            run(&mut s, 4.0);
            let idle = s.status().rpm;
            assert!(s.status().run && idle > car.idle * 0.9 && idle < car.idle * 1.4, "{} idles at {idle}", car.car);
            s.command(Cmd::Pedals { gas: 1.0, brake: 0.0, clutch: 0.0 });
            assert!(run(&mut s, 2.0) > 0.2, "{} is silent", car.car);
            let top = s.status().rpm;
            assert!(top > car.lim * 0.9 && top < car.lim * 1.03, "{} free revs to {top}", car.car);
            s.command(Cmd::Auto(true));
            run(&mut s, 12.0);
            assert!(s.status().gear >= 2 && s.status().kmh > 90.0, "{}: {:?}", car.car, s.status());
            s.command(Cmd::Pedals { gas: 0.0, brake: 1.0, clutch: 0.0 });
            run(&mut s, 12.0);
            assert!(s.status().kmh < 1.0 && s.status().run);
            s.command(Cmd::Ignition);
            run(&mut s, 4.0);
            assert!(s.status().rpm < 1.0);
        }
    }
}
