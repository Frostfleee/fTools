// Auto Clicker: the click loop.
//
// A run happens on its own thread. The page sends one Config and gets
// "ac-progress" events (how many clicks so far) while it runs and one
// "ac-finished" when it ends, by itself (a stop condition) or because the
// page asked. Input is sent with SendInput, and positions are physical
// pixels.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::Rng;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};

use crate::input::{app_allowed, foreground_exe, modifier_vk, move_cursor, parse_combo, point_is_own, use_physical_pixels, warn_if_blocked, AppMode};
use crate::{ac_resolve_key_press, ac_send_key_event, AcHighResTimer, AcKeyPress};

/// What one tick presses: a mouse button (or a wheel notch) or a key combo.
#[derive(Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Input {
    Mouse {
        button: String,
        #[serde(default)]
        hold: bool,
    },
    Key {
        key: String,
        #[serde(default)]
        hold: bool,
    },
}

#[derive(Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Target {
    x: i32,
    y: i32,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    inputs: Vec<Input>,
    /// Presses per tick (1 single, 2 double, 3 triple...), with this gap between them.
    #[serde(default = "one")]
    burst: u32,
    #[serde(default = "default_burst_gap")]
    burst_gap: u64,
    /// Time between ticks, in ms.
    interval_ms: u64,
    /// How much each wait varies: this percent of it, plus this many ms, either way.
    #[serde(default)]
    random_percent: u64,
    #[serde(default)]
    random_ms: u64,
    /// How long each press is held, varying by this percent.
    #[serde(default = "default_press")]
    press_ms: u64,
    #[serde(default = "default_press_random")]
    press_random: u64,
    /// Send the inputs one per tick, in turn, instead of all together.
    #[serde(default)]
    sequence: bool,
    #[serde(default)]
    start_delay: u64,
    /// Stop after this many clicks / this long (0: never).
    #[serde(default)]
    stop_clicks: u64,
    #[serde(default)]
    stop_ms: u64,
    #[serde(default)]
    stop_on_move: bool,
    /// Click at these points, in turn, instead of where the cursor is.
    #[serde(default)]
    targets: Vec<Target>,
    #[serde(default)]
    random_order: bool,
    #[serde(default)]
    target_jitter: i32,
    #[serde(default)]
    return_cursor: bool,
    #[serde(default)]
    app_mode: AppMode,
    #[serde(default)]
    apps: Vec<String>,
}

fn one() -> u32 {
    1
}
fn default_burst_gap() -> u64 {
    40
}
fn default_press() -> u64 {
    20
}
fn default_press_random() -> u64 {
    12
}

enum Resolved {
    Mouse { down: MOUSE_EVENT_FLAGS, up: Option<MOUSE_EVENT_FLAGS>, data: u32 },
    Key { mods: Vec<AcKeyPress>, main: AcKeyPress },
}

fn resolve(input: &Input) -> Result<(Resolved, bool), String> {
    match input {
        Input::Mouse { button, hold } => {
            let (down, up, data) = match button.as_str() {
                "left" => (MOUSEEVENTF_LEFTDOWN, Some(MOUSEEVENTF_LEFTUP), 0),
                "right" => (MOUSEEVENTF_RIGHTDOWN, Some(MOUSEEVENTF_RIGHTUP), 0),
                "middle" => (MOUSEEVENTF_MIDDLEDOWN, Some(MOUSEEVENTF_MIDDLEUP), 0),
                "back" => (MOUSEEVENTF_XDOWN, Some(MOUSEEVENTF_XUP), 1),
                "forward" => (MOUSEEVENTF_XDOWN, Some(MOUSEEVENTF_XUP), 2),
                "scrollup" => (MOUSEEVENTF_WHEEL, None, 120),
                "scrolldown" => (MOUSEEVENTF_WHEEL, None, (-120i32) as u32),
                other => return Err(format!("Unrecognized mouse button \"{other}\".")),
            };
            // A wheel notch has no "held" state.
            Ok((Resolved::Mouse { down, up, data }, *hold && up.is_some()))
        }
        Input::Key { key, hold } => {
            let hotkey = parse_combo(key).ok_or_else(|| format!("Unrecognized key \"{key}\"."))?;
            let mods = [crate::input::MOD_CTRL, crate::input::MOD_SHIFT, crate::input::MOD_ALT, crate::input::MOD_WIN]
                .into_iter()
                .filter(|bit| hotkey.mods & bit != 0)
                .map(|bit| ac_resolve_key_press(modifier_vk(bit)))
                .collect();
            Ok((Resolved::Key { mods, main: ac_resolve_key_press(hotkey.vk) }, *hold))
        }
    }
}

