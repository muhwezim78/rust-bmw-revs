//! The voice's programs and models: where they come from, and fetching them on first run.
//!
//! Everything is pinned to an exact release or commit and checked by SHA-256, so every machine
//! gets the same files. Downloads use the `curl.exe` and `tar.exe` that ship with Windows 10 and 11.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part { Ears, Llm, Voice }

pub struct Asset {
    pub name: &'static str,
    pub part: Part,
    pub url: &'static str,
    pub sha: &'static str,
    pub size: u64,
    /// Where it lives inside the voice folder; zips are unpacked into this folder.
    pub path: &'static str,
    pub zip: bool,
}

/// In download order: the small things first, so speech works while the big model is still coming.
pub const ASSETS: &[Asset] = &[
    Asset {
        name: "speech recogniser", part: Part::Ears, zip: true, path: "whisper", size: 9_168_428,
        url: "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip",
        sha: "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b",
    },
    Asset {
        name: "Whisper base.en model", part: Part::Ears, zip: false, path: "models/ggml-base.en.bin", size: 147_964_211,
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.en.bin",
        sha: "a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002",
    },
    Asset {
        name: "Piper speech engine", part: Part::Voice, zip: true, path: "piper", size: 22_477_236,
        url: "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_windows_amd64.zip",
        sha: "f3c58906402b24f3a96d92145f58acba6d86c9b5db896d207f78dc80811efcea",
    },
    Asset {
        name: "British voice (Cori)", part: Part::Voice, zip: false, path: "models/en_GB-cori-medium.onnx", size: 63_221_984,
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/b35e8d70c72a6e090b48d2886a80bce91d8a9593/en/en_GB/cori/medium/en_GB-cori-medium.onnx",
        sha: "2e0a55e140de672aa19b182602b407607bd2e6c35fc6020c0b1516053c02e995",
    },
    Asset {
        name: "British voice settings", part: Part::Voice, zip: false, path: "models/en_GB-cori-medium.onnx.json", size: 6_354,
        url: "https://huggingface.co/rhasspy/piper-voices/resolve/b35e8d70c72a6e090b48d2886a80bce91d8a9593/en/en_GB/cori/medium/en_GB-cori-medium.onnx.json",
        sha: "7204f5ead17759278419129290e51ebb414f09f7ac6cd0e567532592956bbbac",
    },
    Asset {
        name: "language model server", part: Part::Llm, zip: true, path: "llama", size: 27_821_078,
        url: "https://github.com/ggml-org/llama.cpp/releases/download/b13800/llama-b13800-bin-win-cpu-x64.zip",
        sha: "a019e2390e76e5dcc7a09d851feff3f2cd707192878ac02ccdea655294060822",
    },
    Asset {
        name: "Llama 3.2 3B model", part: Part::Llm, zip: false, path: "models/Llama-3.2-3B-Instruct-Q4_K_M.gguf", size: 2_019_377_696,
        url: "https://huggingface.co/bartowski/Llama-3.2-3B-Instruct-GGUF/resolve/5ab33fa94d1d04e903623ae72c95d1696f09f9e8/Llama-3.2-3B-Instruct-Q4_K_M.gguf",
        sha: "6c1a2b41161032677be168d354123594c0e6e67d2b9227c84f296ad037c728ff",
    },
];

/// The voice folder: `BMW_VOICE_DIR`, or `%LOCALAPPDATA%\bmw-revs\voice`.
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("BMW_VOICE_DIR") { return PathBuf::from(d); }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("bmw-revs").join("voice")
}

/// A marker written once a file has passed its check, so the 2 GB model is hashed only once.
fn marker(a: &Asset) -> PathBuf { dir().join("ok").join(&a.sha[..16]) }

pub fn have(a: &Asset) -> bool { marker(a).exists() && dir().join(a.path).exists() }
pub fn have_part(p: Part) -> bool { ASSETS.iter().filter(|a| a.part == p).all(have) }

/// Finds a program anywhere inside an unpacked folder (zips differ in layout).
pub fn find(sub: &str, exe: &str) -> Option<PathBuf> {
    fn walk(d: &Path, exe: &str, depth: u32) -> Option<PathBuf> {
        let mut dirs = vec![];
        for e in std::fs::read_dir(d).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() { dirs.push(p); } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(exe)) { return Some(p); }
        }
        if depth == 0 { return None; }
        dirs.iter().find_map(|d| walk(d, exe, depth - 1))
    }
    walk(&dir().join(sub), exe, 3)
}

/// What the download is doing, for the screen.
#[derive(Default, Clone)]
pub struct Progress {
    pub what: String,
    pub done: u64,
    pub total: u64,
    pub error: Option<String>,
    pub finished: bool,
}

/// How much is still to fetch, in bytes.
pub fn missing_bytes() -> u64 { ASSETS.iter().filter(|a| !have(a)).map(|a| a.size).sum() }

