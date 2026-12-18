//! Settings in %APPDATA%\Snipper\snipper.ini, plus the "start with Windows" registry value.
use std::path::PathBuf;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// Configurable shortcuts: name in the ini file, label, default.
pub const KEYS: [(&str, &str, &str); 4] = [
    ("snip", "Take a screenshot", "PrintScreen"),
    ("snip_alt", "Take a screenshot (second)", "Ctrl+Alt+S"),
    ("fullscreen", "Screenshot full screen", "Ctrl+PrintScreen"),
    ("record", "Start or stop recording", "Ctrl+Alt+R"),
];

#[derive(Clone)]
pub struct Config {
    pub keys: [String; 4], // same order as KEYS; empty = off
    pub fps: u32,
    pub animations: bool,
    pub system_audio: bool,
    pub mic: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { keys: KEYS.map(|k| k.2.to_string()), fps: 30, animations: true, system_audio: true, mic: false }
    }
}

pub fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Snipper").join("snipper.ini")
}

impl Config {
    pub fn load() -> Config {
        std::fs::read_to_string(path()).map(|t| Config::parse(&t)).unwrap_or_default()
    }

    /// Changes the stored settings. Starts from the file because the tray app and the Settings window both write it.
    pub fn update(change: impl FnOnce(&mut Config)) -> Config {
        let mut c = Config::load();
        change(&mut c);
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, c.format());
        c
    }

    fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for (k, v) in text.lines().filter(|l| !l.trim_start().starts_with(';')).filter_map(|l| l.split_once('=')) {
            let (k, v) = (k.trim(), v.trim());
            match k {
                "fps" => c.fps = if v == "60" { 60 } else { 30 },
                "animations" => c.animations = v == "1",
                "system_audio" => c.system_audio = v == "1",
                "microphone" => c.mic = v == "1",
                _ => {
                    if let Some(i) = KEYS.iter().position(|n| n.0 == k) {
                        c.keys[i] = v.into();
                    }
                }
            }
        }
        c
    }

    fn format(&self) -> String {
        let mut s = String::from("; Snipper settings. Change them in the tray menu under Settings.\r\n");
        for (k, v) in KEYS.iter().zip(&self.keys) {
            s += &format!("{}={v}\r\n", k.0);
        }
        s + &format!(
            "fps={}\r\nanimations={}\r\nsystem_audio={}\r\nmicrophone={}\r\n",
            self.fps, self.animations as u8, self.system_audio as u8, self.mic as u8
        )
    }
}

const NAMED: [(&str, VIRTUAL_KEY); 14] = [
    ("PrintScreen", VK_SNAPSHOT),
    ("Pause", VK_PAUSE),
    ("Insert", VK_INSERT),
    ("Delete", VK_DELETE),
    ("Home", VK_HOME),
    ("End", VK_END),
    ("PageUp", VK_PRIOR),
    ("PageDown", VK_NEXT),
    ("Space", VK_SPACE),
    ("Up", VK_UP),
    ("Down", VK_DOWN),
    ("Left", VK_LEFT),
    ("Right", VK_RIGHT),
    ("PrtSc", VK_SNAPSHOT), // accepted when reading, never written
];
const MODS: [(&str, HOT_KEY_MODIFIERS); 4] = [("Ctrl", MOD_CONTROL), ("Alt", MOD_ALT), ("Shift", MOD_SHIFT), ("Win", MOD_WIN)];

/// Parses "Ctrl+Alt+S" into RegisterHotKey arguments.
pub fn parse_hotkey(s: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let (mut mods, mut key) = (HOT_KEY_MODIFIERS(0), None);
    for p in s.split('+').map(str::trim) {
        if let Some(m) = MODS.iter().find(|m| m.0.eq_ignore_ascii_case(p)) {
            mods |= m.1;
            continue;
        }
        let vk = if let Some(n) = NAMED.iter().find(|n| n.0.eq_ignore_ascii_case(p)) {
            n.1 .0 as u32
        } else if p.len() == 1 && p.as_bytes()[0].is_ascii_alphanumeric() {
            p.as_bytes()[0].to_ascii_uppercase() as u32
        } else {
            let n: u32 = p.strip_prefix(['f', 'F'])?.parse().ok().filter(|n| (1..=24).contains(n))?;
            VK_F1.0 as u32 + n - 1
        };
        if key.replace(vk).is_some() {
            return None;
        }
    }
    key.map(|k| (mods, k))
}

