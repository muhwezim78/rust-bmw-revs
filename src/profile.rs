//! What the car remembers between sessions: who you are, your favourite car, your settings, and
//! your times in each car. Kept as JSON in `%LOCALAPPDATA%\bmw-revs\profile.json`.

use crate::cars::CARS;
use serde_json::{json, Value};
use std::path::PathBuf;

/// Your times in one car.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Records {
    /// Seconds from standstill.
    pub best100: Option<f64>,
    pub best200: Option<f64>,
    /// km/h
    pub top: f64,
    pub km: f64,
    pub runs: u32,
}

/// The settings put back next time.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved { pub car: usize, pub mode: usize, pub volume: i32, pub auto: bool, pub tc: bool, pub mic: usize, pub place: usize, pub bass: usize }
impl Default for Saved {
    fn default() -> Self { Saved { car: 1, mode: 0, volume: 80, auto: false, tc: true, mic: 0, place: 0, bass: 1 } }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: Option<String>,
    pub favourite: Option<usize>,
    pub saved: Saved,
    /// In the order of `CARS`.
    pub cars: Vec<Records>,
    /// Set once the car has introduced itself.
    pub met: bool,
}
impl Default for Profile {
    fn default() -> Self { Profile { name: None, favourite: None, saved: Saved::default(), cars: vec![Records::default(); CARS.len()], met: false } }
}

/// `BMW_PROFILE`, or `%LOCALAPPDATA%\bmw-revs\profile.json`.
pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("BMW_PROFILE") { return PathBuf::from(p); }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bmw-revs").join("profile.json")
}

/// Cars are stored by name, so adding or reordering cars never mixes up anyone's times.
fn car_index(name: &str) -> Option<usize> { CARS.iter().position(|c| c.car == name) }

impl Profile {
    pub fn to_json(&self) -> Value {
        let cars: serde_json::Map<String, Value> = self.cars.iter().zip(CARS.iter())
            .filter(|(r, _)| **r != Records::default())
            .map(|(r, c)| (c.car.to_string(), json!({ "best100": r.best100, "best200": r.best200, "top": r.top, "km": r.km, "runs": r.runs })))
            .collect();
        let s = &self.saved;
        json!({
            "name": self.name, "favourite": self.favourite.map(|i| CARS[i].car), "met": self.met,
            "settings": { "car": CARS[s.car].car, "mode": s.mode, "volume": s.volume, "auto": s.auto, "traction": s.tc, "mic": s.mic, "place": s.place, "bass": s.bass },
            "cars": cars,
        })
    }

    pub fn from_json(v: &Value) -> Profile {
        let mut p = Profile::default();
        p.name = v["name"].as_str().map(String::from).filter(|n| !n.is_empty());
        p.favourite = v["favourite"].as_str().and_then(car_index);
        p.met = v["met"].as_bool().unwrap_or(false);
        let s = &v["settings"];
        let d = Saved::default();
        let small = |k: &str, max: usize, d: usize| s[k].as_u64().map(|n| n as usize).filter(|n| *n < max).unwrap_or(d);
        p.saved = Saved {
            car: s["car"].as_str().and_then(car_index).unwrap_or(d.car),
            mode: small("mode", 3, d.mode),
            volume: s["volume"].as_i64().map(|n| n.clamp(0, 100) as i32).unwrap_or(d.volume),
            auto: s["auto"].as_bool().unwrap_or(d.auto),
            tc: s["traction"].as_bool().unwrap_or(d.tc),
            mic: small("mic", 3, d.mic),
            place: small("place", 3, d.place),
            bass: small("bass", 3, d.bass),
        };
        if let Some(cars) = v["cars"].as_object() {
            for (name, r) in cars {
                let Some(i) = car_index(name) else { continue };
                let pos = |k: &str| r[k].as_f64().filter(|x| x.is_finite() && *x > 0.0);
                p.cars[i] = Records { best100: pos("best100"), best200: pos("best200"), top: pos("top").unwrap_or(0.0), km: pos("km").unwrap_or(0.0), runs: r["runs"].as_u64().unwrap_or(0) as u32 };
            }
        }
        p
    }

    /// Reads the profile; a missing or broken file gives a fresh one (a broken one is kept aside).
    pub fn load() -> Profile {
        let p = path();
        let Ok(text) = std::fs::read_to_string(&p) else { return Profile::default() };
        match serde_json::from_str::<Value>(&text) {
            Ok(v) => Profile::from_json(&v),
            Err(_) => {
                let _ = std::fs::rename(&p, p.with_extension("broken.json"));
                Profile::default()
            }
        }
    }

