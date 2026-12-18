//! `snipper.exe --uninstall`, started from Windows Settings > Installed apps. Screenshots and recordings stay.
use std::os::windows::process::CommandExt;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn run(silent: bool) -> i32 {
    unsafe {
        // Only an installed copy may remove itself; never a build folder or a portable copy.
        let Ok(exe) = std::env::current_exe() else { return 1 };
        let Some(dir) = exe.parent().filter(|d| d.join("installed.txt").exists()) else {
            if !silent {
                MessageBoxW(None, w!("This copy of Snipper was not installed by its setup program."), w!("Snipper"), MB_ICONINFORMATION);
            }
            return 1;
        };
        if !silent {
            let q = w!("Remove Snipper from this computer?\n\nYour screenshots and recordings are kept.");
            if MessageBoxW(None, q, w!("Uninstall Snipper"), MB_YESNO | MB_ICONQUESTION) != IDYES {
                return 0;
            }
        }
        // Ask a running copy to quit, so it can finish a recording first.
        if let Ok(h) = FindWindowW(w!("SnipperMain"), None) {
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let process = OpenProcess(PROCESS_SYNCHRONIZE, false, pid);
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            if let Ok(p) = process {
                WaitForSingleObject(p, 15_000);
                let _ = CloseHandle(p);
            }
        }
        crate::config::set_autostart(false);
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Snipper"));
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let _ = std::fs::remove_file(std::path::Path::new(&appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Snipper.lnk"));
        }
        let ini = crate::config::path();
        let _ = std::fs::remove_file(&ini);
        if let Some(d) = ini.parent() {
            let _ = std::fs::remove_dir(d);
        }
        let _ = std::fs::remove_file(dir.join("installed.txt"));
        // A running exe cannot delete itself, so cmd does it a moment later. `rd` without /s only removes an empty folder.
        let script = format!("/d /c \"ping -n 3 127.0.0.1 >nul & del /q \"{}\" & rd \"{}\"\"", exe.display(), dir.display());
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd.exe").raw_arg(script).current_dir(std::env::temp_dir()).creation_flags(CREATE_NO_WINDOW).spawn();
        if !silent {
            MessageBoxW(None, w!("Snipper was removed."), w!("Uninstall Snipper"), MB_ICONINFORMATION);
        }
        0
    }
}
