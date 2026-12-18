//! Single-file installer. Installs for the current user only, so it needs no administrator rights.
//!   SnipperSetup.exe [/S] [/D=folder]    /S = silent, /D = install folder
#![windows_subsystem = "windows"]

use std::path::{Path, PathBuf};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static APP: &[u8] = include_bytes!(env!("SNIPPER_EXE"));
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let silent = args.iter().any(|a| a == "/S");
    let custom = args.iter().find_map(|a| a.strip_prefix("/D=")).map(PathBuf::from);
    let dir = custom.unwrap_or_else(|| PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Programs\\Snipper"));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if silent {
        std::process::exit(match install(&dir, true) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        });
    }
    let intro = format!("Screenshots and screen recording from your keyboard.\n\nInstalls to {}\nNo administrator rights needed.", dir.display());
    let Some(autostart) = ask("Install Snipper", &intro, "Install", Some("Start Snipper when I sign in to Windows")) else { return };
    match install(&dir, autostart) {
        Ok(()) => {
            let done = "Press Print Screen to take a screenshot, or Ctrl+Alt+R to record.\n\nSnipper sits in the tray next to the clock. Right-click its icon for more.";
            if ask("Snipper is installed", done, "Start Snipper", None).is_some() {
                let _ = std::process::Command::new(dir.join("snipper.exe")).spawn();
            }
        }
        Err(e) => unsafe {
            MessageBoxW(None, &HSTRING::from(format!("Snipper could not be installed.\n\n{e}")), w!("Snipper Setup"), MB_ICONERROR);
        },
    }
}

/// Shows a dialog with one action button. Returns the checkbox state, or None when cancelled.
fn ask(title: &str, body: &str, action: &str, checkbox: Option<&str>) -> Option<bool> {
    unsafe {
        let (title, body, action) = (HSTRING::from(title), HSTRING::from(body), HSTRING::from(action));
        let check = checkbox.map(HSTRING::from);
        let buttons = [TASKDIALOG_BUTTON { nButtonID: 100, pszButtonText: PCWSTR(action.as_ptr()) }];
        let mut flags = TDF_ALLOW_DIALOG_CANCELLATION;
        if check.is_some() {
            flags |= TDF_VERIFICATION_FLAG_CHECKED;
        }
        let cfg = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            dwFlags: flags,
            dwCommonButtons: if check.is_some() { TDCBF_CANCEL_BUTTON } else { TDCBF_CLOSE_BUTTON },
            pszWindowTitle: w!("Snipper Setup"),
            Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: PCWSTR(1 as *const u16) },
            pszMainInstruction: PCWSTR(title.as_ptr()),
            pszContent: PCWSTR(body.as_ptr()),
            cButtons: 1,
            pButtons: buttons.as_ptr(),
            nDefaultButton: 100,
            pszVerificationText: check.as_ref().map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
            ..Default::default()
        };
        let (mut pressed, mut checked) = (0, BOOL(0));
        TaskDialogIndirect(&cfg, Some(&mut pressed), None, Some(&mut checked)).ok()?;
        (pressed == 100).then_some(checked.as_bool())
    }
}

fn fail(what: &str, e: impl std::fmt::Display) -> Error {
    Error::new(E_FAIL, format!("{what}: {e}"))
}

fn install(dir: &Path, autostart: bool) -> Result<()> {
    close_running();
    std::fs::create_dir_all(dir).map_err(|e| fail("could not create the folder", e))?;
    let exe = dir.join("snipper.exe");
    std::fs::write(&exe, APP).map_err(|e| fail("could not write snipper.exe", e))?;
    // Marks the folder as ours, so the uninstaller knows it may remove it.
    std::fs::write(dir.join("installed.txt"), format!("Snipper {VERSION}\r\n")).map_err(|e| fail("could not write installed.txt", e))?;
    shortcut(&exe).map_err(|e| fail("could not create the Start menu shortcut", e.message()))?;

    let quoted = format!("\"{}\"", exe.display());
    let key = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Snipper";
    set(key, "DisplayName", "Snipper")?;
    set(key, "DisplayVersion", VERSION)?;
    set(key, "Publisher", "Snipper")?;
    set(key, "DisplayIcon", &exe.display().to_string())?;
    set(key, "InstallLocation", &dir.display().to_string())?;
    set(key, "UninstallString", &format!("{quoted} --uninstall"))?;
    set(key, "QuietUninstallString", &format!("{quoted} --uninstall /S"))?;
    set_u32(key, "EstimatedSize", APP.len() as u32 / 1024)?;
    set_u32(key, "NoModify", 1)?;
    set_u32(key, "NoRepair", 1)?;

    let run = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    if autostart {
        set(run, "Snipper", &quoted)?;
    } else {
        unsafe {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(run), w!("Snipper"));
        }
    }
    Ok(())
}

/// Asks a running Snipper to quit and waits, so that its exe can be replaced.
fn close_running() {
    unsafe {
        let Ok(h) = FindWindowW(w!("SnipperMain"), None) else { return };
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let process = OpenProcess(PROCESS_SYNCHRONIZE, false, pid);
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        if let Ok(p) = process {
            WaitForSingleObject(p, 15_000);
            let _ = CloseHandle(p);
        }
    }
}

fn shortcut(exe: &Path) -> Result<()> {
    unsafe {
        let programs = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Microsoft\\Windows\\Start Menu\\Programs");
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetDescription(w!("Screenshots and screen recording"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(programs.join("Snipper.lnk").as_path()), true)
    }
}

fn set(key: &str, name: &str, value: &str) -> Result<()> {
    let v = HSTRING::from(value);
    let bytes = (v.len() + 1) * 2;
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_SZ.0, Some(v.as_ptr() as _), bytes as u32).ok() }
}

fn set_u32(key: &str, name: &str, value: u32) -> Result<()> {
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), REG_DWORD.0, Some(&value as *const u32 as _), 4).ok() }
}
