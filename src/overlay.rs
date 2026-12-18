//! The full-desktop selection overlay. Runs modally: `select` returns once the user picks or cancels.
use crate::gfx::*;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Shot,
    Record,
}

pub struct Options {
    pub mode: Mode,
    pub system_audio: bool,
    pub mic: bool,
    /// Recorder warming up in the background while the user is still selecting.
    pub recorder: Option<std::process::Child>,
    /// Set when the user pressed the gear instead of capturing.
    pub open_settings: bool,
}

impl Options {
    fn warm_up(&mut self) {
        if self.mode == Mode::Record && self.recorder.is_none() {
            self.recorder = crate::spawn_recorder().ok();
        }
    }
}

pub enum Pick {
    Shot(Bmp),
    Record(RECT),
}

#[derive(Clone, Copy, PartialEq)]
enum Btn {
    Shot,
    Record,
    Full,
    Sys,
    Mic,
    Settings,
    Close,
}

// All rectangles are in overlay coordinates (origin = top-left of the virtual desktop).
struct State<'a> {
    opt: &'a mut Options,
    full: Bmp,
    dim: Bmp,
    back: Bmp,
    origin: POINT,
    windows: Vec<RECT>, // top-most first
    monitor: RECT,      // the one showing the toolbar
    scale: f32,
    fonts: Fonts,
    bar: RECT,
    buttons: Vec<(Btn, RECT)>,
    hot: Option<Btn>,
    down: Option<POINT>,
    down_btn: Option<Btn>,
    cur: POINT,
    result: Option<RECT>,
    done: bool,
}

const CLASS: PCWSTR = w!("SnipperOverlay");

pub fn select(opt: &mut Options) -> Result<Option<Pick>> {
    opt.warm_up();
    unsafe {
        let vs = rect(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        let origin = POINT { x: vs.left, y: vs.top };
        let mut full = Bmp::screen(&vs)?;
        let dim = full.dimmed()?;
        let back = Bmp::new(full.w, full.h)?;
        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let (mon, _, scale) = monitor_info(MonitorFromPoint(cur, MONITOR_DEFAULTTONEAREST));
        let mut st = Box::new(State {
            opt,
            full,
            dim,
            back,
            origin,
            windows: windows_on_screen(origin),
            monitor: shift(&mon, origin),
            scale,
            fonts: Fonts::new(scale),
            bar: RECT::default(),
            buttons: vec![],
            hot: None,
            down: None,
            down_btn: None,
            cur: POINT { x: cur.x - origin.x, y: cur.y - origin.y },
            result: None,
            done: false,
        });
        st.layout();
        register_class(CLASS, Some(wndproc), IDC_CROSS);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED, CLASS, w!("Snipper"), WS_POPUP,
            vs.left, vs.top, width(&vs), height(&vs), None, None, Some(instance()), None,
        )?;
        let p = Box::into_raw(st);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, p as isize);
        set_opacity(hwnd, 0.0);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = UpdateWindow(hwnd);
        // Short, and clicks made meanwhile are queued: a fast drag still starts where it was pressed.
        fade_in(&[hwnd], 110.0, 0);
        let mut msg = MSG::default();
        while !(*p).done {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // A recording starts right away, and must not show the overlay fading.
        if (*p).result.is_none() || (*p).opt.mode == Mode::Shot {
            fade_out(&[hwnd], 90.0, 0);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        let st = Box::from_raw(p);
        let Some(r) = st.result else { return Ok(None) };
        Ok(Some(match st.opt.mode {
            Mode::Shot => Pick::Shot(st.full.crop(&r)?),
            Mode::Record => Pick::Record(shift(&r, POINT { x: -origin.x, y: -origin.y })),
        }))
    }
}

fn shift(r: &RECT, o: POINT) -> RECT {
    RECT { left: r.left - o.x, top: r.top - o.y, right: r.right - o.x, bottom: r.bottom - o.y }
}

/// Visible top-level windows, front to back, so a click can pick the one under the cursor.
fn windows_on_screen(origin: POINT) -> Vec<RECT> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let out = &mut *(l.0 as *mut Vec<RECT>);
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return TRUE;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if cloaked != 0 || ex & WS_EX_TRANSPARENT.0 != 0 {
            return TRUE;
        }
        // Windows hidden from capture (our own bar and card) are not in the picture either.
        let mut affinity = 0u32;
        if GetWindowDisplayAffinity(h, &mut affinity).is_ok() && affinity == WDA_EXCLUDEFROMCAPTURE.0 {
            return TRUE;
        }
        let mut name = [0u16; 32];
        let n = GetClassNameW(h, &mut name) as usize;
        if matches!(String::from_utf16_lossy(&name[..n]).as_str(), "Progman" | "WorkerW") {
            return TRUE;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32).is_ok()
            && width(&r) > 8
            && height(&r) > 8
        {
            out.push(r);
        }
        TRUE
    }
    let mut v: Vec<RECT> = vec![];
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v.iter().map(|r| shift(r, origin)).collect()
}