fn send_mouse(flags: MOUSE_EVENT_FLAGS, data: u32) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    unsafe {
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

impl Resolved {
    fn press(&self) {
        match self {
            Resolved::Mouse { down, data, .. } => send_mouse(*down, *data),
            Resolved::Key { mods, main } => {
                for m in mods {
                    ac_send_key_event(*m, false);
                }
                ac_send_key_event(*main, false);
            }
        }
    }

    fn release(&self) {
        match self {
            Resolved::Mouse { up, data, .. } => {
                if let Some(up) = up {
                    send_mouse(*up, *data);
                }
            }
            Resolved::Key { mods, main } => {
                ac_send_key_event(*main, true);
                for m in mods.iter().rev() {
                    ac_send_key_event(*m, true);
                }
            }
        }
    }
}

/// Inputs held down for the whole run, let go of however the run ends.
struct HeldDown<'a>(&'a [Resolved]);

impl<'a> HeldDown<'a> {
    fn new(inputs: &'a [Resolved]) -> Self {
        for input in inputs {
            input.press();
        }
        HeldDown(inputs)
    }
}

impl Drop for HeldDown<'_> {
    fn drop(&mut self) {
        for input in self.0.iter().rev() {
            input.release();
        }
    }
}

/// Sleeps, giving up as soon as the run is stopped. False if it was.
fn sleep_unless_stopped(duration: Duration, stop: &AtomicBool) -> bool {
    wait_until(Instant::now() + duration, stop)
}

/// Waits for a moment in time: sleeping while it's far, spinning for the
/// last millisecond, since a sleep can overshoot by one. False if stopped.
fn wait_until(deadline: Instant, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let left = deadline - now;
        if left > Duration::from_millis(2) {
            std::thread::sleep((left - Duration::from_millis(1)).min(Duration::from_millis(20)));
        } else {
            std::hint::spin_loop();
        }
    }
}

fn vary(base_ms: u64, percent: u64, plus_ms: u64) -> Duration {
    let amplitude = (base_ms as f64 * percent.min(90) as f64 / 100.0) as i64 + plus_ms as i64;
    let jitter = if amplitude > 0 { rand::thread_rng().gen_range(-amplitude..=amplitude) } else { 0 };
    Duration::from_millis((base_ms as i64 + jitter).max(1) as u64)
}

