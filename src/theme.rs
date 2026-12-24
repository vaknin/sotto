//! Colours of the current Omarchy theme.

#[derive(Clone, Copy)]
pub struct Theme {
    pub back: [u8; 3],
    pub text: [u8; 3],
    pub accent: [u8; 3],
    pub muted: [u8; 3],
    pub red: [u8; 3],
    pub orange: [u8; 3],
    pub green: [u8; 3],
}

pub fn load() -> Theme {
    let home = std::env::var("HOME").unwrap_or_default();
    let file = std::fs::read_to_string(format!("{home}/.local/state/omarchy/current/theme/colors.toml")).unwrap_or_default();
    let get = |name: &str, or: [u8; 3]| {
        file.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == name)
            .and_then(|(_, v)| {
                let v = v.trim().trim_matches('"').strip_prefix('#')?;
                let n = u32::from_str_radix(v.get(..6)?, 16).ok()?;
                Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
            })
            .unwrap_or(or)
    };
    Theme {
        back: get("background", [18, 18, 20]),
        text: get("foreground", [225, 225, 225]),
        accent: get("accent", [160, 180, 220]),
        muted: get("dark_foreground", [130, 130, 135]),
        red: get("red", [230, 80, 70]),
        orange: get("orange", [240, 160, 70]),
        green: get("green", [90, 200, 140]),
    }
}
