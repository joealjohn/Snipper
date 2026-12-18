//! Small always-on-top windows: the recording bar with its red frame, and the preview card.
//! All of them are excluded from screen capture, so they never show up in snips or videos.
use crate::gfx::*;
use std::path::{Path, PathBuf};
use std::time::Instant;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe fn panel(class: PCWSTR, r: &RECT, ex: WINDOW_EX_STYLE) -> Result<HWND> {
    let h = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | ex, class, w!("Snipper"), WS_POPUP,
        r.left, r.top, width(r), height(r), None, None, Some(instance()), None,
    )?;
    set_opacity(h, 0.0); // until it is faded in
    // Set this variable to take pictures of Snipper's own panels, for testing.
    if std::env::var_os("SNIPPER_CAPTURABLE_UI").is_none() {
        let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
    }
    Ok(h)
}

pub unsafe fn round_corners(h: HWND) {
    let v = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &v as *const _ as _, 4);
}

unsafe fn redraw(h: HWND) {
    let _ = InvalidateRect(Some(h), None, false);
}

pub unsafe fn track_leave(h: HWND) {
    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
    let _ = TrackMouseEvent(&mut t);
}

// ---------------------------------------------------------------- recording bar

struct Bar {
    main: HWND,
    scale: f32,
    fonts: Fonts,
    started: Option<Instant>,
    audio: &'static str,
    stop: RECT,
    hot: bool,
    saving: bool,
}

pub struct RecordingUi {
    bar: HWND,
    frame: Option<HWND>,
}

/// Posted to the main window when the user presses Stop.
pub const WM_STOP_CLICKED: u32 = WM_APP + 10;

impl RecordingUi {
    pub fn show(main: HWND, region: &RECT, audio: &'static str) -> Result<RecordingUi> {
        unsafe {
            register_class(w!("SnipperBar"), Some(bar_proc), IDC_ARROW);
            register_class(w!("SnipperFrame"), Some(frame_proc), IDC_ARROW);
            let (mon, work, scale) = monitor_info(MonitorFromRect(region, MONITOR_DEFAULTTONEAREST));
            let s = |v: f32| (v * scale) as i32;
            let fonts = Fonts::new(scale);
            let stop_w = button_width(&fonts, scale, "Stop");
            let bw = s(94.0) + text_width(fonts.text, audio) + s(20.0) + stop_w + s(8.0);
            let bh = s(48.0);
            // Below the region, else above it, else inside at the bottom.
            let y = if region.bottom + s(12.0) + bh <= work.bottom {
                region.bottom + s(12.0)
            } else if region.top - s(12.0) - bh >= work.top {
                region.top - s(12.0) - bh
            } else {
                work.bottom - bh - s(16.0)
            };
            let x = ((region.left + region.right - bw) / 2).clamp(work.left, (work.right - bw).max(work.left));
            let bar = panel(w!("SnipperBar"), &rect(x, y, bw, bh), WINDOW_EX_STYLE(0))?;
            let stop = rect(bw - stop_w - s(8.0), s(8.0), stop_w, bh - s(16.0));
            let st = Bar { main, scale, fonts, started: None, audio, stop, hot: false, saving: false };
            SetWindowLongPtrW(bar, GWLP_USERDATA, Box::into_raw(Box::new(st)) as isize);
            round_corners(bar);
            let _ = ShowWindow(bar, SW_SHOWNOACTIVATE);
            SetTimer(Some(bar), 1, 250, None);

            let t = s(3.0);
            let o = RECT { left: region.left - t, top: region.top - t, right: region.right + t, bottom: region.bottom + t };
            let frame = if width(region) >= width(&mon) - 1 && height(region) >= height(&mon) - 1 {
                None
            } else {
                panel(w!("SnipperFrame"), &o, WS_EX_TRANSPARENT).ok()
            };
            if let Some(f) = frame {
                let outer = CreateRectRgn(0, 0, width(&o), height(&o));
                let inner = CreateRectRgn(t, t, width(&o) - t, height(&o) - t);
                CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
                let _ = DeleteObject(inner.into());
                SetWindowRgn(f, Some(outer), false);
                let _ = ShowWindow(f, SW_SHOWNOACTIVATE);
            }
            Ok(RecordingUi { bar, frame })
        }
    }

    /// Separate from `show`, so that the recorder can be started first and is not held up.
    pub fn fade_in(&self) {
        let all: Vec<HWND> = std::iter::once(self.bar).chain(self.frame).collect();
        unsafe {
            all.iter().for_each(|h| { let _ = UpdateWindow(*h); });
            fade_in(&all, 160.0, 0);
        }
    }

