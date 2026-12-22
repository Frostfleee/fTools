// Helpers for sending and watching input: key names and combos, the app in
// front, moving the cursor, and picking a point on the screen.
//
// While a point is being picked, a low-level keyboard hook (Esc cancels) and
// mouse hook run on their own thread with a message loop. Every thread here
// works in physical pixels, the ones the mouse hook reports, whatever the
// display scaling.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GetAncestor, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindow, GetWindowLongPtrW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PeekMessageW,
    PostThreadMessageW, SetCursorPos, SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT, GWL_EXSTYLE,
    GW_OWNER, HC_ACTION, HHOOK, HOOKPROC, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOWNORMAL,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOWS_HOOK_ID, WM_APP, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WS_EX_TOOLWINDOW,
};

const WM_REFRESH_HOOKS: u32 = WM_APP + 1;

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_ESCAPE: u16 = 0x1B;
const VK_LWIN: u16 = 0x5B;

pub(crate) const MOD_CTRL: u8 = 1;
pub(crate) const MOD_SHIFT: u8 = 2;
pub(crate) const MOD_ALT: u8 = 4;
pub(crate) const MOD_WIN: u8 = 8;

/// In which apps something runs.
#[derive(Deserialize, Clone, Copy, PartialEq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AppMode {
    #[default]
    All,
    Only,
    Except,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Hotkey {
    pub(crate) mods: u8,
    pub(crate) vk: u16,
}

static APP: OnceLock<AppHandle> = OnceLock::new();
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static PICKING: AtomicBool = AtomicBool::new(false);
/// The button-up message to swallow after a point pick (0: none), so the
/// click that picked the point never reaches the app under it.
static SWALLOW_UP: AtomicU32 = AtomicU32::new(0);
/// Apps already warned about blocking input, by exe name.
static WARNED_BLOCKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn emit<S: Serialize + Clone>(event: &str, payload: S) {
    if let Some(app) = APP.get() {
        let _ = app.emit(event, payload);
    }
}

pub fn init(app: AppHandle) {
    let _ = APP.set(app);
    std::thread::spawn(hook_thread);
}

// ——— Key names ———

fn modifier_bit(name: &str) -> Option<u8> {
    match name {
        "Ctrl" => Some(MOD_CTRL),
        "Shift" => Some(MOD_SHIFT),
        "Alt" => Some(MOD_ALT),
        "Win" => Some(MOD_WIN),
        _ => None,
    }
}

pub(crate) fn modifier_vk(bit: u8) -> u16 {
    match bit {
        MOD_CTRL => VK_CONTROL,
        MOD_SHIFT => VK_SHIFT,
        MOD_ALT => VK_MENU,
        _ => VK_LWIN,
    }
}

fn vk_for_name(name: &str) -> Option<u16> {
    if let Some(bit) = modifier_bit(name) {
        return Some(modifier_vk(bit));
    }
    if let Some(vk) = crate::ac_vk_for_key(name) {
        return Some(vk);
    }
    if let Some(n) = name.strip_prefix("Num ").and_then(|d| d.parse::<u16>().ok()).filter(|n| *n <= 9) {
        return Some(0x60 + n);
    }
    match name {
        "Esc" | "Escape" => Some(VK_ESCAPE),
        "PrtSc" => Some(0x2C),
        "Pause" => Some(0x13),
        "Scroll Lock" => Some(0x91),
        "Num Lock" => Some(0x90),
        "Menu" => Some(0x5D),
        "Num *" => Some(0x6A),
        "Num +" => Some(0x6B),
        "Num -" => Some(0x6D),
        "Num ." => Some(0x6E),
        "Num /" => Some(0x6F),
        _ => None,
    }
}

/// "Ctrl + Shift + T" -> modifiers + main key. A combo that is only
/// modifiers ("Ctrl + Shift") uses the last one as the main key.
pub(crate) fn parse_combo(display: &str) -> Option<Hotkey> {
    let parts: Vec<&str> = display.split(" + ").map(str::trim).filter(|p| !p.is_empty()).collect();
    let (main, rest) = parts.split_last()?;
    let mut mods = 0;
    for m in rest {
        mods |= modifier_bit(m)?;
    }
    if let Some(bit) = modifier_bit(main) {
        return Some(Hotkey { mods: mods & !bit, vk: modifier_vk(bit) });
    }
    Some(Hotkey { mods, vk: vk_for_name(main)? })
}