impl State<'_> {
    fn bounds(&self) -> RECT {
        rect(0, 0, self.full.w, self.full.h)
    }

    fn label(b: Btn) -> &'static str {
        match b {
            Btn::Shot => "Screenshot",
            Btn::Record => "Record",
            Btn::Full => "Full screen",
            Btn::Sys => "System audio",
            Btn::Mic => "Mic",
            Btn::Settings | Btn::Close => "",
        }
    }

    fn layout(&mut self) {
        let scale = self.scale;
        let s = |v: f32| (v * scale) as i32;
        let mut list = vec![Btn::Shot, Btn::Record, Btn::Full];
        if self.opt.mode == Mode::Record {
            list.extend([Btn::Sys, Btn::Mic]);
        }
        list.extend([Btn::Settings, Btn::Close]);
        let (pad, gap, h) = (s(6.0), s(4.0), s(36.0));
        let widths: Vec<i32> = list.iter().map(|b| button_width(&self.fonts, scale, Self::label(*b))).collect();
        let total = widths.iter().sum::<i32>() + gap * (list.len() as i32 - 1) + pad * 2;
        let x0 = self.monitor.left + (width(&self.monitor) - total) / 2;
        self.bar = rect(x0, self.monitor.top + s(16.0), total, h + pad * 2);
        let (mut x, y) = (x0 + pad, self.bar.top + pad);
        self.buttons = list
            .into_iter()
            .zip(widths)
            .map(|(b, w)| {
                let r = rect(x, y, w, h);
                x += w + gap;
                (b, r)
            })
            .collect();
    }

    fn button_at(&self, p: POINT) -> Option<Btn> {
        self.buttons.iter().find(|(_, r)| contains(r, p)).map(|(b, _)| *b)
    }

    fn monitor_at(&self, p: POINT) -> RECT {
        let sp = POINT { x: p.x + self.origin.x, y: p.y + self.origin.y };
        shift(&monitor_info(unsafe { MonitorFromPoint(sp, MONITOR_DEFAULTTONEAREST) }).0, self.origin)
    }

    fn dragging(&self) -> Option<RECT> {
        let (a, b) = (self.down?, self.cur);
        if (a.x - b.x).abs() < 4 && (a.y - b.y).abs() < 4 {
            return None;
        }
        let r = RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x) + 1, bottom: a.y.max(b.y) + 1 };
        intersect(&r, &self.bounds())
    }

    /// What releasing the mouse now would capture: the dragged area, else the window or screen under the cursor.
    fn target(&self) -> Option<RECT> {
        if let Some(r) = self.dragging() {
            return Some(r);
        }
        if self.down.is_none() && contains(&self.bar, self.cur) {
            return None;
        }
        let r = self.windows.iter().find(|r| contains(r, self.cur)).copied().unwrap_or_else(|| self.monitor_at(self.cur));
        intersect(&r, &self.bounds())
    }

    fn press(&mut self, b: Btn) {
        match b {
            Btn::Shot => self.opt.mode = Mode::Shot,
            Btn::Record => {
                self.opt.mode = Mode::Record;
                self.opt.warm_up();
            }
            Btn::Sys => self.opt.system_audio ^= true,
            Btn::Mic => self.opt.mic ^= true,
            Btn::Full => {
                self.result = intersect(&self.monitor, &self.bounds());
                self.done = true;
            }
            Btn::Settings => {
                self.opt.open_settings = true;
                self.done = true;
            }
            Btn::Close => self.done = true,
        }
        self.layout();
        self.hot = self.button_at(self.cur);
    }

    fn paint(&self, hdc: HDC) {
        let dc = self.back.dc;
        let s = |v: f32| (v * self.scale) as i32;
        unsafe {
            let _ = BitBlt(dc, 0, 0, self.back.w, self.back.h, Some(self.dim.dc), 0, 0, SRCCOPY);
        }
        if let Some(r) = self.target() {
            unsafe {
                let _ = BitBlt(dc, r.left, r.top, width(&r), height(&r), Some(self.full.dc), r.left, r.top, SRCCOPY);
            }
            // Screenshots need no outline: the dimmed surroundings already show the area.
            if self.opt.mode == Mode::Record {
                let t = s(2.0).max(1);
                for e in [
                    rect(r.left, r.top, width(&r), t),
                    rect(r.left, r.bottom - t, width(&r), t),
                    rect(r.left, r.top, t, height(&r)),
                    rect(r.right - t, r.top, t, height(&r)),
                ] {
                    fill(dc, &e, RED);
                }
            }
            let label = format!("{} × {}", width(&r), height(&r));
            let (w, h) = (text_width(self.fonts.text, &label) + s(16.0), s(24.0));
            let below = r.bottom + h + s(6.0) <= self.back.h;
            let y = if below { r.bottom + s(6.0) } else { r.bottom - h - s(8.0) };
            let x = if below { r.left } else { r.left + s(8.0) }.clamp(0, (self.back.w - w).max(0));
            let lr = rect(x, y, w, h);
            round(dc, &lr, s(5.0), BG);
            text(dc, self.fonts.text, &label, &lr, FG, DT_CENTER);
        }
        if self.dragging().is_none() {
            round(dc, &self.bar, s(10.0), BG);
            for (b, r) in &self.buttons {
                let (icon, on) = match b {
                    Btn::Shot => ("\u{E722}", self.opt.mode == Mode::Shot),
                    Btn::Record => ("\u{E714}", self.opt.mode == Mode::Record),
                    Btn::Full => ("\u{E740}", false),
                    Btn::Sys => (if self.opt.system_audio { "\u{E767}" } else { "\u{E74F}" }, self.opt.system_audio),
                    Btn::Mic => (if self.opt.mic { "\u{E720}" } else { "\u{F781}" }, self.opt.mic),
                    Btn::Settings => ("\u{E713}", false),
                    Btn::Close => ("\u{E711}", false),
                };
                let bg = match (on, *b) {
                    (true, Btn::Record) => Some(RED),
                    (true, _) => Some(ON),
                    _ => (self.hot == Some(*b)).then_some(HOVER),
                };
                let off = !on && matches!(b, Btn::Sys | Btn::Mic);
                button(dc, &self.fonts, self.scale, r, icon, Self::label(*b), bg, if off { MUTED } else { FG });
            }
        }
        unsafe {
            let _ = BitBlt(hdc, 0, 0, self.back.w, self.back.h, Some(dc), 0, 0, SRCCOPY);
        }
    }
}

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut State;
        if p.is_null() {
            return DefWindowProcW(h, m, w, l);
        }
        let st = &mut *p;
        match m {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                st.paint(dc);
                let _ = EndPaint(h, &ps);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            // The window deliberately spans monitors with different DPI; keep its size.
            WM_DPICHANGED => return LRESULT(0),
            WM_SETCURSOR => {
                let id = if st.down.is_none() && contains(&st.bar, st.cur) { IDC_ARROW } else { IDC_CROSS };
                SetCursor(LoadCursorW(None, id).ok());
                return LRESULT(1);
            }
            WM_MOUSEMOVE => {
                st.cur = mouse(l);
                st.hot = if st.down.is_none() { st.button_at(st.cur) } else { None };
            }
            WM_LBUTTONDOWN => {
                st.cur = mouse(l);
                if contains(&st.bar, st.cur) {
                    st.down_btn = st.button_at(st.cur);
                } else {
                    st.down = Some(st.cur);
                    SetCapture(h);
                }
            }
            WM_LBUTTONUP => {
                st.cur = mouse(l);
                if st.down.is_some() {
                    st.result = st.target();
                    st.done = true;
                    let _ = ReleaseCapture();
                } else if let Some(b) = st.down_btn.take() {
                    if st.button_at(st.cur) == Some(b) {
                        st.press(b);
                    }
                }
            }
            WM_RBUTTONUP | WM_CLOSE => st.done = true,
            WM_KEYDOWN => match VIRTUAL_KEY(w.0 as u16) {
                VK_ESCAPE => st.done = true,
                VK_RETURN => st.press(Btn::Full),
                VK_TAB => st.press(if st.opt.mode == Mode::Shot { Btn::Record } else { Btn::Shot }),
                _ => {}
            },
            _ => return DefWindowProcW(h, m, w, l),
        }
        let _ = InvalidateRect(Some(h), None, false);
        LRESULT(0)
    }
}
