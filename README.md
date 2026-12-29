# rust-bmw-revs

Rev and drive twelve BMW-engined cars in the terminal, with the sound simulated live, and talk to the car.

```
cargo run --release
```

## Talk to the car: "Hey BMW"

The car has a voice assistant that runs entirely on your PC, with no account, API key or internet once it is set up.

- **Say "Hey BMW"** (or press **Tab**), then talk. Press **/** to type to it instead.
- **Commands** happen instantly: "sport plus", "start the engine", "rev to six thousand",
  "cruise at eighty", "take me to a hundred", "launch control" then "go", "stop the car",
  "third gear", "switch to the McLaren", "louder", "start recording".
- **Questions** about the car: "how fast am I going?", "is the oil warm?", "what gear am I in?",
  "tell me about this engine", "which car is fastest?".
- **Anything else** goes to a local language model, which answers in a British voice and can act too:
  "I fancy something with twelve cylinders".
- **It remembers you:** "my name is Mark", "this is my favourite car", "take me to my favourite".
- **It times every run** from standstill, by keys or by voice: nought to 100 and 200, top speed and distance
  per car. New personal bests are announced. Ask "what's my best in the M5?", "read my times", "how far have
  I driven?", or "reset my times" (said twice).
- After it answers, you have a few seconds to reply without saying "Hey BMW" again. "Go to sleep" ends that.
- The engine sound drops while you speak and while the car talks.

### First run

The first `cargo run` downloads the speech models in the background, about **2.3 GB**, into
`%LOCALAPPDATA%\bmw-revs\voice`. The dashboard shows the progress, and basic voice commands work while it
downloads. Each file is pinned to an exact version and checked by SHA-256. To download in the terminal
instead:

```
cargo run --release -- --get-voice
```

| Part | What | Size |
|---|---|---|
| Wake words | Windows speech recognition (built in) | 0 |
| Speech to text | [whisper.cpp](https://github.com/ggml-org/whisper.cpp) b5907 with `ggml-base.en` | 157 MB |
| Language model | [llama.cpp](https://github.com/ggml-org/llama.cpp) b13800 with Llama 3.2 3B Instruct (Q4_K_M) | 2.05 GB |
| Voice | [Piper](https://github.com/rhasspy/piper) 2023.11.14-2 with `en_GB-cori-medium` | 86 MB |

Everything runs on the CPU, with no GPU needed. On a 4-core i5, commands react in about a second, and chat
replies start speaking in about two to three seconds.

### Options

```
cargo run --release -- --no-voice        start without the assistant (or set BMW_VOICE=off)
cargo run --release -- --voice-check     test speech, transcription and the language model, no microphone needed
cargo run --release -- --try "sport plus" "how fast am I going?"   talk to it without a microphone, silently
```

Set `BMW_VOICE_DIR` to keep the models somewhere else. Delete the folder to remove them.

Your name, favourite car, settings and times are kept in `%LOCALAPPDATA%\bmw-revs\profile.json`
(`BMW_PROFILE` to move it). The app starts with the car and settings you last used; `--car` and `--volume`
override them for that run. Runs with auto-drive, or where you brake on the way, are not timed.

The voice needs Windows 10 or 11 for now, with a microphone for speaking (typing works without one).
Headphones help: the microphone then hears you, not the engine.

## Keys

| Key | | Key | |
|---|---|---|---|
| W / ↑ | gas | S / ↓ | brake |
| X / Z | gear up / down | V | clutch |
| ← / → | change car | Space | blip |
| 0–9 | hold the gas | E | ignition |
| A | auto-drive | G | gearbox |
| M | drive mode | T | traction |
| C | microphone | P | place |
| B | bass | R | record |
| Tab | talk | / | type to the car |
| + / − | volume | Q | quit |

**Drive modes:** Comfort softens the throttle, shifts early and keeps the exhaust quiet. Sport is the
original tune. Sport+ sharpens everything, shifts at the redline, pops and crackles on lift-off, and turns
traction control off.