/// "Ctrl+Alt+" for a set of modifiers.
pub fn format_mods(mods: HOT_KEY_MODIFIERS) -> String {
    MODS.iter().filter(|m| mods.contains(m.1)).map(|m| format!("{}+", m.0)).collect()
}

/// The reverse of `parse_hotkey`; None for keys that cannot be a shortcut.
pub fn format_hotkey(mods: HOT_KEY_MODIFIERS, vk: u32) -> Option<String> {
    let key = match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        _ => NAMED.iter().find(|n| n.1 .0 as u32 == vk)?.0.to_string(),
    };
    Some(format_mods(mods) + &key)
}

/// Whether a shortcut would get in the way of normal typing, such as a bare letter.
pub fn blocks_typing(mods: HOT_KEY_MODIFIERS, vk: u32) -> bool {
    let special = (0x70..=0x87).contains(&vk) || vk == VK_SNAPSHOT.0 as u32 || vk == VK_PAUSE.0 as u32;
    !special && !mods.contains(MOD_CONTROL) && !mods.contains(MOD_ALT) && !mods.contains(MOD_WIN)
}

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("Snipper"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

pub fn set_autostart(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let v = HSTRING::from(format!("\"{}\"", exe.display()));
            let bytes = (v.len() + 1) * 2;
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Snipper"), REG_SZ.0, Some(v.as_ptr() as _), bytes as u32);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Snipper"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys() {
        assert_eq!(parse_hotkey("PrintScreen"), Some((HOT_KEY_MODIFIERS(0), 0x2C)));
        assert_eq!(parse_hotkey("ctrl + alt + s"), Some((MOD_CONTROL | MOD_ALT, 0x53)));
        assert_eq!(parse_hotkey("Win+F12"), Some((MOD_WIN, 0x7B)));
        for bad in ["", "Ctrl", "A+B", "F25", "Ctrl+nope", "é"] {
            assert_eq!(parse_hotkey(bad), None, "{bad}");
        }
        for s in ["PrintScreen", "Ctrl+Alt+Shift+Win+A", "Shift+F24", "Alt+PageUp", "Ctrl+7"] {
            let (m, k) = parse_hotkey(s).unwrap();
            assert_eq!(format_hotkey(m, k).as_deref(), Some(s));
        }
        assert_eq!(format_hotkey(MOD_CONTROL, 0x11), None);
    }

    #[test]
    fn typing_keys_need_a_modifier() {
        let blocked = |s| parse_hotkey(s).map(|(m, k)| blocks_typing(m, k)).unwrap();
        assert!(blocked("A") && blocked("Shift+A") && blocked("Home"));
        assert!(!blocked("Ctrl+A") && !blocked("F9") && !blocked("PrintScreen"));
    }

    #[test]
    fn settings_round_trip_and_read_the_first_version() {
        let mut c = Config { fps: 60, animations: false, mic: true, ..Config::default() };
        c.keys[1].clear();
        let d = Config::parse(&c.format());
        assert_eq!((d.keys, d.fps, d.animations, d.system_audio, d.mic), (c.keys, 60, false, true, true));
        let old = Config::parse("; comment\r\nsnip=F9\r\nsnip_alt=\r\nrecord=Ctrl+Alt+R\r\nsystem_audio=0\r\n");
        assert_eq!((old.keys[0].as_str(), old.keys[1].as_str(), old.fps, old.animations, old.system_audio), ("F9", "", 30, true, false));
    }
}