fn cursor() -> Option<POINT> {
    let mut at = POINT::default();
    unsafe { GetCursorPos(&mut at) }.ok().map(|_| at)
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct End {
    clicks: u64,
    ms: u64,
    /// "stopped" (asked to), "limit" (a stop condition), "moved" or "error".
    reason: &'static str,
}

/// Runs until stopped or a stop condition is met. `progress` is told the
/// number of clicks so far, now and then.
fn run(cfg: &Config, inputs: &[Resolved], holds: &[Resolved], stop: &AtomicBool, progress: &dyn Fn(u64)) -> End {
    let started = Instant::now();
    let mut clicks = 0u64;
    let end = |clicks: u64, reason| End { clicks, ms: started.elapsed().as_millis() as u64, reason };
    if !sleep_unless_stopped(Duration::from_millis(cfg.start_delay), stop) {
        return end(0, "stopped");
    }
    let origin = cursor();
    let _held = HeldDown::new(holds);
    let work = Instant::now();
    let interval = cfg.interval_ms.max(1);
    let burst = cfg.burst.clamp(1, 10);
    let mut next = Instant::now();
    let mut last_emit = Instant::now();
    let (mut seq, mut target) = (0usize, 0usize);
    let mut last_pos = cursor();
    let mut allowed = true;
    let mut allowed_at: Option<Instant> = None;
    let mut reason = "stopped";
    let has_mouse = inputs.iter().any(|i| matches!(i, Resolved::Mouse { .. }));

    loop {
        if !wait_until(next, stop) {
            break;
        }
        if cfg.stop_clicks > 0 && clicks >= cfg.stop_clicks || cfg.stop_ms > 0 && work.elapsed() >= Duration::from_millis(cfg.stop_ms) {
            reason = "limit";
            break;
        }
        // Only while the app in front is one it's allowed to click in.
        if cfg.app_mode != AppMode::All {
            if allowed_at.is_none_or(|at| at.elapsed() > Duration::from_millis(100)) {
                allowed = app_allowed(cfg.app_mode, &cfg.apps, foreground_exe().as_deref());
                allowed_at = Some(Instant::now());
            }
            if !allowed {
                next = Instant::now() + Duration::from_millis(50);
                continue;
            }
        }
        if cfg.stop_on_move {
            if let (Some(now), Some(then)) = (cursor(), last_pos) {
                if (now.x - then.x).abs() > 4 || (now.y - then.y).abs() > 4 {
                    reason = "moved";
                    break;
                }
            }
        }
        if cfg.targets.is_empty() {
            // Clicking the app's own window would press its Stop button.
            if has_mouse && cursor().is_some_and(|at| point_is_own(at.x, at.y)) {
                next = Instant::now() + Duration::from_millis(50);
                continue;
            }
        } else {
            let index = if cfg.random_order && cfg.targets.len() > 1 {
                rand::thread_rng().gen_range(0..cfg.targets.len())
            } else {
                let i = target % cfg.targets.len();
                target += 1;
                i
            };
            let Target { mut x, mut y } = cfg.targets[index];
            if cfg.target_jitter > 0 {
                let radius = cfg.target_jitter.min(500);
                x += rand::thread_rng().gen_range(-radius..=radius);
                y += rand::thread_rng().gen_range(-radius..=radius);
            }
            move_cursor(x, y);
        }
        last_pos = cursor();

        let tick = if cfg.sequence {
            let one = &inputs[seq % inputs.len()..][..1];
            seq += 1;
            one
        } else {
            inputs
        };
        for i in 0..burst {
            for input in tick {
                input.press();
            }
            // A press can't outlast the time between clicks.
            let hold = vary(cfg.press_ms.max(1), cfg.press_random, 0).min(Duration::from_millis(interval));
            sleep_unless_stopped(hold, stop);
            for input in tick.iter().rev() {
                input.release();
            }
            clicks += 1;
            if cfg.stop_clicks > 0 && clicks >= cfg.stop_clicks {
                break;
            }
            if i + 1 < burst && !sleep_unless_stopped(Duration::from_millis(cfg.burst_gap), stop) {
                break;
            }
        }
        if last_emit.elapsed() > Duration::from_millis(150) {
            progress(clicks);
            last_emit = Instant::now();
        }
        next += vary(interval, cfg.random_percent, cfg.random_ms);
        // Falling behind doesn't mean a flood of clicks to catch up.
        next = next.max(Instant::now());
    }
    if cfg.return_cursor {
        if let Some(at) = origin {
            unsafe {
                let _ = SetCursorPos(at.x, at.y);
            }
        }
    }
    end(clicks, reason)
}

static CURRENT: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn validate(cfg: &Config) -> Result<(Vec<Resolved>, Vec<Resolved>), String> {
    let mut inputs = Vec::new();
    let mut holds = Vec::new();
    for input in &cfg.inputs {
        let (resolved, hold) = resolve(input)?;
        if hold { holds.push(resolved) } else { inputs.push(resolved) }
    }
    if inputs.is_empty() && holds.is_empty() {
        return Err("Add something to press first.".to_string());
    }
    Ok((inputs, holds))
}

#[tauri::command]
pub fn autoclicker_start(app: AppHandle, config: Config) -> Result<(), String> {
    let (inputs, holds) = validate(&config)?;
    let stop = Arc::new(AtomicBool::new(false));
    if let Some(old) = CURRENT.lock().unwrap_or_else(|e| e.into_inner()).replace(stop.clone()) {
        old.store(true, Ordering::SeqCst);
    }
    std::thread::spawn(move || {
        use_physical_pixels();
        let _timer = AcHighResTimer::acquire();
        warn_if_blocked();
        let progress = |clicks: u64| {
            let _ = app.emit("ac-progress", clicks);
        };
        // Nothing to click, only keys held: stays up until stopped.
        let end = if inputs.is_empty() {
            let _held = HeldDown::new(&holds);
            let started = Instant::now();
            while !stop.load(Ordering::SeqCst) && (config.stop_ms == 0 || started.elapsed() < Duration::from_millis(config.stop_ms)) {
                std::thread::sleep(Duration::from_millis(10));
            }
            End { clicks: 0, ms: started.elapsed().as_millis() as u64, reason: if stop.load(Ordering::SeqCst) { "stopped" } else { "limit" } }
        } else {
            run(&config, &inputs, &holds, &stop, &progress)
        };
        {
            let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
            if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &stop)) {
                *current = None;
            }
        }
        let _ = app.emit("ac-finished", end);
    });
    Ok(())
}