// ——— Apps ———

pub(crate) fn exe_of_pid(pid: u32) -> Option<String> {
    path_of_pid(pid)?.rsplit(['\\', '/']).next().map(str::to_string)
}

/// The full path of a process's program.
pub(crate) fn path_of_pid(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

pub(crate) fn foreground_exe() -> Option<String> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    exe_of_pid(window_pid(hwnd))
}

pub(crate) fn point_is_own(x: i32, y: i32) -> bool {
    let hwnd = unsafe { WindowFromPoint(POINT { x, y }) };
    // The page itself is drawn by WebView2's own process, so check the
    // top-level window it sits in.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    !root.is_invalid() && window_pid(root) == unsafe { GetCurrentProcessId() }
}

/// Screen positions in physical pixels for this thread, whatever the
/// display scaling: the ones the mouse hook reports and SetCursorPos and
/// SendInput need, so a picked point is clicked exactly.
pub(crate) fn use_physical_pixels() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Whether a process runs as administrator. None when its token can't be read.
fn token_elevated(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let read = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut core::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        read.ok().map(|_| elevation.TokenIsElevated != 0)
    }
}

fn self_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false))
}

/// Windows doesn't let a program see the keys pressed in, or send input
/// to, one that runs as administrator unless it runs as administrator too.
/// A process that can't even be looked at (anti-cheat protected) is
/// treated the same way.
fn input_blocked(pid: u32) -> bool {
    if self_elevated() {
        return false;
    }
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true };
        let elevated = token_elevated(process);
        let _ = CloseHandle(process);
        elevated.unwrap_or(true)
    }
}

/// Tells the page, once per app, when the app in front blocks input.
pub(crate) fn warn_if_blocked() {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return;
    }
    let pid = window_pid(hwnd);
    if pid == unsafe { GetCurrentProcessId() } || !input_blocked(pid) {
        return;
    }
    let name = exe_of_pid(pid).unwrap_or_else(|| {
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..len])
    });
    let mut warned = WARNED_BLOCKED.lock().unwrap_or_else(|e| e.into_inner());
    if !warned.contains(&name) {
        warned.push(name.clone());
        emit("input-blocked", name);
    }
}

pub(crate) fn app_allowed(mode: AppMode, apps: &[String], exe: Option<&str>) -> bool {
    let listed = exe.is_some_and(|exe| apps.iter().any(|a| a.trim().eq_ignore_ascii_case(exe)));
    match mode {
        AppMode::All => true,
        AppMode::Only => listed,
        AppMode::Except => !listed,
    }
}

#[derive(Serialize, Clone)]
pub struct RunningApp {
    pub(crate) title: String,
    pub(crate) exe: String,
}

unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let apps = unsafe { &mut *(lparam.0 as *mut Vec<RunningApp>) };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return true.into();
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return true.into();
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len <= 0 {
            return true.into();
        }
        let pid = window_pid(hwnd);
        if pid == GetCurrentProcessId() {
            return true.into();
        }
        if let Some(exe) = exe_of_pid(pid) {
            if !apps.iter().any(|a| a.exe.eq_ignore_ascii_case(&exe)) {
                apps.push(RunningApp { title: String::from_utf16_lossy(&buf[..len as usize]), exe });
            }
        }
    }
    true.into()
}

// ——— Hooks ———

fn refresh_hooks() {
    let thread = HOOK_THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread, WM_REFRESH_HOOKS, WPARAM(0), LPARAM(0));
        }
    }
}

struct Hook {
    id: WINDOWS_HOOK_ID,
    proc: HOOKPROC,
    handle: Option<HHOOK>,
}

