//! Understands what was said: turns a transcript into actions the car can take, and builds the
//! prompt and output grammar for the language model when it is a conversation instead.

use crate::cars::CARS;

#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Engine(bool),
    /// Hold the gas at this much (0 to 1).
    Gas(f64),
    Lift,
    Blip,
    /// Rev to this rpm, then lift; 0 means close to the redline.
    RevTo(f64),
    HoldRpm(f64),
    Limiter,
    Brake,
    StopCar,
    Shift(i32),
    Gear(usize),
    Neutral,
    /// Cruise at this speed; `None` means the speed now.
    Cruise(Option<f64>),
    CruiseOff,
    SpeedTo(f64),
    Launch,
    Go,
    Mode(usize),
    Auto(bool),
    Traction(bool),
    Demo(bool),
    Car(usize),
    NextCar(i32),
    /// Several cars fit what was said ("the M3").
    WhichCar(Vec<usize>),
    Volume(i32),
    VolumeSet(i32),
    Record(bool),
    Mic(Option<usize>),
    Place(Option<usize>),
    Bass(Option<usize>),
    Ask(Query),
    /// Memory: who you are, your favourite, your times.
    SetName(String),
    Name,
    ForgetName,
    /// Make a car your favourite: this one, or the one named.
    SetFavourite(Option<usize>),
    Favourite,
    GoFavourite,
    /// Your times in these cars; empty means the car you are in.
    Times(Vec<usize>),
    Leaderboard,
    TopSpeed(Vec<usize>),
    Distance,
    ResetTimes,
    Help,
    Hello,
    Thanks,
    Sleep,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Query { Speed, Rpm, Gear, Oil, Power, Car, About, Mode, Status, Cars, Fastest }

#[derive(Debug, PartialEq)]
pub enum Parsed { Acts(Vec<Act>), Chat }

const UNITS: [&str; 20] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen",
];
const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
const ORDINALS: [&str; 9] = ["", "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth"];

/// Number to words, for the built-in recogniser's phrase list ("one hundred twenty").
pub fn words(n: u32) -> String {
    let mut parts = vec![];
    let mut n = n;
    if n >= 1000 {
        parts.push(format!("{} thousand", words(n / 1000)));
        n %= 1000;
    }
    if n >= 100 {
        parts.push(format!("{} hundred", UNITS[(n / 100) as usize]));
        n %= 100;
    }
    if n >= 20 {
        parts.push(if n % 10 == 0 { TENS[(n / 10) as usize].to_string() } else { format!("{} {}", TENS[(n / 10) as usize], UNITS[(n % 10) as usize]) });
    } else if n > 0 || parts.is_empty() {
        parts.push(UNITS[n as usize].to_string());
    }
    parts.join(" ")
}

