//! The Settings window. Runs as its own short-lived process (`--settings`); the tray app releases its shortcuts
//! while it is open and reloads them when it closes. Every change is saved at once. A click elsewhere closes it.
use crate::config::{self, blocks_typing, format_hotkey, format_mods, parse_hotkey, Config, KEYS};
use crate::gfx::*;
use crate::panels::{round_corners, track_leave};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: PCWSTR = w!("SnipperSettings");
const PRINT_SCREEN: usize = 99; // hotkey id used while listening for keys
const SIZE: (f32, f32) = (440.0, 454.0); // at 100 % scaling, like all numbers in `layout`
const HEADER: f32 = 52.0;

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Key(usize),
    Clear(usize),
    Fps(u32),
    Animations,
    Autostart,
    Reset,
    Close,
}

struct State {
    cfg: Config,
    autostart: bool,
    scale: f32,
    fonts: Fonts,
    hits: Vec<(Hit, RECT)>,
    hot: Option<Hit>,
    listening: Option<usize>,
    error: Option<String>,
    /// Where the 30/60 highlight and the two switch knobs are drawn, 0 to 1; they glide to their real position.
    at: [f32; 3],
    closing: bool,
}

pub fn run() -> Result<()> {
    unsafe {
        register_class(CLASS, Some(wndproc), IDC_ARROW);
        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let (_, work, scale) = monitor_info(MonitorFromPoint(cur, MONITOR_DEFAULTTONEAREST));
        let (w, h) = ((SIZE.0 * scale) as i32, (SIZE.1 * scale) as i32);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED, CLASS, w!("Snipper settings"), WS_POPUP,
            (work.left + work.right - w) / 2, (work.top + work.bottom - h) / 2, w, h, None, None, Some(instance()), None,
        )?;
        set_opacity(hwnd, 0.0);
        round_corners(hwnd);
        let mut st = State {
            cfg: Config::load(),
            autostart: config::autostart(),
            scale,
            fonts: Fonts::new(scale),
            hits: vec![],
            hot: None,
            listening: None,
            error: None,
            at: [0.0; 3],
            closing: false,
        };
        st.at = st.resting();
        st.apply_animations();
        st.layout();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(st)) as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
        fade_in(&[hwnd], 180.0, (14.0 * scale) as i32);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

fn held_mods() -> HOT_KEY_MODIFIERS {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) < 0 };
    let mut m = HOT_KEY_MODIFIERS(0);
    for (keys, flag) in [([VK_CONTROL; 2], MOD_CONTROL), ([VK_MENU; 2], MOD_ALT), ([VK_SHIFT; 2], MOD_SHIFT), ([VK_LWIN, VK_RWIN], MOD_WIN)] {
        if keys.into_iter().any(down) {
            m |= flag;
        }
    }
    m
}

impl State {
    fn s(&self, v: f32) -> i32 {
        (v * self.scale) as i32
    }

    fn row(&self, i: usize) -> RECT {
        let y = if i < KEYS.len() { 82.0 } else { 98.0 }; // the second group sits below a divider
        rect(self.s(20.0), self.s(y + 42.0 * i as f32), self.s(400.0), self.s(36.0))
    }

    fn layout(&mut self) {
        let s = |v: f32| (v * self.scale) as i32;
        let mut h = vec![];
        for i in 0..KEYS.len() {
            let r = self.row(i);
            h.push((Hit::Key(i), rect(r.right - s(216.0), r.top, s(180.0), s(36.0))));
            h.push((Hit::Clear(i), rect(r.right - s(32.0), r.top, s(32.0), s(36.0))));
        }
        let r = self.row(4);
        h.push((Hit::Fps(30), rect(r.right - s(176.0), r.top, s(88.0), s(36.0))));
        h.push((Hit::Fps(60), rect(r.right - s(88.0), r.top, s(88.0), s(36.0))));
        let r = self.row(5);
        h.push((Hit::Animations, rect(r.right - s(44.0), r.top + s(6.0), s(44.0), s(24.0))));
        let r = self.row(6);
        h.push((Hit::Autostart, rect(r.right - s(44.0), r.top + s(6.0), s(44.0), s(24.0))));
        h.push((Hit::Reset, rect(s(12.0), s(406.0), s(130.0), s(36.0))));
        h.push((Hit::Close, rect(r.right - s(32.0), s(12.0), s(32.0), s(32.0))));
        self.hits = h;
    }

    fn resting(&self) -> [f32; 3] {
        [self.cfg.fps == 60, self.cfg.animations, self.autostart].map(|on| on as u8 as f32)
    }

    fn apply_animations(&self) {
        ANIMATIONS.store(self.cfg.animations, std::sync::atomic::Ordering::Relaxed);
    }

    unsafe fn listen(&mut self, hwnd: HWND, row: Option<usize>) {
        self.listening = row;
        // Print Screen sends no key-down message and Windows may take it for itself.
        crate::prtsc::capture(hwnd, row.map(|_| PRINT_SCREEN));
        if row.is_some() {
            self.error = None;
        }
    }