    fn with(&self, f: impl FnOnce(&mut Bar)) {
        unsafe {
            let p = GetWindowLongPtrW(self.bar, GWLP_USERDATA) as *mut Bar;
            if !p.is_null() {
                f(&mut *p);
                redraw(self.bar);
            }
        }
    }
    pub fn started(&self) {
        self.with(|b| b.started = Some(Instant::now()))
    }
    pub fn saving(&self) {
        self.with(|b| b.saving = true)
    }
}

impl Drop for RecordingUi {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.bar);
            if let Some(f) = self.frame {
                let _ = DestroyWindow(f);
            }
        }
    }
}

extern "system" fn frame_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if m == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            fill(dc, &ps.rcPaint, RED);
            let _ = EndPaint(h, &ps);
            return LRESULT(0);
        }
        DefWindowProcW(h, m, w, l)
    }
}

extern "system" fn bar_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Bar;
        if p.is_null() {
            return DefWindowProcW(h, m, w, l);
        }
        let b = &mut *p;
        match m {
            WM_PAINT => buffered(h, |dc, r| {
                let s = |v: f32| (v * b.scale) as i32;
                fill(dc, &r, BG);
                let secs = b.started.map_or(0, |t| t.elapsed().as_secs());
                let dot = rect(s(16.0), (r.bottom - s(10.0)) / 2, s(10.0) + 1, s(10.0) + 1);
                let live = b.started.is_some() && !b.saving && secs % 2 == 0;
                round(dc, &dot, s(5.0), if live { RED } else { 0x7A2E28 });
                let time = match (b.saving, b.started) {
                    (true, _) => "Saving".to_string(),
                    (_, None) => "Starting".to_string(),
                    _ if secs >= 3600 => format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60),
                    _ => format!("{:02}:{:02}", secs / 60, secs % 60),
                };
                text(dc, b.fonts.bold, &time, &rect(s(36.0), 0, s(58.0), r.bottom), FG, DT_LEFT);
                text(dc, b.fonts.text, b.audio, &RECT { left: s(94.0), top: 0, right: b.stop.left, bottom: r.bottom }, MUTED, DT_LEFT);
                button(dc, &b.fonts, b.scale, &b.stop, "\u{E71A}", "Stop", Some(if b.hot { 0xFF6A5C } else { RED }), 0xFFFFFF);
            }),
            WM_TIMER => redraw(h),
            WM_NCHITTEST => {
                // Anything but the button drags the bar.
                let mut pt = mouse(l);
                let _ = ScreenToClient(h, &mut pt);
                return LRESULT(if contains(&b.stop, pt) { HTCLIENT } else { HTCAPTION } as isize);
            }
            WM_MOUSEMOVE => {
                if !b.hot {
                    b.hot = true;
                    track_leave(h);
                    redraw(h);
                }
            }
            WM_MOUSELEAVE => {
                b.hot = false;
                redraw(h);
            }
            WM_LBUTTONUP => {
                let _ = PostMessageW(Some(b.main), WM_STOP_CLICKED, WPARAM(0), LPARAM(0));
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(h, GWLP_USERDATA, 0);
                drop(Box::from_raw(p));
            }
            _ => return DefWindowProcW(h, m, w, l),
        }
        LRESULT(0)
    }
}

// ---------------------------------------------------------------- preview card

struct Card {
    path: PathBuf,
    thumb: Option<Bmp>,
    thumb_rect: RECT,
    title: String,
    scale: f32,
    fonts: Fonts,
    buttons: [(&'static str, &'static str, RECT); 4],
    hot: Option<usize>,
    inside: bool,
    ticks: u32,
}

const CARD: PCWSTR = w!("SnipperCard");

pub fn close_card() {
    unsafe {
        if let Ok(h) = FindWindowW(CARD, None) {
            let _ = DestroyWindow(h); // fails harmlessly for another process's window
        }
    }
}

