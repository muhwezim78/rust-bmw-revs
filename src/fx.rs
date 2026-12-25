//! What happens after the engine: bass, the space around the car, volume and a limiter.

use std::f64::consts::TAU;

pub const PLACES: [&str; 3] = ["Open road", "Garage", "Tunnel"];
pub const BASS: [&str; 3] = ["Stock", "Big", "Huge"];

struct Comb { buf: Vec<f64>, i: usize, fb: f64, lp: f64, gain: f64 }
struct AllPass { buf: Vec<f64>, i: usize }

const COMBS: [f64; 8] = [1116.0, 1188.0, 1277.0, 1356.0, 1422.0, 1491.0, 1557.0, 1617.0];
const PASSES: [f64; 4] = [556.0, 441.0, 341.0, 225.0];

pub struct Fx {
    sr: f64,
    pub volume: f64,
    vol: f64,
    pub bass: usize,
    bass_now: f64,
    wet: f64,
    wet_now: f64,
    combs: [Vec<Comb>; 2],
    passes: [Vec<AllPass>; 2],
    pre: Vec<f64>,
    pre_i: usize,
    low: [f64; 2],
    low2: [f64; 2],
    sub_env: f64,
    env: f64,
    attack: f64,
    release: f64,
}

impl Fx {
    pub fn new(sr: f64) -> Self {
        let len = |n: f64, ch: usize| ((n + 23.0 * ch as f64) * sr / 44100.0) as usize;
        let mut fx = Fx {
            sr, volume: 0.8, vol: 0.0, bass: 1, bass_now: 0.0, wet: 0.0, wet_now: 0.0,
            combs: [0, 1].map(|c| COMBS.iter().map(|&n| Comb { buf: vec![0.0; len(n, c)], i: 0, fb: 0.0, lp: 0.0, gain: 0.0 }).collect()),
            passes: [0, 1].map(|c| PASSES.iter().map(|&n| AllPass { buf: vec![0.0; len(n, c)], i: 0 }).collect()),
            pre: vec![0.0; (0.012 * sr) as usize], pre_i: 0, low: [0.0; 2], low2: [0.0; 2], sub_env: 0.0,
            env: 0.0, attack: 1.0 - (-1.0 / (0.003 * sr)).exp(), release: 1.0 - (-1.0 / (0.12 * sr)).exp(),
        };
        fx.set_place(0);
        fx
    }

    pub fn set_place(&mut self, place: usize) {
        let (seconds, wet) = [(0.6, 0.16), (1.5, 0.32), (4.2, 0.5)][place];
        self.wet = wet;
        for c in self.combs.iter_mut().flatten() {
            c.fb = 10f64.powf(-3.0 * c.buf.len() as f64 / (self.sr * seconds));
            c.gain = ((1.0 - c.fb * c.fb) / 8.0).sqrt();
        }
    }

    /// Bass that turns with the crank. Of the engine's own half-orders (rpm/120 and its multiples) it
    /// plays the ones that land around 35 to 100 Hz, so the pitch always belongs to the engine.
    fn sub(rpm: f64, phase: f64) -> f64 {
        let base = rpm / 120.0;
        if base < 1.0 { return 0.0; }
        let (mut sum, mut power) = (0.0, 0.0);
        for k in 1..=12 {
            let d = (base * k as f64 / 58.0).log2() / 0.6;
            if d.abs() > 2.2 { continue; }
            let w = (-d * d).exp();
            sum += w * (TAU * phase / 720.0 * k as f64 + k as f64 * 1.3).sin();
            power += w * w;
        }
        if power > 0.0 { sum / power.max(0.25).sqrt() } else { 0.0 }
    }

    /// `load` is how hard the engine is working, 0 to 1.
    pub fn run(&mut self, dry: (f64, f64), rpm: f64, phase: f64, load: f64) -> (f32, f32) {
        let ease = 6.0 / self.sr;
        self.bass_now += ([0.0, 1.0, 1.9][self.bass] - self.bass_now) * ease;
        self.vol += (self.volume - self.vol) * ease * 4.0;
        self.wet_now += (self.wet - self.wet_now) * ease;
        self.sub_env += (load - self.sub_env) * 25.0 / self.sr;

        let x = [dry.0, dry.1];
        let sub = Self::sub(rpm, phase) * (0.05 + 0.27 * self.sub_env);
        let a = 1.0 - (-TAU * 125.0 / self.sr).exp();
        let mut y = [0.0; 2];
        for b in 0..2 {
            self.low[b] += a * (x[b] - self.low[b]);
            self.low2[b] += a * (self.low[b] - self.low2[b]);
            // Driving the bass a little adds overtones, so it still comes through on small speakers.
            let deep = (self.low2[b] * 1.5 + sub) * self.bass_now;
            y[b] = x[b] + (deep * 1.8).tanh() / 1.5;
        }

        // Space: a short delay, then echoes that build into a tail.
        let send = std::mem::replace(&mut self.pre[self.pre_i], (y[0] + y[1]) * 0.5);
        self.pre_i = (self.pre_i + 1) % self.pre.len();
        for ch in 0..2 {
            let mut t = 0.0;
            for c in &mut self.combs[ch] {
                let out = c.buf[c.i];
                c.lp += 0.65 * (out - c.lp);
                c.buf[c.i] = send * c.gain + c.lp * c.fb;
                c.i = (c.i + 1) % c.buf.len();
                t += out;
            }
            for p in &mut self.passes[ch] {
                let out = p.buf[p.i];
                let v = t + out * 0.5;
                p.buf[p.i] = v;
                p.i = (p.i + 1) % p.buf.len();
                t = out - v * 0.5;
            }
            y[ch] += t * self.wet_now;
        }

        // Limiter: turns loud parts down instead of clipping them.
        const LIMIT: f64 = 0.45;
        let peak = y[0].abs().max(y[1].abs());
        self.env += (peak - self.env) * if peak > self.env { self.attack } else { self.release };
        let g = 1.35 * if self.env > LIMIT { (LIMIT / self.env).powf(0.8) } else { 1.0 };
        let out = |v: f64| {
            let v = v * g;
            let v = if v.abs() < 0.8 { v } else { v.signum() * (0.8 + 0.19 * ((v.abs() - 0.8) / 0.19).tanh()) };
            (v * self.vol) as f32
        };
        (out(y[0]), out(y[1]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_clips_at_full_volume_and_huge_bass() {
        let mut fx = Fx::new(48000.0);
        fx.volume = 1.0;
        fx.bass = 2;
        fx.set_place(2);
        for rpm in [0.0, 800.0, 3000.0, 8000.0] {
            for i in 0..48000 {
                let t = i as f64 / 48000.0;
                let s = (TAU * 600.0 * t).sin();
                let (l, r) = fx.run((s, -s), rpm, (t * rpm * 6.0) % 720.0, 1.0);
                assert!(l.abs() <= 1.0 && r.abs() <= 1.0);
            }
        }
    }
}
