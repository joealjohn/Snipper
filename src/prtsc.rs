//! Windows 11 can reserve plain Print Screen for its own Snipping Tool. RegisterHotKey then succeeds but never
//! fires, so this catches the key one step earlier. Every other key is passed on without being looked at further.
//! The hook has its own thread: were it on the UI thread, typing would lag whenever Snipper is busy.
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed};
use std::sync::Once;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static TARGET: AtomicIsize = AtomicIsize::new(0);
/// Hotkey id to send; 0 leaves the key to Windows.
static ID: AtomicUsize = AtomicUsize::new(0);
static HELD: AtomicBool = AtomicBool::new(false);

/// Sends WM_HOTKEY with `id` to `hwnd` on Print Screen, or stops doing so for `None`.
pub fn capture(hwnd: HWND, id: Option<usize>) {
    static START: Once = Once::new();
    TARGET.store(hwnd.0 as isize, Relaxed);
    ID.store(id.unwrap_or(0), Relaxed);
    if id.is_some() {
        START.call_once(|| {
            std::thread::spawn(|| unsafe {
                let Ok(_hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(crate::gfx::instance()), 0) else { return };
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
            });
        });
    }
}

unsafe extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && (*(l.0 as *const KBDLLHOOKSTRUCT)).vkCode == VK_SNAPSHOT.0 as u32 {
        let id = ID.load(Relaxed);
        if matches!(w.0 as u32, WM_KEYUP | WM_SYSKEYUP) {
            if HELD.swap(false, Relaxed) {
                return LRESULT(1);
            }
        } else if HELD.load(Relaxed) {
            return LRESULT(1); // auto-repeat
        } else if id != 0 && ![VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].iter().any(|k| GetAsyncKeyState(k.0 as i32) < 0) {
            HELD.store(true, Relaxed);
            let _ = PostMessageW(Some(HWND(TARGET.load(Relaxed) as _)), WM_HOTKEY, WPARAM(id), LPARAM(0));
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, w, l)
}
