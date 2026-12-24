# Installing Sotto (instructions for an AI agent)

You are installing Sotto for a user on an Omarchy (Arch Linux, Hyprland) machine. Sotto is one Rust
program, `sotto`, running as a systemd user service. It records the microphone, transcribes and cleans
up the text while the user talks, and pastes it into the window the dictation started in. Three more
parts matter: the speech engine (programs and models that are not in this repository), a small Hyprland
plugin that Sotto builds and loads by itself, and the keyboard shortcuts.

Follow the steps in order. Do not use sudo without asking the user first, and show them each sudo
command before you run it. If a step fails, stop and explain why; don't retry in a loop or work around
it. Only report something as working if you checked it.

Sotto has been used on one machine so far: Omarchy, Hyprland 0.57.2, AMD graphics.

## 1. Look before you change anything (no sudo)

```sh
. /etc/os-release && echo "$ID ${ID_LIKE:-}"
command -v omarchy; hyprctl version | head -1
command -v sotto; ls -d ~/.local/src/sotto ~/.local/share/sotto/engine 2>/dev/null
ls -d /opt/superwhisper ~/.local/share/superwhisper/models 2>/dev/null; cat /opt/superwhisper/VERSION
cat ~/.config/omarchy/defaults/dictation 2>/dev/null
```

- If this isn't Omarchy with Hyprland, stop and tell the user: the history menu, the colours, the
  shortcuts and the plugin depend on it.
- If `sotto` is already installed, go to **Updating**.
- If there is no engine folder and no Superwhisper 1.4.1, stop and tell the user. Sotto can't
  transcribe without those files, and there is no other source for them here.
- Note the current dictation app (the last command), so you can tell the user what is replaced.

## 2. Install the dependencies (needs sudo)

| Distro | Command |
|---|---|
| Omarchy, Arch | `sudo pacman -S --needed git base-devel pkgconf hyprland pixman libdrm pipewire-audio fontconfig` |

The compiler and the Hyprland headers are needed after installation too: Sotto rebuilds its plugin
when Hyprland is updated. A current stable Rust is needed as well; Sotto is developed with 1.100. If
`cargo --version` is missing or much older, ask the user whether to install it with
`sudo pacman -S rust` or with rustup.

## 3. Copy the speech engine (no sudo)

These files belong to Superwhisper. Copy them from the user's own installation for use on this
machine, and don't upload or share them. The two `.gguf` models are only there if Superwhisper's
offline models have been downloaded.

```sh
umask 077
e=~/.local/share/sotto/engine; m=~/.local/share/superwhisper/models
mkdir -p $e/bin $e/lib $e/models
cp /opt/superwhisper/bin/{asr-worker,cleanup-worker-vulkan,libsuperwhisper-vulkan-shaders.so} $e/bin/
cp -L /opt/superwhisper/lib/libonnxruntime.so $e/lib/
cp /opt/superwhisper/templates/qwen3.jinja $e/
cp $m/{parakeet-tdt-0.6b-v3-Q4_K_M.gguf,s1-mini-v080-iq4_xs.gguf,vad-v2.onnx} $e/models/
```

This takes about 950 MB. Superwhisper doesn't have to stay installed afterwards, but don't remove it
unless the user asks.

## 4. Build and install Sotto (no sudo)

```sh
git clone https://github.com/vaknin/sotto ~/.local/src/sotto
cd ~/.local/src/sotto
cargo build --release
install -Dm755 target/release/sotto ~/.local/bin/sotto
install -Dm755 contrib/omarchy-dictation-sotto ~/.local/bin/omarchy-dictation-sotto
install -Dm644 sotto.service ~/.config/systemd/user/sotto.service
systemctl --user daemon-reload
systemctl --user enable --now sotto
```

Tell the user before the last command: when Sotto starts, it builds a plugin and loads it into the
running Hyprland. The plugin lends the keyboard to an unfocused window for the few milliseconds a
paste takes. If it can't be built or loaded, Sotto switches windows for a moment instead.

## 5. Set up the shortcuts (no sudo)

This edits files the user owns and replaces their current dictation app on Omarchy's dictation keys
(Alt+Space, and F9 or Right Alt held down). Tell the user before doing it. Look in
`~/.config/hypr/bindings.lua` for shortcuts already on Alt+Enter, Alt+Escape and Super+Alt+H, and
agree with the user on what to do about any you find. If another dictation app is running, ask
before stopping it.

```sh
cd ~/.local/src/sotto
cp ~/.config/hypr/bindings.lua ~/.config/hypr/bindings.lua.bak.$(date +%s)
cat contrib/bindings.lua >> ~/.config/hypr/bindings.lua
mkdir -p ~/.config/omarchy/defaults
echo sotto > ~/.config/omarchy/defaults/dictation
hyprctl reload
hyprctl configerrors
```

`hyprctl configerrors` should print nothing.

## 6. Check it works (no sudo)

```sh
sotto status
hyprctl sotto-relay
journalctl --user -u sotto -n 20 -o cat --no-pager
```

- `sotto status` should say `idle`.
- `hyprctl sotto-relay` should say `ready`. The first build takes around ten seconds. `unknown request`
  means the plugin isn't loaded; the log line starting with `relay:` says why.
- The log should say `ready` and `relay: ready`.

Then ask the user to dictate a sentence into a text field. The log then shows `recorded N s`. If nothing
is pasted, look at the log and at `sotto last`, which prints the latest text.

## 7. Tell the user how to use it

1. Press **Alt+Space** and talk.
2. Press **Alt+Space** again to paste, **Alt+Enter** to paste and press Enter, or **Ctrl+Alt+Enter** to
   paste and press Ctrl+Enter. It is fine to be in another window or workspace by then. **Alt+Escape** cancels.
3. **Super+Alt+H** lists earlier dictations; picking one pastes it.

Holding **F9** or **Right Alt** also works: talk while it is held.

## Updating

```sh
cd ~/.local/src/sotto && git pull && cargo build --release
systemctl --user stop sotto
install -Dm755 target/release/sotto ~/.local/bin/sotto
systemctl --user start sotto
```

## Uninstalling

```sh
systemctl --user disable --now sotto
for p in ~/.local/share/sotto/relay/*.so; do hyprctl plugin unload "$p"; done
rm -f ~/.local/bin/sotto ~/.local/bin/omarchy-dictation-sotto ~/.config/systemd/user/sotto.service \
  ~/.config/omarchy/defaults/dictation
systemctl --user daemon-reload
```

Remove the Sotto block from the end of `~/.config/hypr/bindings.lua`, then run `hyprctl reload`.
`~/.local/share/sotto` keeps the user's dictation history and the engine; ask before deleting it.
