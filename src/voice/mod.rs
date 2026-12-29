//! "Hey BMW": the voice assistant.
//!
//! Ears: Windows speech recognition waits for the wake words (it costs almost nothing), then the
//! microphone recording goes to a local Whisper server. Brain: `brain` reads commands directly; anything
//! else goes to a local Llama 3.2 3B. Mouth: Piper speaks in a British voice through the app's own mixer,
//! so the engine can be turned down under it. Until the downloads are done, the Windows recogniser and
//! voice stand in, with a fixed list of commands.
//!
//! The app polls `Voice::events` and decides what to do; this module only listens and talks.

pub mod assets;
pub mod brain;
pub mod engines;
pub mod http;
pub mod mic;

use assets::{have_part, Part, Progress};
use engines::{Mouth, Proc, Server};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum State {
    #[default]
    Off,
    Starting,
    /// Waiting for "Hey BMW".
    Idle,
    /// Awake, waiting for you to speak.
    Listening,
    /// You are speaking.
    Hearing,
    Thinking,
    Speaking,
}

#[derive(Clone, Default)]
pub struct View {
    pub state: State,
    /// Awake after a reply without the wake words.
    pub follow: bool,
    pub heard: String,
    pub said: String,
    /// Microphone level, 0 to 1.
    pub level: f32,
    /// What is installed or happening: "full voice", "downloading 41%", an error...
    pub note: String,
    pub full: bool,
    pub llm: bool,
    /// A microphone is there and the wake listener is running.
    pub mic: bool,
}

pub enum Event {
    /// The wake words were heard: chime and turn the engine down.
    Woke,
    /// The driver said this (wake words already taken off).
    Heard(String),
    /// Speech to play over the engine, mono at a rate.
    Audio(Vec<f32>, u32),
    /// Stop talking now: the driver interrupted.
    Hush,
    /// Actions the language model chose, as phrases `brain::parse` understands.
    Acts(Vec<String>),
}

enum ToMouth { Say(String), Piper(Mouth), Hush }
enum ToBrain { Chat { prompt: String, user: String } }
enum Internal { Ready(Part), Whisper(Result<Server, String>), Llama(Result<Server, String>) }

/// What the manager is waiting for from the microphone.
enum Ear {
    Asleep,
    /// Awake: waiting for speech until the deadline; `from` is where the recording may start.
    Wait { until: Instant, from: u64 },
    /// Speech is coming in; recording since `from`, quiet since `quiet`.
    Hear { from: u64, quiet: Option<Instant>, began: Instant },
}

pub struct Voice {
    view: Arc<Mutex<View>>,
    rx: Receiver<Event>,
    say_tx: Sender<ToMouth>,
    chat_tx: Sender<ToBrain>,
    pub speaking: Arc<AtomicBool>,
    sleep: Arc<AtomicBool>,
    push: Arc<AtomicBool>,
    /// The language model is working on an answer.
    thinking: Arc<AtomicBool>,
    history: Arc<Mutex<Vec<brain::Turn>>>,
}

impl Voice {
    pub fn view(&self) -> View { self.view.lock().map(|v| v.clone()).unwrap_or_default() }
    pub fn events(&self) -> Vec<Event> {
        let mut v = vec![];
        while let Ok(e) = self.rx.try_recv() { v.push(e); }
        v
    }
    /// Says something (sentence by sentence) and shows it.
    pub fn say(&self, text: &str) {
        if text.trim().is_empty() { return; }
        if let Ok(mut v) = self.view.lock() { v.said = text.to_string(); }
        for s in sentences(text) { let _ = self.say_tx.send(ToMouth::Say(s)); }
    }
    /// Hands the driver's words to the language model with the car's live state.
    pub fn chat(&self, text: &str, live: &brain::Live) -> bool {
        if !self.view().llm { return false; }
        let hist = self.history.lock().map(|h| h.iter().map(|t| brain::Turn { user: t.user.clone(), reply: t.reply.clone() }).collect::<Vec<_>>()).unwrap_or_default();
        let prompt = brain::prompt(&hist, live, text);
        let user = format!("{}\nDriver: {}", brain::live_line(live), text.trim());
        self.thinking.store(true, Ordering::Relaxed);
        if let Ok(mut v) = self.view.lock() { v.state = State::Thinking; }
        self.chat_tx.send(ToBrain::Chat { prompt, user }).is_ok()
    }
    /// Shows typed words as what the driver said.
    pub fn typed(&self, t: &str) { set(&self.view, |v| v.heard = t.to_string()); }
    /// Push to talk: as if the wake words were said.
    pub fn wake(&self) { self.push.store(true, Ordering::Relaxed); }
    /// Stops listening until the wake words come again.
    pub fn sleep(&self) { self.sleep.store(true, Ordering::Relaxed); }
}