#[tauri::command]
pub fn autoclicker_stop() {
    if let Some(flag) = CURRENT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        flag.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> Config {
        serde_json::from_str(json).unwrap()
    }

    // F24 is bound to nothing, so these send real key events harmlessly.
    const F24: &str = r#"{"type":"key","key":"F24"}"#;

    #[test]
    fn config_reads_the_page_shape_and_defaults() {
        let c = config(&format!(
            r#"{{"inputs":[{{"type":"mouse","button":"left"}},{F24},{{"type":"key","key":"Shift","hold":true}}],"intervalMs":100,
                "targets":[{{"x":1,"y":2}}],"appMode":"only","apps":["a.exe"],"stopOnMove":true}}"#
        ));
        assert_eq!((c.burst, c.burst_gap, c.press_ms, c.press_random, c.interval_ms), (1, 40, 20, 12, 100));
        assert_eq!(c.targets, [Target { x: 1, y: 2 }]);
        assert!(c.stop_on_move && c.app_mode == AppMode::Only && c.inputs.len() == 3);
        let (inputs, holds) = validate(&c).unwrap();
        assert_eq!((inputs.len(), holds.len()), (2, 1));
    }

    #[test]
    fn bad_inputs_are_refused_before_anything_is_pressed() {
        let bad = |input: &str| validate(&config(&format!(r#"{{"inputs":[{input}],"intervalMs":10}}"#))).err();
        assert!(bad(r#"{"type":"mouse","button":"banana"}"#).is_some());
        assert!(bad(r#"{"type":"key","key":"Ctrl + Banana"}"#).is_some());
        assert!(validate(&config(r#"{"inputs":[],"intervalMs":10}"#)).is_err());
        // A wheel notch can't be held.
        let (inputs, holds) = validate(&config(r#"{"inputs":[{"type":"mouse","button":"scrollup","hold":true}],"intervalMs":10}"#)).unwrap();
        assert_eq!((inputs.len(), holds.len()), (1, 0));
    }

    #[test]
    fn waits_vary_within_their_range() {
        for _ in 0..200 {
            let d = vary(100, 10, 5).as_millis();
            assert!((85..=115).contains(&d), "{d}");
        }
        assert_eq!(vary(100, 0, 0), Duration::from_millis(100));
        assert!(vary(1, 90, 0) >= Duration::from_millis(1));
    }

    #[test]
    fn stops_after_the_set_number_of_clicks_and_time() {
        let stop = AtomicBool::new(false);
        let c = config(&format!(r#"{{"inputs":[{F24}],"intervalMs":5,"pressMs":2,"stopClicks":10,"randomPercent":0}}"#));
        let (inputs, holds) = validate(&c).unwrap();
        let end = run(&c, &inputs, &holds, &stop, &|_| {});
        assert_eq!((end.clicks, end.reason), (10, "limit"));
        assert!(end.ms >= 40 && end.ms < 20_000, "{}", end.ms);

        // A burst counts every press, and stops on the limit, not after it.
        let c = config(&format!(r#"{{"inputs":[{F24}],"intervalMs":10,"pressMs":2,"burst":3,"burstGap":2,"stopClicks":9}}"#));
        let (inputs, holds) = validate(&c).unwrap();
        assert_eq!(run(&c, &inputs, &holds, &stop, &|_| {}).clicks, 9);

        let c = config(&format!(r#"{{"inputs":[{F24}],"intervalMs":20,"pressMs":2,"stopMs":150}}"#));
        let (inputs, holds) = validate(&c).unwrap();
        let end = run(&c, &inputs, &holds, &stop, &|_| {});
        assert_eq!(end.reason, "limit");
        assert!((140..20_000).contains(&end.ms), "{}", end.ms);
    }

    #[test]
    fn stop_ends_a_run_even_in_a_long_wait_or_start_delay() {
        let c = config(&format!(r#"{{"inputs":[{F24}],"intervalMs":3600000,"startDelay":0}}"#));
        let (inputs, holds) = validate(&c).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let started = Instant::now();
            let end = run(&c, &inputs, &holds, &flag, &|_| {});
            (end, started.elapsed())
        });
        // Stop once the first click is out (and the run is now in its hour of waiting).
        std::thread::sleep(Duration::from_millis(80));
        stop.store(true, Ordering::SeqCst);
        let (end, took) = handle.join().unwrap();
        // The first click goes right away; then it's waiting an hour.
        assert_eq!((end.clicks, end.reason), (1, "stopped"));
        assert!(took < Duration::from_secs(20), "{took:?}");

        let c = config(&format!(r#"{{"inputs":[{F24}],"intervalMs":10,"startDelay":60000}}"#));
        let (inputs, holds) = validate(&c).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || run(&c, &inputs, &holds, &flag, &|_| {}));
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::SeqCst);
        assert_eq!(handle.join().unwrap().clicks, 0);
    }

    #[test]
    fn inputs_pressed_in_turn_cycle_through_them() {
        // One input per tick, in turn: ten ticks are ten clicks.
        let c = config(&format!(r#"{{"inputs":[{F24},{F24}],"intervalMs":4,"pressMs":1,"sequence":true,"stopClicks":10}}"#));
        let (inputs, holds) = validate(&c).unwrap();
        let end = run(&c, &inputs, &holds, &AtomicBool::new(false), &|_| {});
        assert_eq!(end.clicks, 10);
    }
}
