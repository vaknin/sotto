-- Sotto dictation. Append this to ~/.config/hypr/bindings.lua (Omarchy). The text goes to the window it was started in.
-- ALT + SPACE (start, or stop and paste) and push-to-talk are Omarchy's own dictation keys;
-- ~/.config/omarchy/defaults/dictation points them at Sotto.
-- An Alt shortcut leaves the app a lone tap of Alt, which can open its menu; a Shift tap
-- in between prevents that.
local sotto_bin = os.getenv("HOME") .. "/.local/bin/sotto"
local function sotto(command)
  return function()
    hl.dispatch(hl.dsp.send_key_state({ mods = "ALT", key = "code:50", state = "down" }))
    hl.dispatch(hl.dsp.send_key_state({ mods = "ALT", key = "code:50", state = "up" }))
    if command then hl.exec_cmd(sotto_bin .. " " .. command) end
  end
end
hl.bind("ALT + SPACE", sotto(), { description = "Sotto: keep Alt+Space from opening menus", non_consuming = true })
-- ALT + RETURN overrides tmux's M-Enter split.
hl.bind("ALT + RETURN", sotto("send"), { description = "Sotto: dictate, or stop and send" })
hl.bind("CTRL + ALT + RETURN", sotto("send-done"), { description = "Sotto: dictate, or stop, send and be done with it" })
hl.bind("ALT + ESCAPE", sotto("cancel"), { description = "Sotto: cancel" })
o.bind("SUPER + ALT + H", "Sotto: earlier dictations", sotto_bin .. " history")
-- Hyprland can miss the release of a held key when another key was pressed meanwhile, so
-- letting go of F9 (75) or Right Alt (108) also ends push-to-talk here.
hl.on("input.keyboard.key", function(code, _, state)
  if state == 0 and (code == 75 or code == 108) then hl.exec_cmd("omarchy-dictation stop") end
end)