    unsafe fn pressed(&mut self, hwnd: HWND, mods: HOT_KEY_MODIFIERS, vk: u32) {
        let Some(i) = self.listening else { return };
        let problem = match format_hotkey(mods, vk) {
            None => Some("That key can't be used as a shortcut".to_string()),
            Some(_) if blocks_typing(mods, vk) => Some("Add Ctrl, Alt or Win to that key".into()),
            Some(name) => {
                if let Some(j) = (0..KEYS.len()).find(|&j| j != i && parse_hotkey(&self.cfg.keys[j]) == Some((mods, vk))) {
                    Some(format!("{name} is already used for \"{}\"", KEYS[j].1))
                } else if RegisterHotKey(Some(hwnd), 1, mods, vk).is_err() {
                    Some(format!("{name} is used by Windows or another app"))
                } else {
                    let _ = UnregisterHotKey(Some(hwnd), 1);
                    self.cfg = Config::update(|c| c.keys[i] = name);
                    None
                }
            }
        };
        self.listen(hwnd, None);
        self.error = problem;
    }

    unsafe fn click(&mut self, hwnd: HWND, hit: Option<Hit>) {
        let was = self.listening;
        self.listen(hwnd, None);
        match hit {
            Some(Hit::Key(i)) if was != Some(i) => self.listen(hwnd, Some(i)),
            Some(Hit::Clear(i)) => {
                self.error = None;
                self.cfg = Config::update(|c| c.keys[i].clear());
            }
            Some(Hit::Fps(f)) => self.cfg = Config::update(|c| c.fps = f),
            Some(Hit::Animations) => self.cfg = Config::update(|c| c.animations ^= true),
            Some(Hit::Autostart) => {
                config::set_autostart(!self.autostart);
                self.autostart = config::autostart();
            }
            Some(Hit::Reset) => {
                self.error = None;
                self.cfg = Config::update(|c| {
                    let d = Config::default();
                    (c.keys, c.fps, c.animations) = (d.keys, d.fps, d.animations);
                });
            }
            Some(Hit::Close) => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            _ => {}
        }
        self.apply_animations();
        SetTimer(Some(hwnd), 1, 10, None); // lets the highlight and the switch glide
    }

    fn paint(&self, dc: HDC, all: &RECT) {
        fill(dc, all, BG);
        let f = &self.fonts;
        let s = |v: f32| self.s(v);
        text(dc, f.title, "Settings", &rect(s(20.0), s(10.0), s(300.0), s(36.0)), FG, DT_LEFT);
        let (note, color) = match (&self.error, self.listening) {
            (Some(e), _) => (e.as_str(), 0xFF8A7E),
            (_, Some(_)) => ("Press the new shortcut, or Esc to cancel", MUTED),
            _ => ("Click a shortcut to change it", MUTED),
        };
        text(dc, f.text, note, &rect(s(20.0), s(50.0), s(400.0), s(24.0)), color, DT_LEFT);
        for (i, t) in KEYS.iter().map(|k| k.1).chain(["Recording smoothness", "Smooth animations", "Start with Windows"]).enumerate() {
            text(dc, f.text, t, &self.row(i), FG, DT_LEFT);
        }
        for y in [257.0, 397.0] {
            fill(dc, &rect(s(20.0), s(y), s(400.0), s(1.0)), HOVER);
        }
        // 30/60 selector: one track with a highlight that slides.
        let r = self.row(4);
        let track = rect(r.right - s(176.0), r.top, s(176.0), s(36.0));
        round(dc, &track, s(6.0), HOVER);
        let x = track.left + (s(88.0) as f32 * self.at[0]).round() as i32;
        round(dc, &rect(x + s(3.0), track.top + s(3.0), s(82.0), s(30.0)), s(5.0), RED);
        for (hit, r) in &self.hits {
            let hover = self.hot == Some(*hit);
            let plain = if hover { ON } else { HOVER };
            let (bg, t) = match *hit {
                Hit::Key(i) if self.listening == Some(i) => {
                    let m = format_mods(held_mods());
                    (RED, if m.is_empty() { "Press keys".into() } else { m.replace('+', " + ") })
                }
                Hit::Key(i) if self.cfg.keys[i].is_empty() => (plain, "Off".into()),
                Hit::Key(i) => (plain, self.cfg.keys[i].replace('+', " + ").replace("PrintScreen", "Print Screen")),
                Hit::Clear(i) => {
                    if !self.cfg.keys[i].is_empty() {
                        button(dc, f, self.scale, r, "\u{E711}", "", hover.then_some(HOVER), MUTED);
                    }
                    continue;
                }
                Hit::Fps(n) => {
                    let on = self.cfg.fps == n;
                    text(dc, f.text, &format!("{n} fps"), r, if on || hover { FG } else { MUTED }, DT_CENTER);
                    continue;
                }
                Hit::Animations | Hit::Autostart => {
                    let at = self.at[if *hit == Hit::Animations { 1 } else { 2 }];
                    round(dc, r, height(r) / 2, mix(if hover { 0x5A5F69 } else { ON }, RED, at));
                    let d = height(r) - s(6.0);
                    let x = r.left + s(3.0) + ((width(r) - d - s(6.0)) as f32 * at).round() as i32;
                    round(dc, &rect(x, r.top + s(3.0), d, d), d / 2, 0xFFFFFF);
                    continue;
                }
                Hit::Reset => {
                    text(dc, f.text, "Reset to defaults", &RECT { left: s(20.0), ..*r }, if hover { FG } else { MUTED }, DT_LEFT);
                    continue;
                }
                Hit::Close => {
                    button(dc, f, self.scale, r, "\u{E711}", "", hover.then_some(HOVER), if hover { FG } else { MUTED });
                    continue;
                }
            };
            round(dc, r, self.s(6.0), bg);
            text(dc, f.text, &t, r, FG, DT_CENTER);
        }
    }
}