/// Lower case, no punctuation, numbers as digits, "e 46" as "e46", and the wake words taken off.
pub fn normalize(text: &str) -> String {
    let mut t = String::with_capacity(text.len() + 8);
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let c = c.to_ascii_lowercase();
        match c {
            // A comma or dot inside a number ("6,000") goes; elsewhere it is a gap.
            ',' | '.' if i > 0 && chars[i - 1].is_ascii_digit() && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()) => {
                if c == '.' { t.push('.'); }
            }
            '+' => t.push_str(" plus "),
            '%' => t.push_str(" percent "),
            // "B&W" is Whisper hearing "BMW"; elsewhere & is "and".
            '&' if i > 0 && chars[i - 1].is_ascii_alphabetic() && chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic()) => t.push('m'),
            '&' => t.push_str(" and "),
            '\'' | '’' => {}
            '/' => t.push(' '),
            'a'..='z' | '0'..='9' => {
                // "100km" -> "100 km", "6k" stays for now
                if let Some(&p) = t.as_bytes().last() {
                    if (p as char).is_ascii_digit() && c.is_ascii_alphabetic() && (c != 'k' || chars.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic())) { t.push(' '); }
                }
                t.push(c)
            }
            _ => t.push(' '),
        }
    }
    let toks: Vec<String> = t.split_whitespace().map(|w| match w { "favorite" => "favourite".into(), "favorites" => "favourites".into(), _ => w.to_string() }).collect();
    // Number words to digits.
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < toks.len() {
        let (mut total, mut cur, mut used) = (0u64, 0u64, 0usize);
        let mut j = i;
        while j < toks.len() {
            let w = toks[j].as_str();
            if let Some(u) = UNITS.iter().position(|x| *x == w) {
                if used > 0 && cur % 10 != 0 && cur < 100 { break; }
                cur += u as u64;
            } else if let Some(k) = TENS.iter().position(|x| !x.is_empty() && *x == w) {
                if used > 0 && cur > 0 && cur < 10 {
                    // "eight fifty" -> 850, the way car names are said.
                    cur = cur * 100 + k as u64 * 10;
                } else {
                    if used > 0 && cur % 100 != 0 { break; }
                    cur += k as u64 * 10;
                }
            } else if w == "hundred" && used > 0 {
                cur = cur.max(1) * 100;
            } else if w == "thousand" && used > 0 {
                total += cur.max(1) * 1000;
                cur = 0;
            } else if (w == "a" || w == "one") && toks.get(j + 1).is_some_and(|n| n == "hundred" || n == "thousand") {
                cur += 1;
            } else if w == "and" && used > 0 && toks.get(j + 1).is_some_and(|n| UNITS.contains(&n.as_str()) || TENS.contains(&n.as_str())) && cur >= 100 {
            } else {
                break;
            }
            used += 1;
            j += 1;
        }
        if used > 0 {
            out.push((total + cur).to_string());
            i = j;
        } else {
            let w = &toks[i];
            // "6k" -> 6000
            if let Some(n) = w.strip_suffix('k').and_then(|n| n.parse::<f64>().ok()) {
                out.push(((n * 1000.0) as u64).to_string());
            } else {
                out.push(w.clone());
            }
            i += 1;
        }
    }
    // Join a model letter and its number: "e 46" -> "e46", "m 760 li" -> "m760 li".
    let mut joined: Vec<String> = vec![];
    for w in out {
        if let Some(last) = joined.last_mut() {
            if ["e", "g", "m", "v", "f", "s", "p"].contains(&last.as_str()) && w.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                last.push_str(&w);
                continue;
            }
        }
        joined.push(w);
    }
    // Take off the wake words: "hey bmw", "hey b m w", "okay beemer" and friends.
    let mut start = 0;
    let lim = joined.len().min(5);
    for k in 0..lim {
        let w = joined[k].as_str();
        if ["bmw", "beemer", "bimmer", "bm", "w", "bmws"].contains(&w) || (w.len() <= 7 && w.ends_with("bmw")) || (w == "m" && joined.get(k + 1).is_some_and(|n| n == "w")) {
            start = k + 1;
            if w == "m" { start = k + 2; }
            if w == "bm" && joined.get(k + 1).is_some_and(|n| n == "w") { start = k + 2; }
        }
    }
    let lead = &joined[..start.min(joined.len())];
    if start > 0 && !lead.iter().all(|w| ["hey", "hi", "hello", "ok", "okay", "a", "b", "m", "w", "bm", "bmw", "beemer", "bimmer", "bmws", "yo"].contains(&w.as_str()) || (w.len() <= 7 && w.ends_with("bmw"))) {
        start = 0;
    }
    joined[start.min(joined.len())..].join(" ")
}

/// Ways of naming each car, in the order of `CARS`.
const ALIASES: [&[&str]; 12] = [
    &["e30"],
    &["e46"],
    &["e92", "gts"],
    &["e60", "v10 m5"],
    &["g80"],
    &["g82", "m4"],
    &["g90", "new m5", "storm bay"],
    &["mclaren", "mc laren", "papaya"],
    &["850", "850csi", "850 csi", "8 series", "eight series"],
    &["m760", "m760li", "760", "7 series", "seven series", "limo", "limousine"],
    &["lmr", "le mans", "lemans", "v12 lmr"],
    &["williams", "formula 1", "formula one", "fw18", "v10 racer", "race car"],
];

fn has(t: &str, w: &str) -> bool { format!(" {t} ").contains(&format!(" {w} ")) }
fn any(t: &str, ws: &[&str]) -> bool { ws.iter().any(|w| has(t, w)) }
fn first_num(t: &str) -> Option<f64> { t.split_whitespace().find_map(|w| w.parse::<f64>().ok()) }

/// Which car a phrase names, if any.
pub fn car_in(t: &str) -> Option<Act> {
    for (i, al) in ALIASES.iter().enumerate() {
        if any(t, al) { return Some(Act::Car(i)); }
    }
    if has(t, "f1") { return Some(Act::Car(if has(t, "williams") { 11 } else { 7 })); }
    if has(t, "m3") { return Some(Act::WhichCar(vec![0, 1, 2, 4])); }
    if has(t, "m5") { return Some(Act::WhichCar(vec![3, 6])); }
    if has(t, "v12") { return Some(Act::WhichCar(vec![7, 8, 9, 10])); }
    if let Some(i) = t.split_whitespace().collect::<Vec<_>>().windows(2).find_map(|w| (w[0] == "car" || w[0] == "number").then(|| w[1].parse::<usize>().ok()).flatten()) {
        if (1..=CARS.len()).contains(&i) { return Some(Act::Car(i - 1)); }
    }
    None
}