/// Splits text into sentences, so speaking can start before the whole reply is ready.
pub fn sentences(t: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let cs: Vec<char> = t.chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        cur.push(c);
        if matches!(c, '.' | '!' | '?') && cs.get(i + 1).is_none_or(|n| n.is_whitespace()) && cur.trim().len() > 1 {
            out.push(cur.trim().to_string());
            cur.clear();
        }
    }
    if !cur.trim().is_empty() { out.push(cur.trim().to_string()); }
    out
}

/// Starts everything in the background; the app never waits for it.
pub fn start() -> Voice {
    let view = Arc::new(Mutex::new(View { state: State::Starting, note: "starting".into(), ..Default::default() }));
    let (tx, rx) = channel();
    let (say_tx, say_rx) = channel();
    let (chat_tx, chat_rx) = channel();
    let speaking = Arc::new(AtomicBool::new(false));
    let sleep = Arc::new(AtomicBool::new(false));
    let history = Arc::new(Mutex::new(vec![]));
    let push = Arc::new(AtomicBool::new(false));
    let thinking = Arc::new(AtomicBool::new(false));
    let v = Voice { view: view.clone(), rx, say_tx: say_tx.clone(), chat_tx, speaking: speaking.clone(), sleep: sleep.clone(), push: push.clone(), thinking: thinking.clone(), history: history.clone() };
    if !cfg!(windows) {
        if let Ok(mut v) = view.lock() { v.state = State::Off; v.note = "voice needs Windows for now".into(); }
        return v;
    }
    let busy = Arc::new(AtomicBool::new(false));
    let stop_llm = Arc::new(AtomicBool::new(false));
    let (itx, irx) = channel();
    {
        let (tx, view, busy) = (tx.clone(), view.clone(), busy.clone());
        std::thread::spawn(move || mouth_thread(say_rx, tx, view, busy));
    }
    let llama: Arc<Mutex<Option<u16>>> = Arc::new(Mutex::new(None));
    {
        let (tx, view, say, port, stop, thinking) = (tx.clone(), view.clone(), say_tx.clone(), llama.clone(), stop_llm.clone(), thinking.clone());
        std::thread::spawn(move || { brain_thread(chat_rx, tx, view, say, port, stop, history, &thinking) });
    }
    std::thread::spawn(move || manager(view, tx, say_tx, itx, irx, speaking, busy, sleep, push, thinking, llama, stop_llm));
    v
}

fn set(view: &Arc<Mutex<View>>, f: impl FnOnce(&mut View)) { if let Ok(mut v) = view.lock() { f(&mut v); } }

