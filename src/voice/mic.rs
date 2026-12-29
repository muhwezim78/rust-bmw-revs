//! The microphone, turned into 16 kHz mono and kept in a rolling buffer, so an utterance can be
//! taken from just before the moment the wake word was heard.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{Arc, Mutex};

pub const RATE: usize = 16000;
const KEEP: usize = RATE * 30;

pub struct Ring {
    buf: Vec<f32>,
    /// Samples written since the start.
    pub total: u64,
    acc: f64,
    acc_n: f64,
    pos: f64,
}

impl Ring {
    fn push(&mut self, x: f32) {
        let i = (self.total % KEEP as u64) as usize;
        if self.buf.len() < KEEP { self.buf.push(x); } else { self.buf[i] = x; }
        self.total += 1;
    }
    /// Samples from `from` (an absolute count) up to now; older ones are gone.
    pub fn since(&self, from: u64) -> Vec<f32> {
        let from = from.max(self.total.saturating_sub(self.buf.len() as u64));
        (from..self.total).map(|k| self.buf[(k % KEEP as u64) as usize]).collect()
    }
}

pub struct Mic {
    _stream: cpal::Stream,
    pub ring: Arc<Mutex<Ring>>,
}

pub fn open() -> Result<Mic, String> {
    let dev = cpal::default_host().default_input_device().ok_or("No microphone found")?;
    let name = dev.name().unwrap_or_else(|_| "microphone".into());
    let cfg = dev.default_input_config().map_err(|e| format!("Cannot use {name}: {e}"))?;
    let ch = cfg.channels() as usize;
    let rate = cfg.sample_rate().0 as f64;
    let ring = Arc::new(Mutex::new(Ring { buf: Vec::with_capacity(KEEP), total: 0, acc: 0.0, acc_n: 0.0, pos: 0.0 }));
    let step = rate / RATE as f64;
    let r2 = ring.clone();
    // Averages the input over each output sample: a crude low-pass that is plenty for speech.
    let push = move |frames: &mut dyn Iterator<Item = f32>| {
        let Ok(mut r) = r2.lock() else { return };
        for x in frames {
            r.acc += x as f64;
            r.acc_n += 1.0;
            r.pos += 1.0;
            if r.pos >= step {
                r.pos -= step;
                let v = (r.acc / r.acc_n) as f32;
                r.acc = 0.0;
                r.acc_n = 0.0;
                r.push(v);
            }
        }
    };
    let format = cfg.sample_format();
    let cfg: cpal::StreamConfig = cfg.into();
    let err = |_| {};
    let stream = match format {
        cpal::SampleFormat::F32 => {
            let push = push;
            dev.build_input_stream(&cfg, move |d: &[f32], _: &_| push(&mut d.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32)), err, None)
        }
        cpal::SampleFormat::I16 => {
            let push = push;
            dev.build_input_stream(&cfg, move |d: &[i16], _: &_| push(&mut d.chunks(ch).map(|f| f.iter().map(|&s| s as f32 / 32768.0).sum::<f32>() / ch as f32)), err, None)
        }
        f => return Err(format!("{name} uses a sound format this program does not know ({f})")),
    }
    .map_err(|e| format!("Cannot open {name}: {e}"))?;
    stream.play().map_err(|e| format!("Cannot start {name}: {e}"))?;
    Ok(Mic { _stream: stream, ring })
}

/// Root mean square level of some samples.
pub fn rms(s: &[f32]) -> f32 {
    if s.is_empty() { return 0.0; }
    (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
}

/// 16-bit mono WAV bytes, for Whisper.
pub fn wav(s: &[f32]) -> Vec<u8> {
    let n = (s.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + s.len() * 2);
    b.extend(b"RIFF");
    b.extend((36 + n).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend((RATE as u32).to_le_bytes());
    b.extend((RATE as u32 * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(n.to_le_bytes());
    // Bring quiet speech up to a good level before Whisper hears it.
    let peak = s.iter().fold(0.0f32, |a, x| a.max(x.abs())).max(1e-4);
    let g = (0.7 / peak).min(20.0);
    for v in s {
        b.extend((((v * g).clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    b
}
