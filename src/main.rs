//! Snipper: a tray-resident screenshot and screen recording tool.
#![windows_subsystem = "windows"]

mod config;
mod gfx;
mod overlay;
mod panels;
mod prtsc;
mod recorder;
mod settings;
mod uninstall;

use config::{parse_hotkey, Config};
use gfx::*;
use overlay::{Mode, Options, Pick};
use panels::{RecordingUi, WM_STOP_CLICKED};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{CreateMutexW, SetProcessShutdownParameters};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_REC_STARTED: u32 = WM_APP + 2;
const WM_REC_DONE: u32 = WM_APP + 3;
/// Posted by a second instance: open the snip overlay.
const WM_SNIP: u32 = WM_APP + 4;
const WM_SETTINGS_CLOSED: u32 = WM_APP + 5;

#[derive(Clone, Copy, PartialEq)]
#[repr(u16)]
enum Cmd {
    Snip = 1,
    SnipAlt,
    Full,
    Record,
    RecordAudio,
    RecordMute,
    Shots,
    Videos,
    Settings,
    Exit,
}
const CMDS: [Cmd; 10] = [
    Cmd::Snip, Cmd::SnipAlt, Cmd::Full, Cmd::Record, Cmd::RecordAudio, Cmd::RecordMute,
    Cmd::Shots, Cmd::Videos, Cmd::Settings, Cmd::Exit,
];

/// Recording runs in a helper process (`--worker`), so the encoder's memory is gone once it ends.
/// The helper stops when its stdin closes. That also happens if this process dies, so the video is still finished.
struct Recording {
    stop: Option<ChildStdin>,
    thread: JoinHandle<()>,
    ui: RecordingUi,
}

const HOTKEYS: [Cmd; 4] = [Cmd::Snip, Cmd::SnipAlt, Cmd::Full, Cmd::Record]; // same order as config::KEYS

struct App {
    hwnd: HWND,
    cfg: Config,
    recording: Option<Recording>,
    selecting: bool,
    /// Waits for the Settings window, which runs as its own process.
    settings: Option<JoinHandle<()>>,
    taskbar_created: u32,
}

type Done = (PathBuf, std::result::Result<Vec<String>, String>); // Ok = warnings

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    gfx::init();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let code = match args.first().map(String::as_str) {
        Some("--uninstall") => uninstall::run(args.iter().any(|a| a == "/S")),
        Some("--worker") => worker(),
        Some("--settings") => settings::run().is_err() as i32,
        Some("--shot" | "--record") => match cli(&args) {
            Ok(s) => {
                println!("{s}");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        _ => match run() {
            Ok(()) => 0,
            Err(e) => {
                unsafe {
                    MessageBoxW(None, &HSTRING::from(format!("Snipper could not start.\n\n{e}")), w!("Snipper"), MB_ICONERROR);
                }
                1
            }
        },
    };
    std::process::exit(code);
}

fn parse_rect(s: &str) -> Option<RECT> {
    let v: Vec<i32> = s.split(',').map(|n| n.trim().parse().ok()).collect::<Option<_>>()?;
    match v[..] {
        [x, y, w, h] if w > 0 && h > 0 => Some(rect(x, y, w, h)),
        _ => None,
    }
}

const AUDIO: [(&str, (bool, bool)); 4] = [("none", (false, false)), ("system", (true, false)), ("mic", (false, true)), ("both", (true, true))];

fn parse_audio(s: &str) -> Option<(bool, bool)> {
    AUDIO.iter().find(|a| a.0 == s).map(|a| a.1)
}

/// Starts the recording helper. It gets ready and then waits for its job.
fn spawn_recorder() -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?).arg("--worker").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
}

/// Reads its job, "out.mp4|x,y,w,h|audio|fps", as the first line of stdin and records until stdin closes.
/// Prints "ready", "started", then "done|warning|..." or "error|message".
fn worker() -> i32 {
    unsafe {
        // At sign-out Windows closes the tray app first and gives this process time to finish the file.
        let _ = SetProcessShutdownParameters(0x100, 0);
    }
    // Not println!: it panics when the tray app is gone, which would lose the video.
    let say = |s: String| {
        let _ = writeln!(std::io::stdout(), "{s}");
    };
    let ready = recorder::prepare();
    say("ready".into());
    let mut job = String::new();
    let _ = std::io::stdin().read_line(&mut job);
    let job: Vec<&str> = job.trim_end().split('|').collect();
    let [path, area, audio, fps] = job[..] else { return 0 }; // cancelled
    let (Some(region), Some((system_audio, mic)), Ok(fps)) = (parse_rect(area), parse_audio(audio), fps.parse()) else { return 2 };
    let params = recorder::Params { region, system_audio, mic, path: path.into(), fps };
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_to_end(&mut vec![]);
        flag.store(true, Ordering::Relaxed);
    });
    match ready.and_then(|r| recorder::record(r, &params, &stop, || say("started".into()))) {
        Ok(s) => {
            say(std::iter::once("done".to_string()).chain(s.warnings).collect::<Vec<_>>().join("|"));
            0
        }
        Err(e) => {
            say(format!("error|{}", e.message().replace(['\r', '\n'], " ")));
            1
        }
    }
}

