//! Bitmaps, screen grabs, PNG/clipboard output and the few drawing helpers the UI needs.
use std::path::Path;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus as gp;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const BG: u32 = 0x1B1C20;
pub const FG: u32 = 0xF1F3F4;
pub const MUTED: u32 = 0x9AA0A6;
pub const HOVER: u32 = 0x303238;
pub const ON: u32 = 0x4A4E57;
pub const RED: u32 = 0xF04E3E;

pub fn colorref(rgb: u32) -> COLORREF {
    COLORREF((rgb & 0xFF) << 16 | (rgb & 0xFF00) | (rgb >> 16) & 0xFF)
}
pub fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}
pub fn width(r: &RECT) -> i32 {
    r.right - r.left
}
pub fn height(r: &RECT) -> i32 {
    r.bottom - r.top
}
pub fn contains(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}
pub fn intersect(a: &RECT, b: &RECT) -> Option<RECT> {
    let r = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

pub fn init() {
    unsafe {
        let mut token = 0usize;
        let input = gp::GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        gp::GdiplusStartup(&mut token, &input, std::ptr::null_mut());
    }
}

/// Top-down 32-bit bitmap selected into its own memory DC.
pub struct Bmp {
    pub dc: HDC,
    hbmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Bmp {
    pub fn new(w: i32, h: i32) -> Result<Bmp> {
        unsafe {
            let bi = BITMAPINFO { bmiHeader: header(w, -h), ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let hbmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, hbmp.into());
            Ok(Bmp { dc, hbmp, old, bits: bits as _, w, h })
        }
    }

    pub fn pixels(&mut self) -> &mut [u32] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.w as usize * self.h as usize)
        }
    }

    /// Grabs a rectangle of the desktop, in physical screen coordinates.
    pub fn screen(r: &RECT) -> Result<Bmp> {
        unsafe {
            let mut b = Bmp::new(width(r), height(r))?;
            let s = GetDC(None);
            let ok = BitBlt(b.dc, 0, 0, b.w, b.h, Some(s), r.left, r.top, SRCCOPY);
            ReleaseDC(None, s);
            ok?;
            b.opaque();
            Ok(b)
        }
    }

    pub fn crop(&self, r: &RECT) -> Result<Bmp> {
        let mut b = Bmp::new(width(r), height(r))?;
        unsafe { BitBlt(b.dc, 0, 0, b.w, b.h, Some(self.dc), r.left, r.top, SRCCOPY)? };
        b.opaque();
        Ok(b)
    }

    /// GDI leaves alpha at 0, which some programs paste as fully transparent.
    fn opaque(&mut self) {
        self.pixels().iter_mut().for_each(|p| *p |= 0xFF00_0000);
    }

    pub fn dimmed(&mut self) -> Result<Bmp> {
        let mut b = Bmp::new(self.w, self.h)?;
        for (d, s) in b.pixels().iter_mut().zip(self.pixels().iter()) {
            *d = (s >> 1) & 0x7F7F7F;
        }
        Ok(b)
    }

    pub fn save_png(&mut self, path: &Path) -> Result<()> {
        const PNG: GUID = GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
        const FORMAT_32BPP_RGB: i32 = 0x0002_2009;
        let check = |st: gp::Status| {
            if st == gp::Ok {
                Ok(())
            } else {
                Err(Error::new(E_FAIL, format!("could not save {}", path.display())))
            }
        };
        unsafe {
            let _ = GdiFlush();
            let mut img = std::ptr::null_mut();
            check(gp::GdipCreateBitmapFromScan0(self.w, self.h, self.w * 4, FORMAT_32BPP_RGB, Some(self.bits as *const u8), &mut img))?;
            let st = gp::GdipSaveImageToFile(img as _, &HSTRING::from(path), &PNG, std::ptr::null());
            gp::GdipDisposeImage(img as _);
            check(st)
        }
    }

    /// Puts the image on the clipboard as CF_DIB and, when given, as PNG bytes.
    pub fn copy(&mut self, owner: HWND, png: Option<&[u8]>) -> Result<()> {
        let hdr = header(self.w, self.h);
        let mut dib = unsafe { std::slice::from_raw_parts(&hdr as *const _ as *const u8, size_of_val(&hdr)) }.to_vec();
        let w = self.w as usize;
        for row in self.pixels().chunks_exact(w).rev() {
            dib.extend_from_slice(unsafe { std::slice::from_raw_parts(row.as_ptr() as *const u8, w * 4) });
        }
        let put = |fmt: u32, data: &[u8]| -> Result<()> {
            unsafe {
                let h = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
                let p = GlobalLock(h) as *mut u8;
                if p.is_null() {
                    return Err(Error::from_thread());
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                let _ = GlobalUnlock(h);
                SetClipboardData(fmt, Some(HANDLE(h.0)))?;
                Ok(())
            }
        };
        unsafe {
            // Another program can hold the clipboard for a moment.
            let mut tries = 0;
            while let Err(e) = OpenClipboard(Some(owner)) {
                tries += 1;
                if tries > 20 {
                    return Err(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let r = EmptyClipboard().and_then(|_| {
                if let Some(png) = png {
                    let _ = put(RegisterClipboardFormatW(w!("PNG")), png);
                }
                put(8, &dib) // CF_DIB
            });
            let _ = CloseClipboard();
            r
        }
    }
}

impl Drop for Bmp {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.hbmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

fn header(w: i32, h: i32) -> BITMAPINFOHEADER {
    BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: (w * h.abs() * 4) as u32,
        ..Default::default()
    }
}

/// Paints through a back buffer to avoid flicker.
pub unsafe fn buffered(h: HWND, draw: impl FnOnce(HDC, RECT)) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(h, &mut ps);
    let mut r = RECT::default();
    let _ = GetClientRect(h, &mut r);
    if let Ok(b) = Bmp::new(r.right.max(1), r.bottom.max(1)) {
        draw(b.dc, r);
        let _ = BitBlt(dc, 0, 0, r.right, r.bottom, Some(b.dc), 0, 0, SRCCOPY);
    }
    let _ = EndPaint(h, &ps);
}

/// Text and icon fonts for one DPI scale.
pub struct Fonts {
    pub text: HFONT,
    pub bold: HFONT,
    pub icon: HFONT,
    pub title: HFONT,
}

impl Fonts {
    pub fn new(scale: f32) -> Fonts {
        let f = |name: PCWSTR, px: f32, weight: i32| unsafe {
            CreateFontW(
                -(px * scale) as i32, 0, 0, 0, weight, 0, 0, 0,
                DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, name,
            )
        };
        Fonts {
            text: f(w!("Segoe UI"), 13.0, 400),
            bold: f(w!("Segoe UI"), 13.0, 600),
            icon: f(w!("Segoe MDL2 Assets"), 15.0, 400),
            title: f(w!("Segoe UI"), 17.0, 600),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [self.text, self.bold, self.icon, self.title] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

pub fn fill(dc: HDC, r: &RECT, rgb: u32) {
    unsafe {
        let b = CreateSolidBrush(colorref(rgb));
        FillRect(dc, r, b);
        let _ = DeleteObject(b.into());
    }
}

/// Filled, antialiased rounded rectangle.
pub fn round(dc: HDC, r: &RECT, radius: i32, rgb: u32) {
    unsafe {
        let (mut g, mut path, mut brush) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        gp::GdipCreateFromHDC(dc, &mut g);
        gp::GdipSetSmoothingMode(g, gp::SmoothingModeAntiAlias);
        gp::GdipCreatePath(gp::FillModeAlternate, &mut path);
        let d = (radius * 2) as f32;
        let (l, t, right, b) = (r.left as f32, r.top as f32, r.right as f32 - 1.0, r.bottom as f32 - 1.0);
        gp::GdipAddPathArc(path, l, t, d, d, 180.0, 90.0);
        gp::GdipAddPathArc(path, right - d, t, d, d, 270.0, 90.0);
        gp::GdipAddPathArc(path, right - d, b - d, d, d, 0.0, 90.0);
        gp::GdipAddPathArc(path, l, b - d, d, d, 90.0, 90.0);
        gp::GdipClosePathFigure(path);
        gp::GdipCreateSolidFill(0xFF00_0000 | rgb, &mut brush);
        gp::GdipFillPath(g, brush as _, path);
        gp::GdipDeleteBrush(brush as _);
        gp::GdipDeletePath(path);
        gp::GdipDeleteGraphics(g);
    }
}

pub fn text(dc: HDC, font: HFONT, s: &str, r: &RECT, rgb: u32, flags: DRAW_TEXT_FORMAT) {
    unsafe {
        let old = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, colorref(rgb));
        let mut t: Vec<u16> = s.encode_utf16().collect();
        let mut r = *r;
        DrawTextW(dc, &mut t, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

pub fn text_width(font: HFONT, s: &str) -> i32 {
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        let t: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &t, &mut sz);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        sz.cx
    }
}

/// Icon + label button, centred in `r`.
pub fn button(dc: HDC, f: &Fonts, scale: f32, r: &RECT, icon: &str, label: &str, bg: Option<u32>, fg: u32) {
    if let Some(bg) = bg {
        round(dc, r, (6.0 * scale) as i32, bg);
    }
    if label.is_empty() {
        return text(dc, f.icon, icon, r, fg, DT_CENTER);
    }
    let (iw, gap) = ((15.0 * scale) as i32, (8.0 * scale) as i32);
    let x = r.left + (width(r) - iw - gap - text_width(f.text, label)) / 2;
    text(dc, f.icon, icon, &RECT { left: x, ..*r }, fg, DT_LEFT);
    text(dc, f.text, label, &RECT { left: x + iw + gap, ..*r }, fg, DT_LEFT);
}

pub fn button_width(f: &Fonts, scale: f32, label: &str) -> i32 {
    if label.is_empty() {
        (36.0 * scale) as i32
    } else {
        (47.0 * scale) as i32 + text_width(f.text, label)
    }
}

/// Snipper's own setting, independent of the Windows one.
pub static ANIMATIONS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
pub fn animations() -> bool {
    ANIMATIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Shows windows with a short fade, rising `slide` pixels into place. They need WS_EX_LAYERED.
pub unsafe fn fade_in(windows: &[HWND], ms: f32, slide: i32) {
    animate(windows, ms, slide, |t| t);
}
/// The reverse; the windows stay invisible afterwards.
pub unsafe fn fade_out(windows: &[HWND], ms: f32, slide: i32) {
    animate(windows, ms, slide, |t| 1.0 - t);
}
pub unsafe fn set_opacity(h: HWND, v: f32) {
    let _ = SetLayeredWindowAttributes(h, COLORREF(0), (v * 255.0) as u8, LWA_ALPHA);
}

unsafe fn animate(windows: &[HWND], ms: f32, slide: i32, visible: impl Fn(f32) -> f32) {
    let enabled = animations();
    let tops = windows.iter().map(|&h| {
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        (h, r)
    });
    let tops: Vec<(HWND, RECT)> = tops.collect();
    let start = std::time::Instant::now();
    loop {
        let t = if enabled { (start.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0) } else { 1.0 };
        let v = visible(1.0 - (1.0 - t).powi(3)); // ease out
        for (h, r) in &tops {
            if slide != 0 {
                let y = r.top + (slide as f32 * (1.0 - v)).round() as i32;
                let _ = SetWindowPos(*h, None, r.left, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            set_opacity(*h, v);
        }
        if t >= 1.0 || windows::Win32::Graphics::Dwm::DwmFlush().is_err() {
            break;
        }
    }
    // Also right when DwmFlush failed and ended the loop early.
    tops.iter().for_each(|(h, _)| set_opacity(*h, visible(1.0)));
}

pub fn register_class(name: PCWSTR, proc: WNDPROC, cursor: PCWSTR) {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            hInstance: instance(),
            hCursor: LoadCursorW(None, cursor).unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

pub fn instance() -> HINSTANCE {
    unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default().into() }
}

pub fn mouse(l: LPARAM) -> POINT {
    POINT { x: l.0 as i16 as i32, y: (l.0 >> 16) as i16 as i32 }
}

/// Monitor bounds, work area and DPI scale.
pub fn monitor_info(m: HMONITOR) -> (RECT, RECT, f32) {
    use windows::Win32::UI::HiDpi::*;
    unsafe {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut mi);
        let (mut x, mut y) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        (mi.rcMonitor, mi.rcWork, x as f32 / 96.0)
    }
}
