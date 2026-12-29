//! The helper programs: Whisper and Llama run as local servers, Piper (or the Windows voice) as a
//! process fed one sentence at a time. They all die with the app.

use super::assets::{dir, find, no_window};
use super::http;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Windows kills every process in this job when the app ends, even if it crashes or is killed,
/// so a 2 GB language model server is never left running.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;

    #[repr(C)]
    #[derive(Default)]
    struct Basic { user_time: i64, job_time: i64, flags: u32, min_ws: usize, max_ws: usize, procs: u32, affinity: usize, priority: u32, scheduling: u32 }
    #[repr(C)]
    #[derive(Default)]
    struct Extended { basic: Basic, io: [u64; 6], proc_mem: usize, job_mem: usize, peak_proc: usize, peak_job: usize }
    extern "system" {
        fn CreateJobObjectW(attrs: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }
    struct Handle(*mut c_void);
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}
    static JOB: OnceLock<Handle> = OnceLock::new();

    pub fn adopt(c: &std::process::Child) {
        let job = JOB.get_or_init(|| unsafe {
            let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            let mut info = Extended::default();
            info.basic.flags = 0x2000; // kill on job close
            SetInformationJobObject(h, 9, &info as *const Extended as *const c_void, std::mem::size_of::<Extended>() as u32);
            Handle(h)
        });
        if !job.0.is_null() {
            unsafe { AssignProcessToJobObject(job.0, c.as_raw_handle() as *mut c_void); }
        }
    }
}

/// A child process that is killed when this is dropped (and by Windows if the app dies first).
pub struct Proc(pub Child);
impl Proc {
    pub fn new(c: Child) -> Proc {
        #[cfg(windows)]
        job::adopt(&c);
        Proc(c)
    }
}
impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn log_file(name: &str) -> Stdio {
    let d = dir().join("logs");
    let _ = std::fs::create_dir_all(&d);
    std::fs::File::create(d.join(format!("{name}.log"))).map(Stdio::from).unwrap_or(Stdio::null())
}

/// Leaves a core free for the engine sound.
fn threads() -> usize { std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(1).clamp(1, 8) }

pub struct Server { _p: Proc, pub port: u16 }