impl Hook {
    fn set(&mut self, want: bool, module: Option<HINSTANCE>) {
        unsafe {
            match (want, self.handle) {
                (true, None) => self.handle = SetWindowsHookExW(self.id, self.proc, module, 0).ok(),
                (false, Some(handle)) => {
                    let _ = UnhookWindowsHookEx(handle);
                    self.handle = None;
                }
                _ => {}
            }
        }
    }
}

fn hook_thread() {
    let mut msg = MSG::default();
    // Messages posted to a thread before it has a queue are lost, which
    // would leave the hooks off for the first pick.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    use_physical_pixels();
    HOOK_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    let module: Option<HINSTANCE> = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok().map(Into::into);
    let mut keyboard = Hook { id: WH_KEYBOARD_LL, proc: Some(keyboard_proc), handle: None };
    let mut mouse = Hook { id: WH_MOUSE_LL, proc: Some(mouse_proc), handle: None };
    loop {
        let picking = PICKING.load(Ordering::SeqCst);
        keyboard.set(picking, module);
        mouse.set(picking || SWALLOW_UP.load(Ordering::SeqCst) != 0, module);
        if unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 <= 0 {
            break;
        }
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = info.flags.0 & LLKHF_INJECTED.0 != 0;
        if !injected && on_key(wparam.0 as u32, info.vkCode as u16) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let injected = info.flags & LLMHF_INJECTED != 0;
        if !injected && on_mouse(wparam.0 as u32, info.pt.x, info.pt.y) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Returns true to swallow the key.
fn on_key(msg: u32, vk: u16) -> bool {
    let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    if !down || vk != VK_ESCAPE || !PICKING.swap(false, Ordering::SeqCst) {
        return false;
    }
    emit("point-picked", Option::<(i32, i32)>::None);
    refresh_hooks();
    true
}

/// Returns true to swallow the click.
fn on_mouse(msg: u32, x: i32, y: i32) -> bool {
    if SWALLOW_UP.compare_exchange(msg, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
        refresh_hooks();
        return true;
    }
    let up = match msg {
        WM_LBUTTONDOWN => WM_LBUTTONUP,
        WM_RBUTTONDOWN => WM_RBUTTONUP,
        WM_MBUTTONDOWN => WM_MBUTTONUP,
        _ => return false,
    };
    if point_is_own(x, y) || !PICKING.swap(false, Ordering::SeqCst) {
        return false;
    }
    SWALLOW_UP.store(up, Ordering::SeqCst);
    emit("point-picked", Some((x, y)));
    refresh_hooks();
    true
}

// ——— Cursor ———

/// Moves the cursor the way a mouse does, so apps see it arrive (hover
/// effects, games reading raw mouse input), then makes sure it's on the
/// exact pixel.
pub(crate) fn move_cursor(x: i32, y: i32) {
    unsafe {
        let (left, top) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let (width, height) = (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN));
        if width > 0 && height > 0 {
            // 0 to 65535 across all screens, rounded up so it maps back to this pixel.
            let normal = |at: i32, start: i32, size: i32| {
                (((at - start) as i64 * 65536 + size as i64 - 1) / size as i64).clamp(0, 65535) as i32
            };
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: normal(x, left, width),
                        dy: normal(y, top, height),
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
        // Windows moves the cursor a moment after SendInput returns.
        let mut at = POINT::default();
        for _ in 0..10 {
            if GetCursorPos(&mut at).is_ok() && (at.x - x).abs() <= 1 && (at.y - y).abs() <= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if GetCursorPos(&mut at).is_err() || at.x != x || at.y != y {
            #[cfg(test)]
            CURSOR_FIXUPS.fetch_add(1, Ordering::SeqCst);
            let _ = SetCursorPos(x, y);
        }
    }
}

#[cfg(test)]
static CURSOR_FIXUPS: AtomicU32 = AtomicU32::new(0);

// ——— Commands ———

#[tauri::command]
pub fn pick_point_start() {
    PICKING.store(true, Ordering::SeqCst);
    refresh_hooks();
}

#[tauri::command]
pub fn pick_point_cancel() {
    PICKING.store(false, Ordering::SeqCst);
    refresh_hooks();
}

#[tauri::command]
pub fn running_apps() -> Vec<RunningApp> {
    let mut apps: Vec<RunningApp> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect_window), LPARAM(&mut apps as *mut _ as isize));
    }
    apps.sort_by_key(|a| a.title.to_lowercase());
    apps
}

