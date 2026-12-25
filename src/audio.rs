//! Sound card output. The simulator lives in the audio callback; the screen talks to it by messages.

use crate::fx::Fx;
use crate::sim::{Cmd, Sim, Status};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

pub enum Msg {
    Sim(Cmd),
    Volume(f64),
    Place(usize),
    Bass(usize),
    Record(bool),
}

/// What the screen shows.
#[derive(Clone, Copy)]
pub struct View {
    pub st: Status,
    pub trace: [f32; 360],
}
impl Default for View {
    fn default() -> Self {
        View { st: Status { map: 1.0, oil: 20.0, ..Default::default() }, trace: [0.0; 360] }
    }
}

pub struct Audio {
    _stream: cpal::Stream,
    pub tx: Sender<Msg>,
    pub view: Arc<Mutex<View>>,
    /// Recorded stereo samples.
    pub take: Arc<Mutex<Vec<f32>>>,
    /// Set when the speakers go away.
    pub lost: Arc<AtomicBool>,
    pub rate: u32,
    pub device: String,
}

struct Player {
    sim: Sim,
    fx: Fx,
    rx: Receiver<Msg>,
    view: Arc<Mutex<View>>,
    take: Arc<Mutex<Vec<f32>>>,
    recording: bool,
    chunk: Vec<f32>,
}

impl Player {
    fn fill(&mut self, frames: usize) -> &[f32] {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Sim(c) => self.sim.command(c),
                Msg::Volume(v) => self.fx.volume = v,
                Msg::Place(p) => self.fx.set_place(p),
                Msg::Bass(b) => self.fx.bass = b,
                Msg::Record(on) => self.recording = on,
            }
        }
        self.chunk.clear();
        for _ in 0..frames {
            let dry = self.sim.next();
            let (l, r) = self.fx.run(dry, self.sim.rpm(), self.sim.phase(), self.sim.load());
            self.chunk.push(l);
            self.chunk.push(r);
        }
        if self.recording {
            if let Ok(mut t) = self.take.lock() {
                t.extend_from_slice(&self.chunk);
            }
        }
        // Never wait for the screen: skip an update rather than risk a gap in the sound.
        if let Ok(mut v) = self.view.try_lock() {
            *v = View { st: self.sim.status(), trace: self.sim.trace };
        }
        &self.chunk
    }
}

pub fn open(car: usize) -> Result<Audio, String> {
    let dev = cpal::default_host().default_output_device().ok_or("No speakers or headphones found. Plug some in and try again.")?;
    let device = dev.name().unwrap_or_else(|_| "default output".into());
    let cfg = dev.default_output_config().map_err(|e| format!("Cannot use {device}: {e}"))?;
    let rate = cfg.sample_rate().0;
    let (tx, rx) = channel();
    let view = Arc::new(Mutex::new(View::default()));
    let take = Arc::new(Mutex::new(Vec::new()));
    let lost = Arc::new(AtomicBool::new(false));
    let player = Player {
        sim: Sim::new(rate as f64, car), fx: Fx::new(rate as f64), rx,
        view: view.clone(), take: take.clone(), recording: false, chunk: Vec::with_capacity(16384),
    };
    let format = cfg.sample_format();
    let cfg: cpal::StreamConfig = cfg.into();
    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(&dev, &cfg, player, lost.clone()),
        cpal::SampleFormat::I16 => build::<i16>(&dev, &cfg, player, lost.clone()),
        cpal::SampleFormat::I32 => build::<i32>(&dev, &cfg, player, lost.clone()),
        f => return Err(format!("{device} uses a sound format this program does not know ({f})")),
    }
    .map_err(|e| format!("Cannot open {device}: {e}"))?;
    stream.play().map_err(|e| format!("Cannot start {device}: {e}"))?;
    Ok(Audio { _stream: stream, tx, view, take, lost, rate, device })
}

fn build<T: cpal::SizedSample + cpal::FromSample<f32>>(
    dev: &cpal::Device, cfg: &cpal::StreamConfig, mut player: Player, lost: Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    let ch = cfg.channels as usize;
    dev.build_output_stream(
        cfg,
        move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
            let s = player.fill(out.len() / ch);
            for (frame, lr) in out.chunks_mut(ch).zip(s.chunks(2)) {
                for (c, o) in frame.iter_mut().enumerate() {
                    *o = T::from_sample(match (ch, c) {
                        (1, _) => (lr[0] + lr[1]) * 0.5,
                        (_, 0) => lr[0],
                        (_, 1) => lr[1],
                        _ => 0.0,
                    });
                }
            }
        },
        move |_| lost.store(true, Ordering::Relaxed),
        None,
    )
}

/// Saves stereo samples as an ordinary 16-bit WAV file.
pub fn save_wav(path: &std::path::Path, rate: u32, s: &[f32]) -> std::io::Result<()> {
    let n = (s.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + s.len() * 2);
    b.extend(b"RIFF");
    b.extend((36 + n).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes()); // plain samples
    b.extend(2u16.to_le_bytes()); // stereo
    b.extend(rate.to_le_bytes());
    b.extend((rate * 4).to_le_bytes());
    b.extend(4u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(n.to_le_bytes());
    for v in s {
        b.extend(((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    std::fs::write(path, b)
}