/// Scriptable captures without any UI:
///   snipper --shot out.png [x,y,w,h]
///   snipper --record out.mp4 x,y,w,h|full seconds none|system|mic|both [30|60]
fn cli(args: &[String]) -> std::result::Result<String, String> {
    const USAGE: &str = "usage: --shot out.png [x,y,w,h]  |  --record out.mp4 x,y,w,h|full seconds none|system|mic|both [30|60]";
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or(USAGE.to_string());
    let primary = monitor_info(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }).0;
    let area = |s: &str| -> std::result::Result<RECT, String> {
        if s == "full" {
            return Ok(primary);
        }
        parse_rect(s).ok_or(USAGE.into())
    };
    let path = PathBuf::from(arg(1)?);
    if args[0] == "--shot" {
        let r = area(arg(2).unwrap_or("full"))?;
        Bmp::screen(&r).and_then(|mut b| b.save_png(&path)).map_err(|e| e.message())?;
        return Ok(format!("saved {}x{}", width(&r), height(&r)));
    }
    let region = recorder::fit_region(&area(arg(2)?)?);
    let secs: f64 = arg(3)?.parse().map_err(|_| USAGE)?;
    let (system_audio, mic) = parse_audio(arg(4)?).ok_or(USAGE)?;
    let stop = Arc::new(AtomicBool::new(false));
    let timer = stop.clone();
    let fps = if args.get(5).is_some_and(|f| f == "60") { 60 } else { 30 };
    let params = recorder::Params { region, system_audio, mic, path, fps };
    let stats = recorder::prepare().and_then(|r| recorder::record(r, &params, &stop, move || {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
            timer.store(true, Ordering::Relaxed);
        });
    }))
    .map_err(|e| format!("{} ({:#x})", e.message(), e.code().0))?;
    Ok(format!("{stats:?}"))
}