fn sha_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 { break; }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn system_tool(name: &str) -> PathBuf {
    // Use the Windows copies: Git's tar cannot unpack zips.
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let p = sys.join("System32").join(name);
    if p.exists() { p } else { PathBuf::from(name) }
}

/// Fetches and checks one asset. `on` is told how many bytes of it have arrived.
fn fetch(a: &Asset, mut on: impl FnMut(u64)) -> Result<(), String> {
    let root = dir();
    let target = root.join(a.path);
    let part = root.join("downloads").join(format!("{}.part", &a.sha[..16]));
    std::fs::create_dir_all(part.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(root.join("ok")).map_err(|e| e.to_string())?;

    // A file that is already there and whole (for example copied by hand) only needs its check.
    let ready = if a.zip { None } else { Some(target.clone()) };
    let have_whole = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.len() == a.size);
    let src = match ready {
        Some(t) if have_whole(&t) => t,
        _ => {
            if !have_whole(&part) {
                let mut child = no_window(Command::new(system_tool("curl.exe")))
                    .args(["-sSfL", "--retry", "5", "--retry-delay", "3", "-C", "-", "-o"])
                    .arg(&part)
                    .arg(a.url)
                    .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("Could not run curl to download {}: {e}", a.name))?;
                loop {
                    on(std::fs::metadata(&part).map_or(0, |m| m.len()));
                    if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
                        if !st.success() {
                            let mut err = String::new();
                            if let Some(mut e) = child.stderr.take() { let _ = e.read_to_string(&mut err); }
                            return Err(format!("Download of {} failed: {}", a.name, err.trim()));
                        }
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            part.clone()
        }
    };
    on(a.size);
    let sha = sha_file(&src).map_err(|e| e.to_string())?;
    if sha != a.sha {
        let _ = std::fs::remove_file(&src);
        return Err(format!("{} did not match its checksum, so it was thrown away. Run again to retry.", a.name));
    }
    if a.zip {
        let _ = std::fs::remove_dir_all(&target);
        std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        let st = no_window(Command::new(system_tool("tar.exe")))
            .arg("-xf").arg(&src).arg("-C").arg(&target)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .status().map_err(|e| format!("Could not unpack {}: {e}", a.name))?;
        if !st.success() { return Err(format!("Could not unpack {}", a.name)); }
        let _ = std::fs::remove_file(&src);
    } else if src != target {
        std::fs::create_dir_all(target.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::rename(&src, &target).map_err(|e| e.to_string())?;
    }
    std::fs::write(marker(a), a.name).map_err(|e| e.to_string())?;
    Ok(())
}

/// Downloads everything still missing, in order, telling `progress` and calling `ready` as each part completes.
pub fn fetch_all(progress: &Arc<Mutex<Progress>>, mut ready: impl FnMut(Part)) {
    let total = missing_bytes();
    let mut base = 0;
    for a in ASSETS.iter() {
        if have(a) { continue; }
        if let Ok(mut p) = progress.lock() {
            p.what = a.name.to_string();
            p.total = total;
        }
        let r = fetch(a, |n| if let Ok(mut p) = progress.lock() { p.done = base + n.min(a.size); });
        base += a.size;
        match r {
            Ok(()) => if have_part(a.part) { ready(a.part); },
            Err(e) => {
                if let Ok(mut p) = progress.lock() { p.error = Some(e); }
                return;
            }
        }
    }
    if let Ok(mut p) = progress.lock() { p.finished = true; p.done = p.total; }
}

/// Keeps helper programs from flashing up console windows of their own.
pub fn no_window(mut c: Command) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

/// `--get-voice`: downloads everything in the terminal, showing progress.
pub fn fetch_now() -> Result<(), String> {
    if !cfg!(windows) { return Err("The voice assistant needs Windows for now.".into()); }
    let left = missing_bytes();
    if left == 0 {
        println!("The voice is already installed in {}", dir().display());
        return Ok(());
    }
    println!("Downloading the voice ({:.1} GB) into {}", left as f64 / 1e9, dir().display());
    let p = Arc::new(Mutex::new(Progress::default()));
    let q = p.clone();
    let t = std::thread::spawn(move || fetch_all(&q, |_| {}));
    while !t.is_finished() {
        if let Ok(p) = p.lock() {
            if p.total > 0 {
                print!("\r  {:<28} {:>5.1}%  ({:.0} of {:.0} MB)   ", p.what, p.done as f64 * 100.0 / p.total as f64, p.done as f64 / 1e6, p.total as f64 / 1e6);
                let _ = std::io::Write::flush(&mut std::io::stdout());
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    println!();
    let p = p.lock().map_err(|e| e.to_string())?;
    match &p.error {
        Some(e) => Err(e.clone()),
        None => { println!("Done. Say \"Hey BMW\" when the app is running."); Ok(()) }
    }
}