/// One clause, with politeness already taken off.
fn clause(t: &str) -> Option<Act> {
    let n = first_num(t);
    let kmh = n.filter(|v| (5.0..=400.0).contains(v));
    let w = |ws: &[&str]| any(t, ws);
    use Act::*;
    // Memory comes first: "my name is" and "my best in the M5" mean nothing else.
    if let Some(a) = memory(t) { return Some(a); }
    // Stopping things comes first: "stop the engine" is not "stop".
    if w(&["go to sleep", "stop listening", "thats all", "that is all", "goodbye", "bye", "never mind", "nevermind", "cancel that", "forget it", "dismissed"]) { return Some(Sleep); }
    if w(&["what can i say", "what can you do", "help", "commands", "what do you understand"]) { return Some(Help); }
    if w(&["quit the app", "exit the app", "close the app", "quit app", "close the program", "quit the program", "exit program"]) || t == "quit" || t == "exit" { return Some(Quit); }
    if w(&["stop recording", "end recording", "finish recording", "save the recording", "save recording"]) { return Some(Record(false)); }
    if w(&["start recording", "record this", "record", "recording"]) { return Some(Record(true)); }
    if w(&["stop the engine", "engine off", "kill the engine", "turn off the engine", "switch off the engine", "shut off the engine", "shut it off", "turn the engine off", "ignition off", "switch off", "shut down", "shut the engine off", "turn it off", "power off"]) { return Some(Engine(false)); }
    if w(&["start the engine", "start engine", "engine on", "fire it up", "start the car", "start it up", "turn on the engine", "ignition on", "start her up", "turn the engine on", "fire up", "start up", "wake up", "turn it on", "power on", "start"]) { return Some(Engine(true)); }
    if w(&["stop driving", "ill drive", "i will drive", "let me drive", "stop the demo", "demo off", "give me control", "my turn", "i have control"]) { return Some(Demo(false)); }
    if w(&["drive for me", "auto drive", "autodrive", "demo", "show me what you can do", "self drive", "take the wheel", "you drive", "drive yourself", "show off", "autopilot"]) { return Some(Demo(true)); }
    if w(&["cancel cruise", "cruise off", "stop cruise", "stop cruising", "end cruise", "cruise control off"]) { return Some(CruiseOff); }
    if w(&["cruise", "hold this speed", "keep this speed", "maintain this speed", "hold my speed", "keep my speed", "hold speed", "cruise control"]) {
        return Some(Cruise(kmh));
    }
    if w(&["stop the car", "full stop", "pull over", "halt", "emergency stop", "brake hard", "stop", "come to a stop", "stop here"]) { return Some(StopCar); }
    if w(&["launch control", "launch"]) { return Some(Launch); }
    if t == "go" || w(&["go go", "go now", "now go", "release the clutch", "drop the clutch", "send it"]) { return Some(Go); }
    if w(&["sport plus", "sport plus mode", "track mode", "race mode", "maximum attack"]) { return Some(Mode(2)); }
    if w(&["sport", "sports", "sporty", "sport mode", "dynamic"]) { return Some(Mode(1)); }
    if w(&["comfort", "eco", "relax", "calm down", "comfort mode", "efficient", "efficiency"]) { return Some(Mode(0)); }
    if w(&["traction", "dsc", "stability control", "stability", "tc"]) {
        return Some(Traction(!w(&["off", "disable", "no", "without", "kill", "deactivate"])));
    }
    if w(&["automatic", "auto gearbox", "auto box", "auto transmission", "auto shift", "auto gear", "self shifting"]) { return Some(Auto(true)); }
    if w(&["manual", "manual gearbox", "stick shift", "i will shift", "ill shift", "paddles"]) { return Some(Auto(false)); }
    if w(&["limiter", "rev limiter", "bounce off the limiter", "hit the limiter"]) { return Some(Limiter); }
    if w(&["hold", "keep", "idle at", "sit at"]) && w(&["rpm", "revs", "revolutions"]) {
        if let Some(r) = n { return Some(HoldRpm(if r < 20.0 { r * 1000.0 } else { r })); }
    }
    if w(&["rev", "revs", "rev it", "rev up", "rev to", "rev it up", "rev the engine", "blip", "give it a rev", "give it some revs", "rpm"]) {
        if let Some(r) = n.filter(|r| *r >= 1.0) { return Some(RevTo(if r < 20.0 { r * 1000.0 } else { r })); }
        if w(&["hard", "high", "big", "redline", "properly", "all the way", "rev it out"]) { return Some(RevTo(0.0)); }
        return Some(Blip);
    }
    if w(&["take me to", "accelerate to", "get to", "go to", "speed up to", "get me to", "run to", "sprint to", "do a", "zero to", "0 to"]) && kmh.is_some() {
        return Some(SpeedTo(kmh.unwrap()));
    }
    if (w(&["kmh", "km", "kph", "kilometers", "kilometres", "miles"]) || w(&["at", "to"])) && kmh.is_some() && w(&["drive", "go", "speed", "accelerate", "do"]) {
        return Some(SpeedTo(kmh.unwrap()));
    }
    if w(&["neutral", "out of gear", "take it out of gear"]) { return Some(Neutral); }
    if w(&["shift up", "upshift", "up shift", "gear up", "next gear", "change up", "higher gear", "up a gear"]) { return Some(Shift(1)); }
    if w(&["shift down", "downshift", "down shift", "gear down", "change down", "drop a gear", "lower gear", "down a gear", "kick down", "kickdown"]) { return Some(Shift(-1)); }
    if w(&["gear", "into"]) {
        if let Some(g) = ORDINALS.iter().position(|o| !o.is_empty() && has(t, o)).or_else(|| n.map(|v| v as usize).filter(|v| (1..=8).contains(v))) {
            return Some(Gear(g));
        }
    }
    if w(&["full throttle", "floor it", "flat out", "pedal to the metal", "foot down", "full gas", "give it everything", "full power", "max power", "everything youve got", "full send"]) || t == "gas" { return Some(Gas(1.0)); }
    if w(&["half throttle", "half gas"]) { return Some(Gas(0.5)); }
    if w(&["quarter throttle", "a little gas", "bit of gas", "some gas", "gently"]) { return Some(Gas(0.25)); }
    if w(&["throttle", "gas", "percent"]) && n.is_some() { return Some(Gas((n.unwrap() / 100.0).clamp(0.0, 1.0))); }
    if w(&["accelerate", "go faster", "faster", "speed up", "drive", "lets go", "go"]) { return Some(Gas(0.7)); }
    if w(&["lift", "lift off", "off the gas", "let go", "release", "coast", "ease off", "no gas", "foot off", "back off", "off throttle"]) { return Some(Lift); }
    if w(&["brake", "brakes", "slow down", "slower", "slow"]) { return Some(Brake); }
    if w(&["next car", "another car", "change car", "switch car", "different car", "change the car", "other car", "something else"]) { return Some(NextCar(1)); }
    if w(&["previous car", "last car", "go back", "car before"]) { return Some(NextCar(-1)); }
    if w(&["random car", "surprise me", "any car", "pick a car", "your favourite", "your favorite"]) { return Some(NextCar(0)); }
    if let Some(c) = car_in(t) {
        if !w(&["about", "tell", "how", "what", "which", "who"]) { return Some(c); }
    }
    if w(&["mute", "silence", "be quiet", "shut up"]) { return Some(VolumeSet(0)); }
    if w(&["unmute"]) { return Some(VolumeSet(80)); }
    if w(&["max volume", "full volume", "maximum volume", "volume max", "as loud as"]) { return Some(VolumeSet(100)); }
    if w(&["volume"]) && n.is_some() { return Some(VolumeSet(n.unwrap() as i32)); }
    if w(&["louder", "volume up", "turn it up", "crank it up", "turn up", "more volume", "cant hear"]) { return Some(Volume(15)); }
    if w(&["quieter", "softer", "volume down", "turn it down", "turn down", "less volume", "too loud"]) { return Some(Volume(-15)); }
    if w(&["mic", "microphone", "listen from", "microphones"]) {
        return Some(Mic(if has(t, "exhaust") { Some(0) } else if w(&["engine bay", "bay", "bonnet", "hood"]) { Some(1) } else if w(&["cabin", "inside", "interior", "seat"]) { Some(2) } else { None }));
    }
    if w(&["garage", "tunnel", "open road", "outside", "change place", "location", "scene", "somewhere else"]) {
        return Some(Place(if has(t, "garage") { Some(1) } else if has(t, "tunnel") { Some(2) } else if w(&["open road", "outside"]) { Some(0) } else { None }));
    }
    if w(&["bass", "sub", "subwoofer"]) {
        return Some(Bass(if w(&["huge", "maximum", "max", "massive"]) { Some(2) } else if w(&["less", "no", "stock", "normal", "off"]) { Some(0) } else if has(t, "big") { Some(1) } else { None }));
    }
    // Questions the car can answer from its own gauges.
    if w(&["which car is fastest", "fastest car", "most powerful", "quickest car", "fastest one"]) { return Some(Ask(Query::Fastest)); }
    if w(&["which cars", "what cars", "list the cars", "cars do you have", "what other cars", "all the cars", "car list"]) { return Some(Ask(Query::Cars)); }
    if w(&["how fast", "what speed", "my speed", "speedometer", "current speed", "how quick"]) { return Some(Ask(Query::Speed)); }
    if w(&["what gear", "which gear", "gear am i", "gear are we"]) { return Some(Ask(Query::Gear)); }
    if w(&["oil", "temperature", "warm", "warmed up", "cold", "hot"]) { return Some(Ask(Query::Oil)); }
    if w(&["revs", "rpm", "how high", "rev counter", "tachometer"]) { return Some(Ask(Query::Rpm)); }
    if w(&["power", "horsepower", "kilowatts", "torque", "boost", "how strong", "bhp", "ps"]) { return Some(Ask(Query::Power)); }
    if w(&["what mode", "which mode", "drive mode", "mode am i", "mode are we"]) { return Some(Ask(Query::Mode)); }
    if w(&["status", "report", "how are we doing", "how is everything", "dashboard", "systems", "how are things"]) { return Some(Ask(Query::Status)); }
    if w(&["tell me about", "about this car", "about you", "specs", "specifications", "your engine", "this engine", "describe"]) { return Some(Ask(Query::About)); }
    if w(&["what car", "which car", "who are you", "what are you", "your name", "who is this"]) { return Some(Ask(Query::Car)); }
    if w(&["thank you", "thanks", "cheers", "nice one", "good job", "well done", "brilliant", "awesome", "great"]) { return Some(Thanks); }
    if t == "hello" || t == "hi" || t == "hey" || w(&["good morning", "good evening", "good afternoon", "how are you", "hello there", "hiya"]) { return Some(Hello); }
    None
}