fn run() -> Result<()> {
    unsafe {
        let _mutex = CreateMutexW(None, false, w!("Local\\SnipperSingleInstance"))?;
        // The test variable (see panels.rs) also allows a second copy next to the installed one.
        if GetLastError() == ERROR_ALREADY_EXISTS && std::env::var_os("SNIPPER_CAPTURABLE_UI").is_none() {
            // Starting Snipper again acts like pressing the snip hotkey.
            if let Ok(h) = FindWindowW(w!("SnipperMain"), None) {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                let _ = PostMessageW(Some(h), WM_SNIP, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        }
        register_class(w!("SnipperMain"), Some(wndproc), IDC_ARROW);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW, w!("SnipperMain"), w!("Snipper"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance()), None,
        )?;
        let app = Box::into_raw(Box::new(App {
            hwnd,
            cfg: Config::load(),
            recording: None,
            selecting: false,
            settings: None,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize);
        (*app).tray(NIM_ADD);
        (*app).apply_settings();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

fn copy_wide(dst: &mut [u16], s: &str) {
    let room = dst.len() - 1;
    for (d, c) in dst.iter_mut().take(room).zip(s.encode_utf16().chain(std::iter::repeat(0))) {
        *d = c;
    }
}

/// Pictures\Snipper or Videos\Snipper, wherever the user keeps those folders.
fn folder(video: bool) -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(if video { &FOLDERID_Videos } else { &FOLDERID_Pictures }, KF_FLAG_DEFAULT, None)?;
        let dir = PathBuf::from(p.to_string().unwrap_or_default()).join("Snipper");
        CoTaskMemFree(Some(p.0 as _));
        std::fs::create_dir_all(&dir).map_err(|e| Error::new(E_FAIL, format!("could not create {}: {e}", dir.display())))?;
        Ok(dir)
    }
}

fn new_file(video: bool) -> Result<PathBuf> {
    let t = unsafe { GetLocalTime() };
    let (kind, ext) = if video { ("Recording", "mp4") } else { ("Screenshot", "png") };
    let stem = format!("{kind} {:04}-{:02}-{:02} {:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let dir = folder(video)?;
    let mut p = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    Ok(p)
}

impl App {
    unsafe fn tray_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: 1, ..Default::default() }
    }

    unsafe fn tray(&self, action: NOTIFY_ICON_MESSAGE) {
        let mut d = self.tray_data();
        d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        let id = if self.recording.is_some() { 2 } else { 1 };
        let icon = LoadImageW(Some(instance()), PCWSTR(id as *const u16), IMAGE_ICON, w, h, LR_DEFAULTCOLOR).unwrap_or_default();
        d.hIcon = HICON(icon.0);
        let tip = if self.recording.is_some() { "Snipper: recording, click to stop".into() } else { format!("Snipper ({})", self.cfg.keys[0]) };
        copy_wide(&mut d.szTip, &tip);
        let _ = Shell_NotifyIconW(action, &d);
        let _ = DestroyIcon(d.hIcon);
    }

    fn notify(&self, title: &str, body: &str) {
        unsafe {
            let mut d = self.tray_data();
            d.uFlags = NIF_INFO;
            d.dwInfoFlags = NIIF_WARNING;
            copy_wide(&mut d.szInfoTitle, title);
            copy_wide(&mut d.szInfo, body);
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }

    /// Frees the shortcuts, so that the Settings window can receive those keys.
    unsafe fn release_hotkeys(&self) {
        prtsc::capture(self.hwnd, None);
        for cmd in HOTKEYS {
            let _ = UnregisterHotKey(Some(self.hwnd), cmd as i32);
        }
    }

    /// Puts the loaded settings into effect.
    unsafe fn apply_settings(&self) {
        ANIMATIONS.store(self.cfg.animations, Ordering::Relaxed);
        self.release_hotkeys();
        let mut failed = vec![];
        let mut print_screen = None;
        for (cmd, key) in HOTKEYS.into_iter().zip(&self.cfg.keys) {
            if key.is_empty() {
                continue;
            }
            if parse_hotkey(key) == Some((HOT_KEY_MODIFIERS(0), VK_SNAPSHOT.0 as u32)) {
                print_screen = Some(cmd as usize);
            }
            let ok = parse_hotkey(key).is_some_and(|(m, k)| RegisterHotKey(Some(self.hwnd), cmd as i32, m | MOD_NOREPEAT, k).is_ok());
            if !ok {
                failed.push(key.as_str());
            }
        }
        prtsc::capture(self.hwnd, print_screen);
        if !failed.is_empty() {
            self.notify("Some shortcuts are taken", &format!("{} could not be used. Change it under Settings in the tray menu.", failed.join(", ")));
        }
    }

    unsafe fn menu(&self) -> Option<Cmd> {
        let m = CreatePopupMenu().ok()?;
        let add = |c: Cmd, label: &str, key: &str, flags: MENU_ITEM_FLAGS| {
            let t = if key.is_empty() { label.to_string() } else { format!("{label}\t{key}") };
            let _ = AppendMenuW(m, MF_STRING | flags, c as usize, &HSTRING::from(t));
        };
        let sep = || {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        };
        let none = MENU_ITEM_FLAGS(0);
        add(Cmd::Snip, "Take a screenshot", &self.cfg.keys[0], none);
        add(Cmd::Full, "Screenshot full screen", &self.cfg.keys[2], none);
        sep();
        if self.recording.is_some() {
            add(Cmd::Record, "Stop recording", &self.cfg.keys[3], none);
        } else {
            add(Cmd::RecordAudio, "Record with audio", "", none);
            add(Cmd::RecordMute, "Record without audio", "", none);
        }
        sep();
        add(Cmd::Shots, "Open screenshots", "", none);
        add(Cmd::Videos, "Open recordings", "", none);
        sep();
        add(Cmd::Settings, "Settings", "", none);
        add(Cmd::Exit, "Exit", "", none);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(self.hwnd); // so the menu closes when clicking elsewhere
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, pt.x, pt.y, None, self.hwnd, None).0;
        let _ = DestroyMenu(m);
        CMDS.into_iter().find(|c| *c as i32 == id)
    }

    fn save_shot(&self, mut img: Bmp) {
        let saved = new_file(false).and_then(|p| img.save_png(&p).map(|_| p));
        let png = saved.as_ref().ok().and_then(|p| std::fs::read(p).ok());
        let copied = img.copy(self.hwnd, png.as_deref());
        match saved {
            Ok(p) => {
                let title = if copied.is_ok() { "Copied and saved to Pictures" } else { "Saved to Pictures (clipboard was busy)" };
                let _ = panels::show_card(p, title.into(), Some(&img));
            }
            Err(e) if copied.is_ok() => self.notify("Copied, but not saved", &e.message()),
            Err(e) => self.notify("Screenshot failed", &e.message()),
        }
    }

    fn stop_recording(&mut self) {
        if let Some(r) = &mut self.recording {
            r.stop = None; // closes the pipe
            r.ui.saving();
        }
    }

    fn start_recording(&mut self, area: RECT, warm: Option<Child>) -> Result<()> {
        let region = recorder::fit_region(&area);
        let (system_audio, mic) = (self.cfg.system_audio, self.cfg.mic);
        let path = new_file(true)?;
        let label = match (system_audio, mic) {
            (true, true) => "System audio + mic",
            (true, false) => "System audio",
            (false, true) => "Microphone",
            _ => "No audio",
        };
        panels::close_card();
        let ui = RecordingUi::show(self.hwnd, &region, label)?;
        let audio = AUDIO.iter().find(|a| a.1 == (system_audio, mic)).map_or("none", |a| a.0);
        let fail = |e: std::io::Error| Error::new(E_FAIL, format!("could not start the recorder: {e}"));
        let mut child = warm.map_or_else(spawn_recorder, Ok).map_err(fail)?;
        let (mut stop, output) = (child.stdin.take(), child.stdout.take());
        let area = format!("{},{},{},{}", region.left, region.top, width(&region), height(&region));
        if let Some(pipe) = &mut stop {
            writeln!(pipe, "{}|{area}|{audio}|{}", path.display(), self.cfg.fps).map_err(fail)?;
        }
        let target = self.hwnd.0 as isize;
        let thread = std::thread::spawn(move || {
            let post = |m: u32, l: isize| unsafe {
                let _ = PostMessageW(Some(HWND(target as _)), m, WPARAM(0), LPARAM(l));
            };
            let mut result = Err("the recorder stopped unexpectedly".to_string());
            for line in output.into_iter().flat_map(|o| BufReader::new(o).lines()).map_while(|l| l.ok()) {
                let mut parts = line.split('|').map(str::to_string);
                match parts.next().as_deref() {
                    Some("started") => post(WM_REC_STARTED, 0),
                    Some("done") => result = Ok(parts.collect()),
                    Some("error") => result = Err(parts.collect::<Vec<_>>().join("|")),
                    _ => {}
                }
            }
            let _ = child.wait();
            let done: Done = (path, result);
            post(WM_REC_DONE, Box::into_raw(Box::new(done)) as isize);
        });
        ui.fade_in();
        self.recording = Some(Recording { stop, thread, ui });
        unsafe { self.tray(NIM_MODIFY) };
        Ok(())
    }

    fn recording_done(&mut self, (path, result): Done) {
        if let Some(r) = self.recording.take() {
            let _ = r.thread.join();
        }
        unsafe { self.tray(NIM_MODIFY) };
        match result {
            Ok(warnings) => {
                let title = if warnings.is_empty() { "Recording saved to Videos".into() } else { format!("Saved, but {}", warnings.join(" and ")) };
                let _ = panels::show_card(path, title, None);
            }
            Err(e) => self.notify("Recording failed", &e),
        }
    }
}

/// Runs the overlay. Takes a raw pointer because the overlay pumps messages that reach `wndproc` again.
unsafe fn select(app: *mut App, mode: Mode) {
    if (*app).selecting || (mode == Mode::Record && (*app).recording.is_some()) {
        return;
    }
    (*app).selecting = true;
    let mut opt = Options { mode, system_audio: (*app).cfg.system_audio, mic: (*app).cfg.mic, recorder: None, open_settings: false };
    let pick = overlay::select(&mut opt);
    (*app).selecting = false;
    if opt.open_settings {
        drop(opt.recorder.take()); // closes its pipe, which ends it
        command(app, Cmd::Settings);
    }
    let app = &mut *app;
    if (opt.system_audio, opt.mic) != (app.cfg.system_audio, app.cfg.mic) {
        app.cfg = Config::update(|c| (c.system_audio, c.mic) = (opt.system_audio, opt.mic));
    }
    let result = match pick {
        Ok(None) => Ok(()),
        Ok(Some(Pick::Shot(img))) => {
            app.save_shot(img);
            Ok(())
        }
        Ok(Some(Pick::Record(_))) if app.recording.is_some() => Ok(()),
        Ok(Some(Pick::Record(r))) => app.start_recording(r, opt.recorder.take()),
        Err(e) => Err(e),
    };
    if let Err(e) = result {
        app.notify("Capture failed", &e.message());
    }
}

unsafe fn command(app: *mut App, c: Cmd) {
    let a = &mut *app;
    match c {
        Cmd::Snip | Cmd::SnipAlt => select(app, Mode::Shot),
        Cmd::Full => {
            if a.selecting {
                return;
            }
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            match Bmp::screen(&monitor_info(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)).0) {
                Ok(img) => a.save_shot(img),
                Err(e) => a.notify("Screenshot failed", &e.message()),
            }
        }
        Cmd::Record if a.recording.is_some() => a.stop_recording(),
        Cmd::Record => select(app, Mode::Record),
        Cmd::RecordAudio | Cmd::RecordMute => {
            if c == Cmd::RecordMute {
                a.cfg = Config::update(|f| (f.system_audio, f.mic) = (false, false));
            } else if !a.cfg.mic {
                a.cfg = Config::update(|f| f.system_audio = true);
            }
            select(app, Mode::Record);
        }
        Cmd::Shots | Cmd::Videos => {
            if let Ok(d) = folder(c == Cmd::Videos) {
                panels::open(&d);
            }
        }
        Cmd::Settings => {
            if a.settings.is_some() {
                if let Ok(h) = FindWindowW(settings::CLASS, None) {
                    let _ = SetForegroundWindow(h);
                }
                return;
            }
            let child = std::env::current_exe().and_then(|exe| Command::new(exe).arg("--settings").spawn());
            match child {
                Ok(mut child) => {
                    a.release_hotkeys();
                    let _ = AllowSetForegroundWindow(child.id());
                    let target = a.hwnd.0 as isize;
                    a.settings = Some(std::thread::spawn(move || {
                        let _ = child.wait();
                        let _ = PostMessageW(Some(HWND(target as _)), WM_SETTINGS_CLOSED, WPARAM(0), LPARAM(0));
                    }));
                }
                Err(e) => a.notify("Settings could not open", &e.to_string()),
            }
        }
        Cmd::Exit => {
            let _ = DestroyWindow(a.hwnd);
        }
    }
}

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let app = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut App;
        if app.is_null() {
            return DefWindowProcW(h, m, w, l);
        }
        match m {
            WM_HOTKEY | WM_COMMAND => {
                if let Some(c) = CMDS.into_iter().find(|c| *c as usize == w.0) {
                    command(app, c);
                }
            }
            WM_SNIP => command(app, Cmd::Snip),
            WM_STOP_CLICKED => (*app).stop_recording(),
            WM_TRAY => match l.0 as u32 {
                WM_LBUTTONUP if (*app).recording.is_some() => (*app).stop_recording(),
                WM_LBUTTONUP => command(app, Cmd::Snip),
                WM_RBUTTONUP if !(*app).selecting => {
                    if let Some(c) = (*app).menu() {
                        command(app, c);
                    }
                }
                _ => {}
            },
            WM_REC_STARTED => {
                if let Some(r) = &(*app).recording {
                    r.ui.started();
                }
            }
            WM_REC_DONE => (*app).recording_done(*Box::from_raw(l.0 as *mut Done)),
            WM_SETTINGS_CLOSED => {
                let a = &mut *app;
                a.settings = None;
                a.cfg = Config::load();
                a.apply_settings();
                a.tray(NIM_MODIFY);
            }
            WM_QUERYENDSESSION => return LRESULT(1),
            // Finish the MP4 before quitting; an unfinished one cannot be played.
            WM_ENDSESSION | WM_DESTROY if m == WM_DESTROY || w.0 != 0 => {
                if let Some(r) = (*app).recording.take() {
                    drop(r.stop);
                    let _ = r.thread.join();
                }
                // The exe cannot be updated or removed while the Settings window still runs from it.
                if let Some(t) = (*app).settings.take() {
                    if let Ok(h) = FindWindowW(settings::CLASS, None) {
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    let _ = t.join();
                }
                let _ = Shell_NotifyIconW(NIM_DELETE, &(*app).tray_data());
                PostQuitMessage(0);
            }
            _ if m == (*app).taskbar_created => (*app).tray(NIM_ADD),
            _ => return DefWindowProcW(h, m, w, l),
        }
        LRESULT(0)
    }
}