fn mouth_thread(rx: Receiver<ToMouth>, tx: Sender<Event>, view: Arc<Mutex<View>>, busy: Arc<AtomicBool>) {
    let mut mouth = if have_part(Part::Voice) { engines::start_piper().or_else(|_| engines::start_windows_voice()) } else { engines::start_windows_voice() };
    if let Err(e) = &mouth { set(&view, |v| v.note = e.clone()); }
    let mut queue: VecDeque<String> = VecDeque::new();
    loop {
        // Take everything waiting, so a Hush clears what is queued behind it.
        let first = if queue.is_empty() { rx.recv().ok() } else { rx.try_recv().ok() };
        let mut msgs: Vec<ToMouth> = first.into_iter().collect();
        loop {
            match rx.try_recv() {
                Ok(m) => msgs.push(m),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if msgs.is_empty() && queue.is_empty() { return; }
        for m in msgs {
            match m {
                ToMouth::Say(s) => queue.push_back(s),
                ToMouth::Hush => queue.clear(),
                ToMouth::Piper(p) => mouth = Ok(p),
            }
        }
        let Some(s) = queue.pop_front() else { continue };
        let Ok(m) = mouth.as_mut() else { continue };
        busy.store(true, Ordering::Relaxed);
        match m.say(&clean_for_speech(&s)) {
            Ok(Some((audio, rate))) => { let _ = tx.send(Event::Audio(audio, rate)); }
            Ok(None) => {}
            Err(e) => set(&view, |v| v.note = e),
        }
        busy.store(false, Ordering::Relaxed);
    }
}

/// Reads numbers and model names the way a person says them.
fn clean_for_speech(s: &str) -> String {
    s.replace("km/h", " kilometres an hour").replace("kW", " kilowatts").replace("rpm", " r p m").replace("Nm", " newton metres")
        .replace("°C", " degrees").replace(" C;", " degrees;").replace("850CSi", "eight fifty C S i").replace("M760Li", "M seven sixty L i")
        .replace("LMR", "L M R").replace("BMW", "B M W")
}

#[allow(clippy::too_many_arguments)]
fn brain_thread(
    rx: Receiver<ToBrain>, tx: Sender<Event>, view: Arc<Mutex<View>>, say: Sender<ToMouth>,
    port: Arc<Mutex<Option<u16>>>, stop: Arc<AtomicBool>, history: Arc<Mutex<Vec<brain::Turn>>>, thinking: &AtomicBool,
) {
    let grammar = brain::grammar();
    while let Ok(ToBrain::Chat { prompt, user }) = rx.recv() {
        let Some(p) = port.lock().ok().and_then(|p| *p) else { thinking.store(false, Ordering::Relaxed); continue };
        stop.store(false, Ordering::Relaxed);
        let req = serde_json::json!({
            "prompt": prompt, "n_predict": 110, "temperature": 0.7, "top_p": 0.9, "repeat_penalty": 1.1,
            "stream": true, "cache_prompt": true, "grammar": grammar, "stop": ["<|eot_id|>", "\n\n"],
        });
        let (mut all, mut said, mut acts_sent, mut pending) = (String::new(), String::new(), false, String::new());
        let emit = |text: &str, said: &mut String| {
            let t = text.trim();
            if t.is_empty() { return; }
            *said += t;
            said.push(' ');
            let _ = say.send(ToMouth::Say(t.to_string()));
        };
        let r = engines::complete(p, &req, &stop, |piece| {
            all.push_str(piece);
            if !acts_sent {
                let Some(nl) = all.find('\n') else { return };
                let acts: Vec<String> = all[..nl].trim_start_matches("DO:").split(',').map(|a| a.trim().to_string()).filter(|a| !a.is_empty() && a != "none").collect();
                acts_sent = true;
                if !acts.is_empty() { let _ = tx.send(Event::Acts(acts)); }
                pending = all[nl + 1..].to_string();
            } else {
                pending.push_str(piece);
            }
            if pending.len() < 5 && "SAY: ".starts_with(pending.as_str()) { return; }
            if let Some(rest) = pending.strip_prefix("SAY:") { pending = rest.trim_start().to_string(); }
            // Speak each sentence as soon as it is complete.
            while let Some(i) = pending.char_indices().find(|&(i, c)| matches!(c, '.' | '!' | '?') && pending[i + 1..].starts_with(' ')).map(|(i, _)| i) {
                let head: String = pending[..=i].to_string();
                emit(&head, &mut said);
                pending = pending[i + 1..].to_string();
            }
        });
        if !stop.load(Ordering::Relaxed) { emit(&pending, &mut said); }
        thinking.store(false, Ordering::Relaxed);
        match r {
            Ok(()) => {
                let said = said.trim().to_string();
                set(&view, |v| { v.said = said.clone(); if v.state == State::Thinking { v.state = State::Idle; } });
                if let Ok(mut h) = history.lock() {
                    h.push(brain::Turn { user, reply: all.trim().to_string() });
                    let n = h.len();
                    if n > 4 { h.drain(..n - 4); }
                }
            }
            Err(e) => set(&view, |v| { v.note = e; v.state = State::Idle; }),
        }
    }
}

/// Whisper writes these for noise, music and silence; they are not speech.
fn is_noise(t: &str) -> bool {
    let n = brain::normalize(t);
    let w = n.split_whitespace().count();
    n.is_empty() || (w <= 2 && ["you", "thank you", "thanks", "bye", "okay", "so", "the", "uh", "um", "hmm", "oh"].contains(&n.as_str()))
}
fn strip_tags(t: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in t.chars() {
        match c {
            '[' | '(' | '*' if depth == 0 || c != '*' => depth += 1,
            ']' | ')' => depth = (depth - 1).max(0),
            '*' => depth = 0,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

#[allow(clippy::too_many_arguments)]
fn manager(
    view: Arc<Mutex<View>>, tx: Sender<Event>, say: Sender<ToMouth>, itx: Sender<Internal>, irx: Receiver<Internal>,
    speaking: Arc<AtomicBool>, busy: Arc<AtomicBool>, sleep: Arc<AtomicBool>, push: Arc<AtomicBool>, thinking: Arc<AtomicBool>, llama: Arc<Mutex<Option<u16>>>, stop_llm: Arc<AtomicBool>,
) {
    let progress = Arc::new(Mutex::new(Progress::default()));
    if assets::missing_bytes() > 0 {
        let (p, itx) = (progress.clone(), itx.clone());
        std::thread::spawn(move || assets::fetch_all(&p, |part| { let _ = itx.send(Internal::Ready(part)); }));
    }
    let mut mic = mic::open().ok();
    let mut mic_tried = Instant::now();
    let mut whisper_starting = false;
    let mut wake_broken = false;
    let start_whisper = |itx: &Sender<Internal>| { let itx = itx.clone(); std::thread::spawn(move || { let _ = itx.send(Internal::Whisper(engines::start_whisper())); }); };
    let start_llama = |itx: &Sender<Internal>| { let itx = itx.clone(); std::thread::spawn(move || { let _ = itx.send(Internal::Llama(engines::start_llama())); }); };
    if have_part(Part::Ears) && mic.is_some() { start_whisper(&itx); whisper_starting = true; }
    if have_part(Part::Llm) { start_llama(&itx); }

    let phrases = brain::phrases();
    let open_wake = |full: bool| engines::start_wake(if full { None } else { Some(&phrases) });
    let mut whisper: Option<Server> = None;
    let mut _llama_server: Option<Server> = None;
    let (mut wake_proc, mut wake_rx): (Option<Proc>, Option<Receiver<String>>) = (None, None);
    if mic.is_some() {
        match open_wake(false) {
            Ok((p, r)) => { wake_proc = Some(p); wake_rx = Some(r); }
            Err(e) => set(&view, |v| { v.note = e; v.state = State::Off; }),
        }
    } else {
        set(&view, |v| { v.state = State::Off; v.note = "no microphone: plug one in, or press / to type".into(); });
    }
    let mut ear = Ear::Asleep;
    // In basic mode, commands without the wake words count only for a while after them.
    let mut awake_until = Instant::now();
    let mut floor = 0.01f32;
    let mut loud_frames = 0;
    let mut read_to = mic.as_ref().map_or(0, |m| m.ring.lock().map_or(0, |r| r.total));
    let mut was_speaking = false;
    let mut last_reply = Instant::now() - Duration::from_secs(60);
    let frame = mic::RATE / 50;

    loop {
        std::thread::sleep(Duration::from_millis(20));
        // Things finishing in the background.
        while let Ok(m) = irx.try_recv() {
            match m {
                Internal::Ready(Part::Ears) => if mic.is_some() && !whisper_starting { start_whisper(&itx); whisper_starting = true; },
                Internal::Ready(Part::Llm) => start_llama(&itx),
                Internal::Ready(Part::Voice) => if let Ok(p) = engines::start_piper() { let _ = say.send(ToMouth::Piper(p)); },
                Internal::Whisper(Ok(s)) => {
                    whisper = Some(s);
                    whisper_starting = false;
                    // The wake listener no longer needs its command list.
                    drop(wake_proc.take());
                    match open_wake(true) {
                        Ok((p, r)) => { wake_proc = Some(p); wake_rx = Some(r); }
                        Err(e) => set(&view, |v| v.note = e),
                    }
                    set(&view, |v| v.full = true);
                }
                Internal::Whisper(Err(e)) => { whisper_starting = false; set(&view, |v| v.note = e) }
                Internal::Llama(Ok(s)) => {
                    // Read the long system prompt once now, so the first question is quick.
                    let warm = serde_json::json!({ "prompt": brain::prompt(&[], &brain::Live { car: 0, run: false, mode: "Comfort", auto: false, tc: true, gear: 0, kmh: 0.0, rpm: 0.0, oil: 20.0, kw: 0.0, task: String::new(), memory: String::new() }, "hello"), "n_predict": 1, "cache_prompt": true });
                    let _ = engines::complete(s.port, &warm, &AtomicBool::new(false), |_| {});
                    if let Ok(mut l) = llama.lock() { *l = Some(s.port); }
                    _llama_server = Some(s);
                    set(&view, |v| v.llm = true);
                }
                Internal::Llama(Err(e)) => set(&view, |v| v.note = e),
            }
        }
        // Download progress and what is installed.
        if let Ok(p) = progress.lock() {
            let note = if let Some(e) = &p.error {
                e.clone()
            } else if p.total > 0 && !p.finished {
                format!("downloading voice {:.0}% of {:.1} GB", p.done as f64 * 100.0 / p.total as f64, p.total as f64 / 1e9)
            } else {
                String::new()
            };
            let llm = view.lock().map(|v| v.llm).unwrap_or(false);
            set(&view, |v| {
                if !note.is_empty() { v.note = note; }
                else if whisper.is_some() && llm { v.note = "full voice".into(); }
                else if whisper.is_some() { v.note = if have_part(Part::Llm) { "loading the language model".into() } else { "voice commands".into() }; }
                else if v.note == "starting" || v.note.starts_with("downloading") { v.note = "basic commands".into(); }
            });
        }

        let now_speaking = speaking.load(Ordering::Relaxed) || busy.load(Ordering::Relaxed);
        if now_speaking { set(&view, |v| if v.state != State::Hearing { v.state = State::Speaking; }); }
        if was_speaking && !now_speaking {
            last_reply = Instant::now();
            // Keep the conversation open for a few seconds without the wake words.
            if whisper.is_some() && !sleep.load(Ordering::Relaxed) {
                let from = mic.as_ref().map_or(0, |m| m.ring.lock().map_or(0, |r| r.total));
                ear = Ear::Wait { until: Instant::now() + Duration::from_secs(7), from };
                set(&view, |v| { v.state = State::Listening; v.follow = true; });
            } else {
                awake_until = Instant::now() + Duration::from_secs(6);
                set(&view, |v| v.state = State::Idle);
            }
        }
        was_speaking = now_speaking;
        // Waiting on the language model shows as thinking, whatever else just finished.
        if thinking.load(Ordering::Relaxed) && !now_speaking {
            set(&view, |v| if matches!(v.state, State::Idle | State::Listening | State::Off) { v.state = State::Thinking; v.follow = false; });
        }
        if sleep.swap(false, Ordering::Relaxed) {
            ear = Ear::Asleep;
            awake_until = Instant::now();
            set(&view, |v| { v.state = State::Idle; v.follow = false; });
        }

        // The wake listener.
        let mut woke = None;
        if let Some(rx) = &wake_rx {
            loop {
                match rx.try_recv() {
                    Ok(line) => {
                        let f: Vec<&str> = line.splitn(4, '\t').collect();
                        if f.len() < 4 { continue; }
                        let conf: f32 = f[1].parse().unwrap_or(0.0);
                        let ms: u64 = f[2].parse().unwrap_or(0);
                        match f[0] {
                            "READY" => set(&view, |v| if matches!(v.state, State::Starting | State::Off) { v.state = State::Idle; }),
                            "ERROR" if f[3].contains("requested data item") => {
                                // Windows has no recording device.
                                mic = None;
                                set(&view, |v| { v.note = "no microphone: plug one in, or press / to type".into(); v.state = State::Off; v.mic = false; });
                            }
                            "ERROR" => {
                                // No English recogniser, for example: Tab and typing still work.
                                wake_broken = true;
                                set(&view, |v| { v.note = format!("no wake words ({}): press Tab to talk", f[3].chars().take(60).collect::<String>()); v.state = State::Idle; });
                            }
                            "WAKE" if conf >= 0.55 => woke = Some((false, ms)),
                            "WAKE+" if conf >= 0.45 => woke = Some((true, ms)),
                            "CMD" if whisper.is_none() && conf >= 0.5 => {
                                let text = f[3].to_string();
                                let prefixed = brain::normalize(&text) != text.to_lowercase();
                                if prefixed || Instant::now() < awake_until {
                                    if now_speaking { let _ = tx.send(Event::Hush); }
                                    let _ = tx.send(Event::Heard(brain::normalize(&text)));
                                    set(&view, |v| { v.heard = text.clone(); v.state = State::Thinking; });
                                    awake_until = Instant::now() + Duration::from_secs(8);
                                }
                            }
                            _ => {}
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => { wake_rx = None; break; }
                }
            }
        }
        if push.swap(false, Ordering::Relaxed) { woke = Some((false, 0)); }
        if let Some((more, ms)) = woke {
            stop_llm.store(true, Ordering::Relaxed);
            if now_speaking { let _ = tx.send(Event::Hush); let _ = say.send(ToMouth::Hush); }
            let total = mic.as_ref().map_or(0, |m| m.ring.lock().map_or(0, |r| r.total));
            if let (Some(w), true) = (&whisper, more) {
                // "Hey BMW, sport mode" in one breath: it is all in the recording already.
                let back = (ms + 1400) * mic::RATE as u64 / 1000;
                let audio = mic.as_ref().map(|m| m.ring.lock().map(|r| r.since(total.saturating_sub(back))).unwrap_or_default()).unwrap_or_default();
                set(&view, |v| { v.state = State::Thinking; v.follow = false; });
                let text = engines::transcribe(w.port, &audio).map(|t| strip_tags(&t)).unwrap_or_default();
                let rest = brain::normalize(&text);
                if !rest.is_empty() && !is_noise(&rest) {
                    let _ = tx.send(Event::Heard(rest));
                    set(&view, |v| v.heard = text.clone());
                    ear = Ear::Asleep;
                } else {
                    ear = Ear::Wait { until: Instant::now() + Duration::from_secs(6), from: mic.as_ref().map_or(0, |m| m.ring.lock().map_or(0, |r| r.total)) };
                    set(&view, |v| v.state = State::Listening);
                }
            } else if whisper.is_some() {
                ear = Ear::Wait { until: Instant::now() + Duration::from_secs(6), from: total };
                set(&view, |v| { v.state = State::Listening; v.follow = false; });
            } else {
                awake_until = Instant::now() + Duration::from_secs(8);
                set(&view, |v| { v.state = State::Listening; v.follow = false; });
            }
            let _ = tx.send(Event::Woke);
            loud_frames = 0;
        }
        if whisper.is_none() && Instant::now() > awake_until {
            set(&view, |v| if v.state == State::Listening { v.state = State::Idle; });
        }

        // The microphone: level, noise floor, and recording what is said.
        // No microphone, or the listener died: look again every few seconds.
        if (mic.is_none() || (wake_rx.is_none() && !wake_broken)) && mic_tried.elapsed() > Duration::from_secs(8) {
            mic_tried = Instant::now();
            if mic.is_none() { mic = mic::open().ok(); }
            if mic.is_some() {
                drop(wake_proc.take());
                if let Ok((p, r)) = open_wake(whisper.is_some()) { wake_proc = Some(p); wake_rx = Some(r); }
                if whisper.is_none() && !whisper_starting && have_part(Part::Ears) { start_whisper(&itx); whisper_starting = true; }
                read_to = mic.as_ref().map_or(0, |m| m.ring.lock().map_or(0, |r| r.total));
            }
        }
        set(&view, |v| v.mic = mic.is_some());
        let Some(m) = &mic else { continue };
        let (fresh, total) = match m.ring.lock() { Ok(r) => (r.since(read_to), r.total), Err(_) => continue };
        read_to = total;
        let mut speech_now = false;
        for f in fresh.chunks(frame) {
            let r = mic::rms(f);
            // The floor follows quiet quickly and noise slowly, so steady engine noise is ignored.
            floor = if r < floor { floor * 0.9 + r * 0.1 } else { floor + (r - floor) * 0.004 };
            let loud = r > (floor * 3.0).max(0.004);
            loud_frames = if loud { loud_frames + 1 } else { 0 };
            speech_now |= loud_frames >= 3;
            set(&view, |v| v.level = (r * 8.0).min(1.0));
        }
        let Some(w) = &whisper else { continue };
        let now = Instant::now();
        match &mut ear {
            Ear::Asleep => {}
            Ear::Wait { until, from } => {
                if speech_now && !now_speaking {
                    let start = total.saturating_sub(mic::RATE as u64 * 4 / 10).max(*from);
                    ear = Ear::Hear { from: start, quiet: None, began: now };
                    set(&view, |v| v.state = State::Hearing);
                } else if now > *until {
                    ear = Ear::Asleep;
                    set(&view, |v| { if v.state == State::Listening { v.state = State::Idle; } v.follow = false; });
                }
            }
            Ear::Hear { from, quiet, began } => {
                if speech_now { *quiet = None; } else if quiet.is_none() { *quiet = Some(now); }
                let done = quiet.is_some_and(|q| now - q > Duration::from_millis(750)) || now - *began > Duration::from_secs(12);
                if done {
                    let audio = m.ring.lock().map(|r| r.since(*from)).unwrap_or_default();
                    ear = Ear::Asleep;
                    set(&view, |v| { v.state = State::Thinking; v.follow = false; });
                    let text = engines::transcribe(w.port, &audio).map(|t| strip_tags(&t));
                    match text {
                        Ok(t) if !is_noise(&t) && !brain::normalize(&t).is_empty() => {
                            let _ = tx.send(Event::Heard(brain::normalize(&t)));
                            set(&view, |v| v.heard = t.clone());
                        }
                        Ok(_) => set(&view, |v| v.state = State::Idle),
                        Err(e) => set(&view, |v| { v.note = e; v.state = State::Idle; }),
                    }
                }
            }
        }
        let _ = last_reply;
    }
}

/// `--voice-check`: tests the whole chain without a microphone. Piper says a command, Whisper
/// writes it down, the brain reads it, and Llama answers a question.
pub fn check() -> Result<(), String> {
    use std::time::Instant;
    if assets::missing_bytes() > 0 { return Err("The voice is not fully downloaded yet. Run with --get-voice first.".into()); }
    let t = Instant::now();
    let mut mouth = engines::start_piper()?;
    let line = "Hey BMW, switch to the McLaren and sport plus.";
    let (audio, rate) = mouth.say(line)?.ok_or("Piper returned no audio")?;
    println!("Piper said {line:?} ({:.1} s of audio) in {:.1} s", audio.len() as f64 / rate as f64, t.elapsed().as_secs_f64());
    // Down to 16 kHz for Whisper.
    let step = rate as f64 / mic::RATE as f64;
    let pcm: Vec<f32> = (0..(audio.len() as f64 / step) as usize).map(|i| audio[(i as f64 * step) as usize]).collect();
    let t = Instant::now();
    let w = engines::start_whisper()?;
    println!("Whisper started in {:.1} s", t.elapsed().as_secs_f64());
    let t = Instant::now();
    let heard = engines::transcribe(w.port, &pcm)?;
    println!("Whisper heard {heard:?} in {:.1} s", t.elapsed().as_secs_f64());
    println!("Brain: {:?}", brain::parse(&strip_tags(&heard)));
    let t = Instant::now();
    let l = engines::start_llama()?;
    println!("Llama started in {:.1} s", t.elapsed().as_secs_f64());
    let live = brain::Live { car: 1, run: true, mode: "Sport", auto: true, tc: true, gear: 3, kmh: 87.0, rpm: 5200.0, oil: 88.0, kw: 120.0, task: String::new(), memory: String::new() };
    for q in ["Why does your engine sound so special?", "I want something with twelve cylinders", "Which of your cars would win a drag race?", "Put it in sport plus and give me the Williams"] {
        let t = Instant::now();
        let req = serde_json::json!({
            "prompt": brain::prompt(&[], &live, q), "n_predict": 110, "temperature": 0.7, "top_p": 0.9, "repeat_penalty": 1.1,
            "stream": true, "cache_prompt": true, "grammar": brain::grammar(), "stop": ["<|eot_id|>", "\n\n"],
        });
        let mut out = String::new();
        let mut first = None;
        engines::complete(l.port, &req, &AtomicBool::new(false), |p| { if first.is_none() { first = Some(t.elapsed()); } out.push_str(p); })?;
        println!("Driver: {q}\n{}\n  (first words after {:.1} s, done in {:.1} s)", out.trim(), first.unwrap_or_default().as_secs_f64(), t.elapsed().as_secs_f64());
    }
    Ok(())
}