/// Shows the result in the bottom-right corner for a few seconds. `img` is the picture to preview;
/// without it the shell supplies a thumbnail of `path`.
pub fn show_card(path: PathBuf, title: String, img: Option<&Bmp>) -> Result<()> {
    close_card();
    unsafe {
        register_class(CARD, Some(card_proc), IDC_ARROW);
        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let (_, work, scale) = monitor_info(MonitorFromPoint(cur, MONITOR_DEFAULTTONEAREST));
        let s = |v: f32| (v * scale) as i32;
        let (w, pad) = (s(340.0), s(12.0));
        let (tw, th) = (w - pad * 2, s(178.0));
        let shell = if img.is_none() { shell_thumb(&path, tw, th) } else { None };
        let thumb = img.or(shell.as_ref()).and_then(|i| {
            let k = (tw as f32 / i.w as f32).min(th as f32 / i.h as f32).min(1.0);
            let b = Bmp::new(((i.w as f32 * k) as i32).max(1), ((i.h as f32 * k) as i32).max(1)).ok()?;
            SetStretchBltMode(b.dc, HALFTONE);
            let _ = StretchBlt(b.dc, 0, 0, b.w, b.h, Some(i.dc), 0, 0, i.w, i.h, SRCCOPY);
            Some(b)
        });
        let fonts = Fonts::new(scale);
        let (by, bh) = (pad + th + s(36.0), s(34.0));
        let mut x = pad - s(4.0);
        let mut place = |icon, label| {
            let bw = button_width(&fonts, scale, label) - if label == "" { 0 } else { s(10.0) };
            let r = rect(x, by, bw, bh);
            x += bw + s(2.0);
            (icon, label, r)
        };
        let mut buttons = [place("\u{E8A7}", "Open"), place("\u{E838}", "Folder"), place("\u{E74D}", "Delete"), place("\u{E711}", "")];
        let close = &mut buttons[3].2;
        *close = rect(w - pad + s(4.0) - width(close), by, width(close), bh);
        let h = by + bh + s(8.0);
        let hwnd = panel(CARD, &rect(work.right - w - s(16.0), work.bottom - h - s(16.0), w, h), WINDOW_EX_STYLE(0))?;
        let thumb_rect = rect(pad, pad, tw, th);
        let c = Card { path, thumb, thumb_rect, title, scale, fonts, buttons, hot: None, inside: false, ticks: 0 };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(c)) as isize);
        round_corners(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(hwnd);
        fade_in(&[hwnd], 200.0, s(16.0));
        SetTimer(Some(hwnd), 1, 1000, None);
    }
    Ok(())
}

unsafe fn shell_thumb(path: &Path, w: i32, h: i32) -> Option<Bmp> {
    let f: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
    let hb = f.GetImage(SIZE { cx: w, cy: h }, SIIGBF_RESIZETOFIT).ok()?;
    let mut bm = BITMAP::default();
    GetObjectW(hb.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
    let out = Bmp::new(bm.bmWidth.max(1), bm.bmHeight.abs().max(1)).ok();
    if let Some(b) = &out {
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, hb.into());
        let _ = BitBlt(b.dc, 0, 0, b.w, b.h, Some(dc), 0, 0, SRCCOPY);
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
    }
    let _ = DeleteObject(hb.into());
    out
}

pub fn open(path: &Path) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL);
    }
}

fn reveal(path: &Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}

fn recycle(path: &Path) {
    let mut from: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0) as u16,
        ..Default::default()
    };
    unsafe {
        SHFileOperationW(&mut op);
    }
}

extern "system" fn card_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Card;
        if p.is_null() {
            return DefWindowProcW(h, m, w, l);
        }
        let c = &mut *p;
        match m {
            WM_PAINT => buffered(h, |dc, r| {
                let s = |v: f32| (v * c.scale) as i32;
                fill(dc, &r, BG);
                let t = c.thumb_rect;
                fill(dc, &t, 0x101114);
                if let Some(b) = &c.thumb {
                    let (x, y) = (t.left + (width(&t) - b.w) / 2, t.top + (height(&t) - b.h) / 2);
                    let _ = BitBlt(dc, x, y, b.w, b.h, Some(b.dc), 0, 0, SRCCOPY);
                }
                text(dc, c.fonts.text, &c.title, &rect(t.left, t.bottom + s(4.0), width(&t), s(28.0)), FG, DT_LEFT | DT_END_ELLIPSIS);
                for (i, (icon, label, r)) in c.buttons.iter().enumerate() {
                    button(dc, &c.fonts, c.scale, r, icon, label, (c.hot == Some(i)).then_some(HOVER), FG);
                }
            }),
            WM_TIMER => {
                c.ticks = if c.inside { 0 } else { c.ticks + 1 };
                if c.ticks >= 6 {
                    fade_out(&[h], 160.0, (16.0 * c.scale) as i32);
                    let _ = DestroyWindow(h);
                }
            }
            WM_MOUSEMOVE => {
                let pt = mouse(l);
                c.hot = c.buttons.iter().position(|b| contains(&b.2, pt));
                if !c.inside {
                    c.inside = true;
                    track_leave(h);
                }
                redraw(h);
            }
            WM_MOUSELEAVE => {
                c.inside = false;
                c.hot = None;
                redraw(h);
            }
            WM_LBUTTONUP => {
                let pt = mouse(l);
                let on_thumb = contains(&c.thumb_rect, pt).then_some(0);
                if let Some(i) = c.buttons.iter().position(|b| contains(&b.2, pt)).or(on_thumb) {
                    let path = c.path.clone();
                    fade_out(&[h], 100.0, 0);
                    let _ = DestroyWindow(h); // frees `c`
                    match i {
                        0 => open(&path),
                        1 => reveal(&path),
                        2 => recycle(&path),
                        _ => {}
                    }
                }
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(h, GWLP_USERDATA, 0);
                drop(Box::from_raw(p));
            }
            _ => return DefWindowProcW(h, m, w, l),
        }
        LRESULT(0)
    }
}