/// Opens a web page in the default browser. Callers only pass links fTools
/// itself builds, never one from a page or a file.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    let wide: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
    let open: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    let result = unsafe {
        ShellExecuteW(None, PCWSTR(open.as_ptr()), PCWSTR(wide.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
    };
    // ShellExecute returns a value above 32 on success.
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err("Couldn't open the browser.".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_parse() {
        assert_eq!(parse_combo("Ctrl + Shift + T"), Some(Hotkey { mods: MOD_CTRL | MOD_SHIFT, vk: b'T' as u16 }));
        for (name, vk) in [("F9", 0x78), ("Up Arrow", 0x26), ("Del", 0x2E), ("Num 5", 0x65), ("Esc", VK_ESCAPE), ("Escape", VK_ESCAPE)] {
            assert_eq!(parse_combo(name), Some(Hotkey { mods: 0, vk }), "{name}");
        }
        assert_eq!(parse_combo("Shift"), Some(Hotkey { mods: 0, vk: VK_SHIFT }));
        assert_eq!(parse_combo("Ctrl + Shift"), Some(Hotkey { mods: MOD_CTRL, vk: VK_SHIFT }));
        assert_eq!(parse_combo("Ctrl + Banana"), None);
        assert_eq!(parse_combo(""), None);
    }

    #[test]
    fn app_rules() {
        let apps = vec!["Photoshop.exe".to_string(), " chrome.exe ".to_string()];
        assert!(app_allowed(AppMode::All, &apps, None));
        assert!(app_allowed(AppMode::Only, &apps, Some("photoshop.EXE")));
        assert!(app_allowed(AppMode::Only, &apps, Some("chrome.exe")));
        assert!(!app_allowed(AppMode::Only, &apps, Some("notepad.exe")));
        assert!(!app_allowed(AppMode::Only, &apps, None));
        assert!(!app_allowed(AppMode::Except, &apps, Some("Photoshop.exe")));
        assert!(app_allowed(AppMode::Except, &apps, Some("notepad.exe")));
        assert!(app_allowed(AppMode::Except, &apps, None));
    }

    #[test]
    fn picking_takes_one_click_or_esc() {
        assert!(!on_key(WM_KEYDOWN, VK_ESCAPE), "Esc is left alone when nothing is being picked");
        PICKING.store(true, Ordering::SeqCst);
        assert!(!on_key(WM_KEYDOWN, b'A' as u16));
        assert!(on_key(WM_KEYDOWN, VK_ESCAPE));
        assert!(!on_mouse(WM_LBUTTONDOWN, -30000, -30000), "canceled");

        PICKING.store(true, Ordering::SeqCst);
        assert!(on_mouse(WM_LBUTTONDOWN, -30000, -30000));
        assert!(on_mouse(WM_LBUTTONUP, -30000, -30000), "its release is swallowed too");
        assert!(!on_mouse(WM_LBUTTONDOWN, -30000, -30000), "the next click goes through");
    }

    /// Moves the real cursor, so it's only run by hand:
    /// cargo test live_cursor -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_cursor() {
        use_physical_pixels();
        let (left, top, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        for (x, y) in [(left, top), (left + width / 2, top + height / 2), (left + 123, top + 77), (left + width - 1, top + height - 1)] {
            move_cursor(x, y);
            let mut at = POINT::default();
            unsafe { GetCursorPos(&mut at).unwrap() };
            assert_eq!((at.x, at.y), (x, y), "cursor missed {x},{y}");
        }
        // The mouse move itself (what raw-input games see) lands there, not
        // only the SetCursorPos fix-up after it.
        assert_eq!(CURSOR_FIXUPS.load(Ordering::SeqCst), 0, "SendInput missed and SetCursorPos had to fix it");
    }
}