/// The cars a phrase names, for questions that can cover several ("my best in the M5").
fn cars_in(t: &str) -> Vec<usize> {
    match car_in(t) { Some(Act::Car(i)) => vec![i], Some(Act::WhichCar(v)) => v, _ => vec![] }
}

/// Names, favourites and times.
fn memory(t: &str) -> Option<Act> {
    use Act::*;
    let w = |ws: &[&str]| any(t, ws);
    let words: Vec<&str> = t.split_whitespace().collect();
    // "my name is mark", "call me mark", "my names mark" (Whisper drops the apostrophe)
    for lead in [["my", "name", "is"].as_slice(), &["call", "me"], &["my", "names"], &["the", "names"]] {
        if let Some(k) = words.windows(lead.len()).position(|win| win == lead) {
            let name: Vec<&str> = words[k + lead.len()..].iter().take_while(|w| !["and", "please", "then", "now", "ok", "okay"].contains(w)).take(2).copied().collect();
            if !name.is_empty() && !["not", "what", "a", "the", "your"].contains(&name[0]) {
                let nice: Vec<String> = name.iter().map(|w| { let mut c = w.chars(); c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default() }).collect();
                return Some(SetName(nice.join(" ")));
            }
        }
    }
    if w(&["whats my name", "what is my name", "who am i", "do you know my name", "do you remember me", "do you know me", "remember my name"]) { return Some(Name); }
    if w(&["forget my name", "forget me", "forget who i am"]) { return Some(ForgetName); }
    if w(&["reset my times", "clear my times", "delete my times", "reset my records", "clear my records", "delete my records", "reset records", "reset times", "wipe my times"]) { return Some(ResetTimes); }
    if has(t, "favourite") {
        if w(&["whats my favourite", "what is my favourite", "which is my favourite", "which car is my favourite", "do you know my favourite", "remember my favourite"]) { return Some(Favourite); }
        if w(&["this is my favourite", "make this my favourite", "make it my favourite", "set as favourite", "save as favourite", "my new favourite", "is my favourite", "make the", "set the"]) {
            return Some(SetFavourite(cars_in(t).first().copied()));
        }
        if let [i] = cars_in(t)[..] { if w(&["my favourite car is", "my favourite is"]) { return Some(SetFavourite(Some(i))); } }
        return Some(GoFavourite);
    }
    if w(&["leaderboard", "read my times", "all my times", "my times", "my records", "best times", "quickest times", "fastest times", "personal bests"]) && cars_in(t).is_empty() { return Some(Leaderboard); }
    if w(&["my best", "best time", "personal best", "my record", "pb", "my 0 to 100", "my time"]) { return Some(Times(cars_in(t))); }
    if w(&["top speed", "fastest ive been", "fastest i have been", "my fastest", "highest speed"]) { return Some(TopSpeed(cars_in(t))); }
    if w(&["how far", "distance", "kilometres have i", "kilometers have i", "odometer", "mileage", "miles have i"]) { return Some(Distance); }
    None
}

