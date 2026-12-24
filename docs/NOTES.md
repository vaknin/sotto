# Notes on Sotto

For whoever changes the code. Installing it is in [AGENT-INSTALL.md](../AGENT-INSTALL.md).

## Using it

| Keys | What it does |
|---|---|
| Alt+Space | Start, or stop and paste |
| Alt+Enter | Start, or stop, paste and press Enter |
| Ctrl+Alt+Enter | The same as Alt+Enter, and a program that joined puts away what was answered |
| Alt+Escape | Cancel |
| Super+Alt+H | History: pick an earlier dictation and paste it where you are |
| Right Alt or F9, held | Talk while held, paste on release |

The text goes to the window where the dictation was started, even from another workspace. Dictations are kept out of the clipboard history. If a paste fails, the text is in Sotto's own history.

`sotto` without arguments lists the commands.

## Where things are

| Path | What |
|---|---|
| `~/.local/bin/sotto` | The installed program |
| `~/.config/systemd/user/sotto.service` | The service (copy of `sotto.service`) |
| `~/.local/share/sotto/history.jsonl` | History, text only |
| `~/.local/share/sotto/recording-*.s16` | A recording in progress, or one that could not be transcribed |
| `~/.local/share/sotto/engine` | Speech and cleanup programs and models |
| `~/.local/share/sotto/relay` | The built Hyprland plugin |
| `~/.config/hypr/bindings.lua` | Shortcuts, except Alt+Space and push-to-talk (copy of `contrib/bindings.lua`) |
| `~/.config/omarchy/defaults/dictation`, `~/.local/bin/omarchy-dictation-sotto` | Point Omarchy's own dictation keys at Sotto (the script is a copy of `contrib/omarchy-dictation-sotto`) |

The engine comes from Superwhisper 1.4.1 and is not part of this repository: its programs are proprietary, so don't add them. Once the files are in place, Superwhisper itself doesn't need to be installed.

## How it works

- `audio.rs`: microphone (`pw-record`), removal of the microphone's constant offset, voice detection, and cutting into windows of 12–33 s at pauses. Windows overlap by a few seconds.
- `text.rs`: joins the overlapping transcripts and decides what is settled enough to clean. The last sentences are held back so "Tuesday, actually Wednesday" is not split.
- `engine.rs`: runs the two workers. Models are unloaded after 20 minutes without a dictation.
- `app.rs`: programs that take a dictation themselves, to the place it was started in.
- `deliver.rs`: puts the text in the right window and checks that the app really took it.
- `relay.rs`, `relay/relay.cpp`: a Hyprland plugin that lends the keyboard to an unfocused window for the length of a paste.
- `wl.rs`, `draw.rs`: the pill, the clipboard, and the still picture used by the fallback.
- `hypr.rs`, `history.rs`, `theme.rs`, `main.rs`: Hyprland requests, history, Omarchy colours, the service and the commands.

### The relay

It must match the running Hyprland exactly, so Sotto builds it at start whenever the Hyprland version or `relay.cpp` has changed. That needs `g++` and the Hyprland headers. When it can't be used, Sotto switches to the window and back behind a still picture of the screen.

If Hyprland ends while the relay is working, that build is blocked by `~/.local/share/sotto/relay/bad`. Delete the file to try it again.

### Programs that join

A paste goes wherever the cursor is when the text is ready. A program that wants it where the cursor was when the dictation began connects to `$XDG_RUNTIME_DIR/sotto.sock`, sends `join {"pid":1234,"wants":[]}` and keeps the connection. `pid` is its own: a dictation is offered to it when the window in front belongs to that process or one above it. `wants` names the dictations it has a place for from before it was restarted; it is told at once how each stands.

Sotto sends one JSON line for each change, with the dictation's `id` and a `state`:

| `state` | Meaning |
|---|---|
| `recording` | A dictation began. Make a place for it and answer `placed ID`; without that answer the text is pasted as in any window |
| `writing` | It was stopped. `press` is what the key would press after a paste: `enter`, `enter+done` (Enter, and put away what it answers) or empty. Do at once what that key does where the place is. It may be told again after a new `join` |
| `text` | `text` is what was said. Answer `taken ID` once it is safe, or `dropped ID` if the place is gone |
| `failed` | It could not be transcribed, `why` says why. The sound is kept: `again ID` tries once more |
| `nothing` | There is no text and there won't be, `why` says why |
| `gone` | It was cancelled, or pasted after all: remove the place |
| `pressed` | Of no dictation, `id` is 0: Ctrl+Alt+Enter while nothing is recorded. Do what `press` says with what was typed. It starts no dictation in such a program |

`stop ID` ends the recording.

While it is recorded, the program shows it and Sotto's pill does not. The pill comes back when another window has the keyboard, when the program is gone or says `hidden ID` (its place is not on the screen; `shown ID` once it is again), when it did not answer `placed` within 0.3 s, and when the microphone gives no sound.

Every text is in the history too, so none is lost when the program is away.

## Changing it

```sh
cargo test --release
cargo build --release
systemctl --user stop sotto
install -Dm755 target/release/sotto ~/.local/bin/sotto
systemctl --user start sotto
journalctl --user -u sotto -f
```

The log shows room and voice loudness for each recording, how each background paste was delivered, and the pill's frame rate.

Testing without a microphone or the real desktop:

- `sotto file X.wav` transcribes a 16 kHz mono WAV (it expects a plain 44-byte header).
- `SOTTO_MIC` replaces the microphone with a command that writes raw 16 kHz mono s16 audio. `SOTTO_DATA` and `SOTTO_SOCKET` keep a test copy apart from the real one. `SOTTO_VERBOSE=1` logs every step.
- `tests/join.py target/release/sotto WAVS` tries the programs that join, on a display and a Hyprland of its own. It needs `sway` and the installed engine.
- For window tests, run a second Hyprland inside a headless sway. Hyprland 0.57.2 crashes when started headless on its own. Inside sway it asks for `xdg_wm_base` 6 where sway offers 5, so it needs a small preload that asks for 5.

## Known limits

- Text goes to whatever tab or field is active in the original window when it arrives.
- The cleanup model can garble spoken file paths, and only corrects within the last few sentences.
- XWayland windows always use the fallback.