fn wait_healthy(port: u16, path: &str, secs: u64) -> Result<(), String> {
    let until = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < until {
        if let Ok((200, _)) = http::get_text(port, path, Duration::from_secs(2)) { return Ok(()); }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("did not start in time".into())
}

/// Words Whisper should expect, so "E46" and "sport plus" come out right.
pub const VOCAB: &str = "Hey BMW. Sport mode, Sport plus, Comfort. E30 M3, E46 M3, E92 M3, E60 M5, G80 M3, G82 M4, G90 M5, McLaren F1, 850CSi, M760Li, V12 LMR, Williams F1. Launch control, cruise at 80, rev to 6000, shift up, downshift, neutral, traction control.";

pub fn start_whisper() -> Result<Server, String> {
    let exe = find("whisper", "whisper-server.exe").ok_or("Whisper is missing")?;
    let port = http::free_port();
    let p = no_window(Command::new(&exe))
        .current_dir(exe.parent().unwrap())
        .arg("-m").arg(dir().join("models/ggml-base.en.bin"))
        .args(["-t", &threads().to_string(), "--host", "127.0.0.1", "--port", &port.to_string(), "-l", "en", "-nt", "-bo", "1", "-nf", "-ac", "768", "--prompt", VOCAB])
        .stdin(Stdio::null()).stdout(log_file("whisper")).stderr(log_file("whisper-err"))
        .spawn().map_err(|e| format!("Could not start Whisper: {e}"))?;
    let s = Server { _p: Proc::new(p), port };
    wait_healthy(port, "/", 60).map_err(|e| format!("Whisper {e}"))?;
    Ok(s)
}

/// Speech (16 kHz mono) to text.
pub fn transcribe(port: u16, samples: &[f32]) -> Result<String, String> {
    let wav = super::mic::wav(samples);
    let b = "----bmwrevs7d1f";
    let mut body = Vec::with_capacity(wav.len() + 600);
    let field = |body: &mut Vec<u8>, k: &str, v: &str| {
        body.extend(format!("--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes());
    };
    field(&mut body, "response_format", "json");
    field(&mut body, "temperature", "0.0");
    field(&mut body, "prompt", VOCAB);
    body.extend(format!("--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"say.wav\"\r\nContent-Type: audio/wav\r\n\r\n").as_bytes());
    body.extend(&wav);
    body.extend(format!("\r\n--{b}--\r\n").as_bytes());
    let (st, mut r) = http::request(port, "POST", "/inference", &format!("multipart/form-data; boundary={b}"), &body, Duration::from_secs(30))
        .map_err(|e| format!("Whisper: {e}"))?;
    let mut s = String::new();
    r.read_to_string(&mut s).map_err(|e| e.to_string())?;
    if st != 200 { return Err(format!("Whisper answered {st}")); }
    let v: serde_json::Value = serde_json::from_str(&s).map_err(|e| e.to_string())?;
    Ok(v["text"].as_str().unwrap_or("").trim().to_string())
}

pub fn start_llama() -> Result<Server, String> {
    let exe = find("llama", "llama-server.exe").ok_or("Llama is missing")?;
    let port = http::free_port();
    let p = no_window(Command::new(&exe))
        .current_dir(exe.parent().unwrap())
        .arg("-m").arg(dir().join("models/Llama-3.2-3B-Instruct-Q4_K_M.gguf"))
        .args(["-c", "4096", "-np", "1", "-t", &threads().to_string(), "--host", "127.0.0.1", "--port", &port.to_string(), "--no-webui"])
        .stdin(Stdio::null()).stdout(log_file("llama")).stderr(log_file("llama-err"))
        .spawn().map_err(|e| format!("Could not start Llama: {e}"))?;
    let s = Server { _p: Proc::new(p), port };
    wait_healthy(port, "/health", 240).map_err(|e| format!("Llama {e}"))?;
    Ok(s)
}

/// Streams a completion, handing each new piece of text to `on`. Stops early when `stop` is set.
pub fn complete(port: u16, req: &serde_json::Value, stop: &AtomicBool, mut on: impl FnMut(&str)) -> Result<(), String> {
    let body = req.to_string();
    let (st, r) = http::request(port, "POST", "/completion", "application/json", body.as_bytes(), Duration::from_secs(60))
        .map_err(|e| format!("Llama: {e}"))?;
    if st != 200 { return Err(format!("Llama answered {st}")); }
    for line in BufReader::new(r).lines() {
        if stop.load(Ordering::Relaxed) { break; }
        let line = line.map_err(|e| e.to_string())?;
        let Some(data) = line.strip_prefix("data: ") else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else { continue };
        if let Some(t) = v["content"].as_str() { on(t); }
        if v["stop"].as_bool() == Some(true) { break; }
    }
    Ok(())
}

/// Something that turns a sentence into sound.
pub enum Mouth {
    /// Piper: returns the audio so it plays through the app's own mixer.
    Piper { _p: Proc, stdin: ChildStdin, out: BufReader<ChildStdout>, outdir: PathBuf },
    /// The Windows voice: plays by itself and says DONE.
    Windows { _p: Proc, stdin: ChildStdin, out: BufReader<ChildStdout> },
}

pub fn start_piper() -> Result<Mouth, String> {
    let exe = find("piper", "piper.exe").ok_or("Piper is missing")?;
    let config = piper_config()?;
    let outdir = std::env::temp_dir().join(format!("bmw-revs-say-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&outdir);
    let mut c = no_window(Command::new(&exe))
        .current_dir(exe.parent().unwrap())
        .arg("-m").arg(dir().join("models/en_GB-cori-medium.onnx"))
        .arg("-c").arg(&config)
        .arg("-d").arg(&outdir)
        .args(["--length_scale", "0.95", "--sentence_silence", "0.1", "-q"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log_file("piper-err"))
        .spawn().map_err(|e| format!("Could not start Piper: {e}"))?;
    let stdin = c.stdin.take().unwrap();
    let out = BufReader::new(c.stdout.take().unwrap());
    Ok(Mouth::Piper { _p: Proc::new(c), stdin, out, outdir })
}

/// The voice settings, minus the five two-letter vowel sounds newer voice files list: the Windows
/// Piper build refuses them, and never makes them anyway (it spells them with two letters).
fn piper_config() -> Result<PathBuf, String> {
    let src = dir().join("models/en_GB-cori-medium.onnx.json");
    let out = dir().join("models/en_GB-cori-medium.piper.json");
    let text = std::fs::read_to_string(&src).map_err(|e| format!("Voice settings: {e}"))?;
    let mut j: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("Voice settings: {e}"))?;
    if let Some(m) = j["phoneme_id_map"].as_object_mut() {
        m.retain(|k, _| k.chars().count() == 1);
    }
    std::fs::write(&out, j.to_string()).map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn start_windows_voice() -> Result<Mouth, String> {
    let script = write_script("say.ps1", include_str!("say.ps1"))?;
    let mut c = no_window(Command::new("powershell"))
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log_file("say-err"))
        .spawn().map_err(|e| format!("Could not start the Windows voice: {e}"))?;
    let stdin = c.stdin.take().unwrap();
    let mut out = BufReader::new(c.stdout.take().unwrap());
    let mut l = String::new();
    out.read_line(&mut l).map_err(|e| e.to_string())?;
    if !l.starts_with("READY") { return Err("The Windows voice did not start".into()); }
    Ok(Mouth::Windows { _p: Proc::new(c), stdin, out })
}

impl Mouth {
    /// Piper returns (samples, rate); the Windows voice returns once it has finished speaking.
    pub fn say(&mut self, text: &str) -> Result<Option<(Vec<f32>, u32)>, String> {
        let line = text.replace(['\n', '\r'], " ");
        match self {
            Mouth::Piper { stdin, out, .. } => {
                writeln!(stdin, "{line}").and_then(|_| stdin.flush()).map_err(|e| format!("Piper: {e}"))?;
                let mut path = String::new();
                if out.read_line(&mut path).map_err(|e| e.to_string())? == 0 { return Err("Piper stopped".into()); }
                let path = PathBuf::from(path.trim());
                let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(&path);
                Ok(Some(read_wav(&bytes).ok_or("Piper made an unreadable file")?))
            }
            Mouth::Windows { stdin, out, .. } => {
                writeln!(stdin, "{line}").and_then(|_| stdin.flush()).map_err(|e| e.to_string())?;
                let mut l = String::new();
                out.read_line(&mut l).map_err(|e| e.to_string())?;
                Ok(None)
            }
        }
    }
}
impl Drop for Mouth {
    fn drop(&mut self) {
        if let Mouth::Piper { outdir, .. } = self { let _ = std::fs::remove_dir_all(outdir); }
    }
}

/// Mono 16-bit PCM WAV to samples.
fn read_wav(b: &[u8]) -> Option<(Vec<f32>, u32)> {
    if b.len() < 44 || &b[0..4] != b"RIFF" { return None; }
    let (mut i, mut rate, mut ch) = (12, 22050u32, 1usize);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().ok()?) as usize;
        let body = &b[i + 8..(i + 8 + n).min(b.len())];
        if id == b"fmt " && body.len() >= 16 {
            ch = u16::from_le_bytes([body[2], body[3]]) as usize;
            rate = u32::from_le_bytes(body[4..8].try_into().ok()?);
        } else if id == b"data" {
            let s: Vec<f32> = body.chunks_exact(2 * ch.max(1)).map(|f| i16::from_le_bytes([f[0], f[1]]) as f32 / 32768.0).collect();
            return Some((s, rate));
        }
        i += 8 + n + (n & 1);
    }
    None
}

/// Writes a bundled script next to the downloads, where PowerShell can run it.
pub fn write_script(name: &str, text: &str) -> Result<PathBuf, String> {
    let d = dir().join("scripts");
    std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    let p = d.join(name);
    // A byte-order mark keeps Windows PowerShell 5 reading it as UTF-8.
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend(text.as_bytes());
    std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
    Ok(p)
}

/// The "Hey BMW" listener. Lines arrive on the returned receiver.
pub fn start_wake(phrases: Option<&[String]>) -> Result<(Proc, std::sync::mpsc::Receiver<String>), String> {
    let script = write_script("wake.ps1", include_str!("wake.ps1"))?;
    let mut c = no_window(Command::new("powershell"));
    c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script);
    c.arg("-Parent").arg(std::process::id().to_string());
    if let Some(list) = phrases {
        let f = dir().join("scripts").join("phrases.txt");
        std::fs::write(&f, list.join("\n")).map_err(|e| e.to_string())?;
        c.arg("-Phrases").arg(f);
    }
    let mut child = c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(log_file("wake-err"))
        .spawn().map_err(|e| format!("Could not start Windows speech recognition: {e}"))?;
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines() {
            let Ok(l) = l else { break };
            if tx.send(l).is_err() { break; }
        }
    });
    Ok((Proc::new(child), rx))
}