const POLITE: [&str; 22] = [
    "please", "can you", "could you", "would you", "will you", "i want you to", "i want to", "id like to", "i would like to", "lets",
    "go ahead and", "now", "just", "ok", "okay", "right", "alright", "and", "then", "also", "quickly", "kindly",
];

fn strip_polite(t: &str) -> String {
    let mut s = format!(" {t} ");
    for p in POLITE { s = s.replace(&format!(" {p} "), " "); }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Turns a transcript into actions, or says it needs the language model.
pub fn parse(text: &str) -> Parsed {
    let t = normalize(text);
    if t.is_empty() { return Parsed::Acts(vec![]); }
    // "What's my best time?" is a question the car answers from memory, not the language model.
    if t.split_whitespace().count() <= 12 && !t.starts_with("why") {
        if let Some(a) = memory(&strip_polite(&t)) { return Parsed::Acts(vec![a]); }
    }
    // "Why", "explain" and "compare" want an answer, not a gauge reading.
    let first = t.split_whitespace().next().unwrap_or("");
    let deep = ["why", "explain", "compare", "describe", "should", "whats", "difference", "is", "are", "do", "does", "would", "if", "when", "where", "who"].contains(&first)
        && !any(&t, &["what can i say", "what can you do", "how fast", "what gear", "which gear", "is the oil", "how are you", "is it warm", "are we warm"]);
    let wordy = t.split_whitespace().count() > 14;
    if deep || wordy { return Parsed::Chat; }
    let mut acts = vec![];
    for part in t.split(" and then ").flat_map(|p| p.split(" then ")).flat_map(|p| p.split(" and ")) {
        let p = strip_polite(part);
        if p.is_empty() { continue; }
        match clause(&p) {
            Some(a) => acts.push(a),
            // A scrap of a word or two that means nothing ("uh", a misheard name): skip it.
            None if p.split_whitespace().count() <= 2 && t.split_whitespace().count() > 3 => {}
            None => {
                // One part we cannot read: try the whole thing as one clause, else it is a conversation.
                return match clause(&strip_polite(&t)) { Some(a) => Parsed::Acts(vec![a]), None => Parsed::Chat };
            }
        }
    }
    Parsed::Acts(acts)
}

/// Clear commands inside a longer sentence that is otherwise conversation: "I fancy a V12, take me
/// to a hundred" still takes you to a hundred straight away. Vague ones are left to the model.
pub fn salvage(text: &str) -> Vec<Act> {
    let mut out = vec![];
    for piece in text.split([',', ';', '.', '!', '?']) {
        let t = normalize(piece);
        for part in t.split(" and then ").flat_map(|p| p.split(" then ")).flat_map(|p| p.split(" and ")) {
            let p = strip_polite(part);
            if p.is_empty() || p.split_whitespace().count() > 7 { continue; }
            match clause(&p) {
                Some(Act::Gas(x)) if x < 0.99 => {}
                Some(Act::Ask(_) | Act::Hello | Act::Thanks | Act::Help | Act::Sleep | Act::Quit | Act::WhichCar(_) | Act::Blip | Act::Lift) | None => {}
                Some(a) => if !out.contains(&a) { out.push(a) },
            }
        }
    }
    out
}

/// Phrases for the built-in Windows recogniser, used until Whisper has downloaded. It only hears
/// what is on this list, so it is long.
pub fn phrases() -> Vec<String> {
    let mut v: Vec<String> = [
        "start the engine", "stop the engine", "engine on", "engine off", "fire it up", "kill the engine",
        "sport mode", "sport plus", "sport plus mode", "comfort mode", "comfort", "sport",
        "full throttle", "floor it", "half throttle", "lift off", "lift", "off the gas", "rev it", "rev it up", "rev it hard", "hit the limiter",
        "brake", "slow down", "stop the car", "stop", "pull over",
        "shift up", "shift down", "upshift", "downshift", "neutral", "next gear",
        "launch control", "launch", "go", "go go go",
        "cruise control", "hold this speed", "cancel cruise",
        "automatic", "manual", "automatic gearbox", "manual gearbox", "traction on", "traction off", "traction control off", "traction control on",
        "drive for me", "stop driving", "let me drive",
        "next car", "previous car", "change car", "random car", "surprise me",
        "louder", "quieter", "mute", "unmute", "max volume", "turn it up", "turn it down",
        "start recording", "stop recording", "change mic", "exhaust mic", "engine bay mic", "cabin mic",
        "garage", "tunnel", "open road", "more bass", "huge bass", "less bass",
        "how fast am i going", "what gear am i in", "whats my best time", "read my times", "what is my top speed", "how far have i driven",
        "this is my favourite car", "take me to my favourite", "what is my favourite car", "what is my name", "reset my times", "is the oil warm", "what are the revs", "how much power", "what car is this",
        "tell me about this car", "tell me about the engine", "what mode am i in", "status report", "which cars do you have", "which car is fastest",
        "what can i say", "help", "thank you", "thanks", "hello", "how are you", "go to sleep", "never mind", "quit the app",
    ].iter().map(|s| s.to_string()).collect();
    for c in ["e thirty", "e forty six", "e ninety two", "e sixty", "g eighty", "g eighty two", "g ninety", "mclaren", "eight fifty", "m seven sixty", "le mans", "williams", "m four", "formula one"] {
        v.push(format!("switch to the {c}"));
        v.push(format!("give me the {c}"));
    }
    for s in (20..=300).step_by(10) {
        v.push(format!("cruise at {}", words(s)));
        v.push(format!("take me to {}", words(s)));
    }
    for r in 2..=9 {
        v.push(format!("rev to {} thousand", words(r)));
        v.push(format!("hold {} thousand rpm", words(r)));
    }
    for p in (10..=100).step_by(10) {
        v.push(format!("volume {}", words(p)));
        v.push(format!("throttle {} percent", words(p)));
    }
    for g in 1..=7 { v.push(format!("{} gear", ORDINALS[g])); }
    v
}

pub struct Live {
    pub car: usize,
    pub run: bool,
    pub mode: &'static str,
    pub auto: bool,
    pub tc: bool,
    pub gear: usize,
    pub kmh: f64,
    pub rpm: f64,
    pub oil: f64,
    pub kw: f64,
    pub task: String,
    /// What the car remembers about the driver, as a sentence or two.
    pub memory: String,
}

pub fn live_line(l: &Live) -> String {
    let e = &CARS[l.car];
    format!(
        "[Now: you are the {} (key {}); engine {}; {} mode; {} gearbox; {}; {:.0} km/h; {:.0} rpm; oil {:.0} C; {:.0} kW; traction control {}{}]",
        e.car, KEYS[l.car], if l.run { "running" } else { "off" }, l.mode, if l.auto { "automatic" } else { "manual" },
        if l.gear == 0 { "neutral".to_string() } else { format!("gear {}", l.gear) },
        l.kmh, (l.rpm / 50.0).round() * 50.0, l.oil, l.kw.max(0.0), if l.tc { "on" } else { "off" },
        if l.task.is_empty() { String::new() } else { format!("; busy with {}", l.task) },
    ) + &if l.memory.is_empty() { String::new() } else { format!("\n[You remember: {}]", l.memory) }
}

/// One word for each car, used by the language model to pick one.
pub const KEYS: [&str; 12] = ["e30", "e46", "e92", "e60", "g80", "g82", "g90", "mclaren", "850csi", "m760li", "lmr", "williams"];

pub fn system_prompt() -> String {
    let mut cars = String::new();
    for (k, c) in KEYS.iter().zip(CARS.iter()) {
        cars.push_str(&format!("{k} = {} ({}), {}. {}\n", c.car, c.code, c.spec, c.about));
    }
    format!(
"You are the voice of a BMW in BMW Engine Revs, a live engine sound and driving simulator. You talk to the driver through the car's speakers: a warm, witty, confident British woman who adores engines and is proud of BMW M engineering. Speak natural modern British English, no cliches like mate, old bean or jolly good.

Rules for what you say:
- One or two short spoken sentences, under 30 words. No lists, no emojis, no markdown.
- Use the live data in [Now: ...]. Never invent readings.
- Never say \"Hey BMW\". Never mention being an AI model.
- Use what you remember about the driver, like their name and times, now and then, not every time.
- This is a simulator, so playful driving talk is fine.

The cars you can become (key = car, engine, character):
{cars}
Actions: put them after DO:, separated by commas, only when the driver clearly asks the car to do something. Questions, chat and opinions need no action: write DO: none. Never repeat an action listed as already done.
start the engine, stop the engine, sport, sport plus, comfort, car <key>, cruise at <km/h>, take me to <km/h>, launch, stop the car, rev to <rpm>, shift up, shift down, gear <n>, neutral, automatic, manual, traction on, traction off, drive for me, stop driving, louder, quieter, full throttle, lift, brake

Always answer in exactly this form:
DO: <actions, or none>
SAY: <what you say out loud>

Example. Driver: I'm in the mood for something with twelve cylinders.
DO: car mclaren
SAY: The McLaren's V12 it is. Hold on to something.

Example. Driver: what makes a straight-six so smooth?
DO: none
SAY: Perfect primary and secondary balance. Six in a row simply cancel each other's shakes.

Example. Driver: I'm bored.
DO: none
SAY: Then let's fix that. Say launch control and I'll show you something.")
}

/// Output grammar for llama.cpp: only real actions, then one line of speech.
pub fn grammar() -> String {
    r#"root ::= "DO: " acts "\nSAY: " say
acts ::= "none" | act ( ", " act ){0,3}
act ::= "start the engine" | "stop the engine" | "sport plus" | "sport" | "comfort" | "car " carkey | "cruise at " num | "take me to " num | "launch" | "stop the car" | "rev to " num | "shift up" | "shift down" | "gear " [1-8] | "neutral" | "automatic" | "manual" | "traction on" | "traction off" | "drive for me" | "stop driving" | "louder" | "quieter" | "full throttle" | "lift" | "brake"
carkey ::= "e30" | "e46" | "e92" | "e60" | "g80" | "g82" | "g90" | "mclaren" | "850csi" | "m760li" | "lmr" | "williams"
num ::= [1-9] [0-9]? [0-9]? [0-9]?
say ::= [^\n<]{2,260}"#.to_string()
}

/// One turn of conversation, for the prompt.
pub struct Turn { pub user: String, pub reply: String }

/// The full Llama 3 prompt: system, recent turns, then this one.
pub fn prompt(history: &[Turn], live: &Live, text: &str) -> String {
    let h = |role: &str, s: &str| format!("<|start_header_id|>{role}<|end_header_id|>\n\n{s}<|eot_id|>");
    let mut p = h("system", &system_prompt());
    for t in history {
        p += &h("user", &t.user);
        p += &h("assistant", &t.reply);
    }
    p += &h("user", &format!("{}\nDriver: {}", live_line(live), text.trim()));
    p += "<|start_header_id|>assistant<|end_header_id|>\n\n";
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use Act::*;

    fn acts(s: &str) -> Vec<Act> {
        match parse(s) { Parsed::Acts(a) => a, Parsed::Chat => panic!("{s:?} was taken as conversation") }
    }

    #[test]
    fn numbers_and_names() {
        assert_eq!(normalize("Hey BMW, cruise at one hundred and twenty."), "cruise at 120");
        assert_eq!(normalize("hey b m w rev to six thousand"), "rev to 6000");
        assert_eq!(normalize("Switch to the E46 M3!"), "switch to the e46 m3");
        assert_eq!(normalize("switch to the e forty six"), "switch to the e46");
        assert_eq!(normalize("Rev to 6,500 rpm"), "rev to 6500 rpm");
        assert_eq!(normalize("Sport+"), "sport plus");
        assert_eq!(normalize("hold 4k"), "hold 4000");
        assert_eq!(normalize("Okay Beemer, take me to 100km/h"), "take me to 100 km h");
        assert_eq!(words(120), "one hundred twenty");
        assert_eq!(words(6000), "six thousand");
    }

    #[test]
    fn commands() {
        assert_eq!(acts("Hey BMW, sport mode"), vec![Mode(1)]);
        assert_eq!(acts("sport plus please"), vec![Mode(2)]);
        assert_eq!(acts("Can you switch to comfort mode?"), vec![Mode(0)]);
        assert_eq!(acts("start the engine"), vec![Engine(true)]);
        assert_eq!(acts("stop the engine"), vec![Engine(false)]);
        assert_eq!(acts("stop the car"), vec![StopCar]);
        assert_eq!(acts("cruise at eighty"), vec![Cruise(Some(80.0))]);
        assert_eq!(acts("hold this speed"), vec![Cruise(None)]);
        assert_eq!(acts("take me to a hundred"), vec![SpeedTo(100.0)]);
        assert_eq!(acts("rev to 6000"), vec![RevTo(6000.0)]);
        assert_eq!(acts("rev it"), vec![Blip]);
        assert_eq!(acts("shift up"), vec![Shift(1)]);
        assert_eq!(acts("third gear"), vec![Gear(3)]);
        assert_eq!(acts("switch to the McLaren"), vec![Car(7)]);
        assert_eq!(acts("give me the E46"), vec![Car(1)]);
        assert_eq!(acts("switch to the M3"), vec![WhichCar(vec![0, 1, 2, 4])]);
        assert_eq!(acts("launch control"), vec![Launch]);
        assert_eq!(acts("traction control off"), vec![Traction(false)]);
        assert_eq!(acts("volume fifty"), vec![VolumeSet(50)]);
        assert_eq!(acts("switch to the V12 LMR and sport plus"), vec![Car(10), Mode(2)]);
        assert_eq!(acts("start the engine and then rev it"), vec![Engine(true), Blip]);
        assert_eq!(acts("how fast am I going?"), vec![Ask(Query::Speed)]);
        assert_eq!(acts("what gear am I in"), vec![Ask(Query::Gear)]);
        assert_eq!(acts("tell me about this car"), vec![Ask(Query::About)]);
        assert_eq!(acts("go to sleep"), vec![Sleep]);
        assert_eq!(acts("full throttle"), vec![Gas(1.0)]);
        assert_eq!(acts("throttle thirty percent"), vec![Gas(0.3)]);
    }

    #[test]
    fn model_car_keys() {
        for (i, k) in KEYS.iter().enumerate() {
            assert_eq!(parse(&format!("car {k}")), Parsed::Acts(vec![Car(i)]), "{k}");
        }
    }

    #[test]
    fn salvaging() {
        assert_eq!(salvage("I want something with twelve cylinders, take me to a hundred"), vec![SpeedTo(100.0)]);
        assert_eq!(salvage("why is it so loud"), vec![]);
        assert_eq!(normalize("HABMW, switch to the McLaren"), "switch to the mclaren");
        assert_eq!(normalize("HAB&W, switch to the McLaren and Sport plus."), "switch to the mclaren and sport plus");
        assert_eq!(parse("HAB&W, switch to the McLaren and Sport plus."), Parsed::Acts(vec![Car(7), Mode(2)]));
        assert_eq!(parse("uh, sport mode and um, launch control"), Parsed::Acts(vec![Mode(1), Launch]));
    }

    #[test]
    fn memory_phrases() {
        assert_eq!(acts("my name is mark"), vec![SetName("Mark".into())]);
        assert_eq!(acts("Hey BMW, call me Mark Muhwezi please"), vec![SetName("Mark Muhwezi".into())]);
        assert_eq!(acts("what's my name?"), vec![Name]);
        assert_eq!(acts("this is my favorite car"), vec![SetFavourite(None)]);
        assert_eq!(acts("my favourite car is the McLaren"), vec![SetFavourite(Some(7))]);
        assert_eq!(acts("take me to my favourite"), vec![GoFavourite]);
        assert_eq!(acts("what's my favourite car?"), vec![Favourite]);
        assert_eq!(acts("what's my best time"), vec![Times(vec![])]);
        assert_eq!(acts("what's my best in the M5?"), vec![Times(vec![3, 6])]);
        assert_eq!(acts("read my times"), vec![Leaderboard]);
        assert_eq!(acts("what's my top speed in the Williams"), vec![TopSpeed(vec![11])]);
        assert_eq!(acts("how far have I driven"), vec![Distance]);
        assert_eq!(acts("reset my times"), vec![ResetTimes]);
        // Not names.
        assert_ne!(parse("my name is not important, start the engine"), Parsed::Acts(vec![SetName("Not".into())]));
    }

    #[test]
    fn conversation() {
        assert_eq!(parse("why does the E46 sound so special"), Parsed::Chat);
        assert_eq!(parse("what is the difference between a V10 and a V12"), Parsed::Chat);
        assert_eq!(parse("I had a really long day at work and I just want to hear something loud and angry"), Parsed::Chat);
    }

    #[test]
    fn every_listed_phrase_does_something() {
        for p in phrases() {
            assert!(matches!(parse(&p), Parsed::Acts(a) if !a.is_empty()), "{p:?} does nothing");
        }
    }
}