    /// Writes it whole to a temporary file first, so a crash never leaves half a profile.
    pub fn save(&self) -> std::io::Result<()> {
        let p = path();
        if let Some(d) = p.parent() { std::fs::create_dir_all(d)?; }
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&self.to_json()).unwrap_or_default())?;
        std::fs::rename(tmp, p)
    }

    /// The best 0-100 time across all cars: (car, seconds).
    pub fn quickest(&self) -> Option<(usize, f64)> {
        self.cars.iter().enumerate().filter_map(|(i, r)| r.best100.map(|t| (i, t))).min_by(|a, b| a.1.total_cmp(&b.1))
    }
}

/// A run from standstill, timed to 100 and 200 km/h whatever is driving: keys or voice.
#[derive(Default)]
pub struct Stopwatch {
    /// Stopped and ready to time the next run.
    armed: bool,
    car: usize,
    /// Seconds since the car started moving.
    pub t: Option<f64>,
    hit100: bool,
    hit200: bool,
}

/// A time just set.
#[derive(Debug, PartialEq)]
pub struct Lap { pub car: usize, pub to: u32, pub secs: f64, pub previous: Option<f64> }

impl Stopwatch {
    /// One frame of `dt` seconds. Braking, a car change or auto-drive spoil the run.
    pub fn tick(&mut self, p: &mut Profile, car: usize, kmh: f64, brake: f64, demo: bool, dt: f64) -> Option<Lap> {
        let r = &mut p.cars[car];
        if !demo {
            r.km += kmh / 3600.0 * dt;
            r.top = r.top.max(kmh);
        }
        if kmh < 0.5 {
            *self = Stopwatch { armed: true, car, ..Default::default() };
            return None;
        }
        if !self.armed || demo || brake > 0.1 || car != self.car {
            self.armed = false;
            return None;
        }
        let t = self.t.get_or_insert(0.0);
        *t += dt;
        let secs = (*t * 100.0).round() / 100.0;
        let mut lap = None;
        if kmh >= 100.0 && !self.hit100 {
            self.hit100 = true;
            r.runs += 1;
            lap = Some(Lap { car, to: 100, secs, previous: r.best100 });
            if r.best100.is_none_or(|b| secs < b) { r.best100 = Some(secs); }
        } else if kmh >= 200.0 && !self.hit200 {
            self.hit200 = true;
            lap = Some(Lap { car, to: 200, secs, previous: r.best200 });
            if r.best200.is_none_or(|b| secs < b) { r.best200 = Some(secs); }
            self.armed = false;
        }
        lap
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_everything_between_sessions() {
        let mut p = Profile { name: Some("Mark".into()), favourite: Some(7), met: true, ..Default::default() };
        p.saved = Saved { car: 6, mode: 2, volume: 55, auto: true, tc: false, mic: 2, place: 1, bass: 2 };
        p.cars[7] = Records { best100: Some(3.42), best200: Some(9.8), top: 301.5, km: 12.25, runs: 4 };
        let back = Profile::from_json(&serde_json::from_str(&p.to_json().to_string()).unwrap());
        assert_eq!(back, p);
        assert_eq!(Profile::from_json(&json!({"settings": {"car": "No Such Car", "mode": 9}})), Profile::default());
    }

    #[test]
    fn saves_and_loads_the_file() {
        let dir = std::env::temp_dir().join(format!("bmw-profile-test-{}", std::process::id()));
        let file = dir.join("profile.json");
        std::env::set_var("BMW_PROFILE", &file);
        let mut p = Profile { name: Some("Mark".into()), ..Default::default() };
        p.cars[0].best100 = Some(6.1);
        p.save().unwrap();
        assert_eq!(Profile::load(), p);
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(Profile::load(), Profile::default(), "a broken file starts fresh");
        assert!(file.with_extension("broken.json").exists(), "and is kept aside");
        std::env::remove_var("BMW_PROFILE");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn times_runs_from_standstill() {
        let mut p = Profile::default();
        let mut w = Stopwatch::default();
        let dt = 0.025;
        assert_eq!(w.tick(&mut p, 1, 0.0, 0.0, false, dt), None);
        let mut laps = vec![];
        let mut kmh = 0.0;
        for _ in 0..2000 {
            kmh += 20.0 * dt; // 0-100 in 5 s
            if let Some(l) = w.tick(&mut p, 1, kmh, 0.0, false, dt) { laps.push(l); }
        }
        assert_eq!(laps.len(), 2);
        assert!((laps[0].secs - 5.0).abs() < 0.06 && laps[0].previous.is_none(), "{laps:?}");
        assert!((laps[1].secs - 10.0).abs() < 0.06, "{laps:?}");
        assert_eq!(p.cars[1].runs, 1);
        // Braking on the way spoils the next run.
        w.tick(&mut p, 1, 0.0, 0.0, false, dt);
        let mut spoiled = false;
        for k in 0..400 {
            let brake = if k == 10 { 1.0 } else { 0.0 };
            spoiled |= w.tick(&mut p, 1, 1.0 + k as f64, brake, false, dt).is_some();
        }
        assert!(!spoiled);
        assert!(p.cars[1].km > 1.0 && p.cars[1].top >= 399.0);
    }
}