/// Blends two colours; `t` = 0 gives `a`, 1 gives `b`.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    [16, 8, 0].iter().fold(0, |out, sh| {
        let (x, y) = ((a >> sh & 0xFF) as f32, (b >> sh & 0xFF) as f32);
        out | ((x + (y - x) * t) as u32) << sh
    })
}

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut State;
        if p.is_null() {
            return DefWindowProcW(h, m, w, l);
        }
        let st = &mut *p;
        let listening = st.listening.is_some();
        match m {
            WM_PAINT => {
                buffered(h, |dc, r| st.paint(dc, &r));
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEMOVE => {
                let pt = mouse(l);
                let hot = st.hits.iter().find(|x| contains(&x.1, pt)).map(|x| x.0);
                track_leave(h);
                if hot == st.hot {
                    return LRESULT(0);
                }
                st.hot = hot;
            }
            WM_MOUSELEAVE => st.hot = None,
            WM_NCHITTEST => {
                // The header moves the window.
                let mut pt = mouse(l);
                let _ = ScreenToClient(h, &mut pt);
                let on_button = st.hits.iter().any(|x| contains(&x.1, pt));
                return LRESULT(if pt.y < st.s(HEADER) && !on_button { HTCAPTION } else { HTCLIENT } as isize);
            }
            WM_TIMER => {
                let resting = st.resting();
                let mut moving = false;
                for (v, to) in st.at.iter_mut().zip(resting) {
                    *v += (to - *v) * if animations() { 0.35 } else { 1.0 };
                    if (to - *v).abs() < 0.01 {
                        *v = to;
                    }
                    moving |= *v != to;
                }
                if !moving {
                    let _ = KillTimer(Some(h), 1);
                }
            }
            // Clicked elsewhere. Not while listening: Win+key shortcuts may open the Start menu for a moment.
            WM_ACTIVATE if w.0 & 0xFFFF == 0 && !listening => {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            WM_CLOSE => {
                if !std::mem::replace(&mut st.closing, true) {
                    fade_out(&[h], 130.0, (10.0 * st.scale) as i32);
                    let _ = DestroyWindow(h);
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let pt = mouse(l);
                let hit = st.hits.iter().find(|x| contains(&x.1, pt)).map(|x| x.0);
                st.click(h, hit);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if listening => match VIRTUAL_KEY(w.0 as u16) {
                VK_ESCAPE => st.listen(h, None),
                VK_CONTROL | VK_MENU | VK_SHIFT | VK_LWIN | VK_RWIN => {} // repaint shows what is held
                vk => st.pressed(h, held_mods(), vk.0 as u32),
            },
            WM_KEYUP | WM_SYSKEYUP if listening && w.0 == VK_SNAPSHOT.0 as usize => st.pressed(h, held_mods(), VK_SNAPSHOT.0 as u32),
            WM_KEYUP | WM_SYSKEYUP if listening => {}
            WM_HOTKEY if w.0 == PRINT_SCREEN => st.pressed(h, HOT_KEY_MODIFIERS(0), VK_SNAPSHOT.0 as u32),
            WM_KEYDOWN if w.0 == VK_ESCAPE.0 as usize => {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            WM_KILLFOCUS => st.listen(h, None),
            WM_DPICHANGED => {
                st.scale = (w.0 & 0xFFFF) as f32 / 96.0;
                st.fonts = Fonts::new(st.scale);
                st.layout();
                let r = *(l.0 as *const RECT);
                let _ = SetWindowPos(h, None, r.left, r.top, width(&r), height(&r), SWP_NOZORDER | SWP_NOACTIVATE);
            }
            WM_DESTROY => {
                crate::prtsc::capture(h, None);
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => return DefWindowProcW(h, m, w, l),
        }
        let _ = InvalidateRect(Some(h), None, false);
        LRESULT(0)
    }
}
