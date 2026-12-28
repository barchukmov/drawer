//! Finds the shortest waits that still paste reliably into one app.
//!
//! Each trial pastes a fresh token into an empty line of the target through
//! the normal paste path, puts a sentinel on the clipboard right after
//! `post_ms` (as restoring the user's clipboard would), then selects the line
//! and copies it back. Seeing the token means the waits were long enough;
//! seeing the sentinel or an older token means the app read the clipboard too
//! late or from a stale cache. The line is then deleted again.
//!
//! The wait after Ctrl+V is bisected first with the wait before it held at
//! its current value, then the wait before it. A candidate only counts as
//! passing after several clean trials in a row, and the final pair (plus a
//! margin) must survive a longer confirmation run, growing until it does.

use crate::base::notices::Button;
use crate::core::{delivery, held, selection};
use crate::platform::wait::pump_for;
use crate::platform::wide;
use crate::platform::window::{in_front, process_name};
use crate::settings::{self, Settings};
use crate::{clip, keys, log};
use std::time::Instant;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyboardLayout, VK_ESCAPE};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const SENTINEL: &str = "drawer-sentinel";
/// Clean trials in a row for a bisection step to count as passing.
const STEP_PASSES: u32 = 3;
/// Clean trials in a row the final timings must survive.
const CONFIRM_PASSES: u32 = 10;
const RESOLUTION_MS: u64 = 10;
const MAX_MS: u64 = 4000;

struct Ctx {
    hwnd: HWND,
    fg: HWND,
    lcid: u32,
    base: Settings,
    tokens: u32,
    trials: u32,
    /// Slowest Ctrl+C seen, for the copy timeout.
    copy_max_ms: u64,
    /// The user's copies (`clip::user_copies`) as it began.
    copies: u64,
    /// One they made since then couldn't be put back, and is held.
    held: bool,
}

impl Ctx {
    /// Whether what a trial couldn't put back may be the user's. Else it's
    /// only the sentinel; what they had before comes back at the end.
    fn user_copied(&self) -> bool {
        clip::user_copies() != self.copies
    }
}

fn message(text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let (t, c) = (wide(&crate::base::redact::text(text)), wide("Drawer calibration"));
    unsafe { MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), flags | MB_SETFOREGROUND | MB_TOPMOST) }
}

/// Selects the caret's line and copies it. None = nothing was selected.
fn read_line(cx: &mut Ctx) -> Result<Option<String>, String> {
    check_still_here(cx)?;
    if !keys::select_line(cx.fg) {
        return Err("could not select the line".into());
    }
    pump_for(30);
    let c = crate::core::commands::Ctx { hwnd: cx.hwnd, target: cx.fg, vk: 0 };
    let t = Instant::now();
    let copied = selection::copy_timed(&c, 1000).map_err(|e| {
        if let Some(Button::CopyHeld(id)) = e.button {
            if cx.user_copied() {
                cx.held = true;
            } else {
                held::forget(&[id]);
            }
        }
        e.text
    })?;
    let Some((text, _)) = copied else { return Ok(None) };
    cx.copy_max_ms = cx.copy_max_ms.max(t.elapsed().as_millis() as u64);
    Ok((!text.is_empty()).then_some(text))
}

fn check_still_here(cx: &Ctx) -> Result<(), String> {
    if unsafe { GetAsyncKeyState(VK_ESCAPE as i32) } as u16 & 0x8000 != 0 {
        return Err("stopped with Esc".into());
    }
    if !clip::still_ours(cx.hwnd) {
        return Err("the clipboard changed".into());
    }
    if !in_front(cx.fg) {
        return Err("the target window lost focus".into());
    }
    Ok(())
}

/// One paste with the given waits. Ok(true) = the token landed.
fn trial(cx: &mut Ctx, ready_ms: u64, post_ms: u64) -> Result<bool, String> {
    check_still_here(cx)?;
    cx.tokens += 1;
    cx.trials += 1;
    let token = format!("lsw{}cal", cx.tokens);
    let cfg = Settings { ready_ms, post_ms, ..cx.base.clone() };
    delivery::paste_only(cx.hwnd, cx.fg, &token, cx.lcid, &cfg).map_err(|(e, was)| {
        if let Some(was) = was.filter(|_| cx.user_copied()) {
            cx.held |= held::hold_clipboard(was).is_some();
        }
        e
    })?;
    let got = read_line(cx)?;
    check_still_here(cx)?;
    if let Some(line) = &got {
        // Only ever delete a line holding exactly something we put there.
        let ours = line == SENTINEL || line.strip_prefix("lsw").and_then(|r| r.strip_suffix("cal")).and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n <= cx.tokens);
        if !ours {
            keys::end(); // drop the selection, keep the text
            return Err("the line holds other text, left it untouched".into());
        }
        check_still_here(cx)?;
        keys::delete();
        pump_for(30);
    }
    let ok = got.as_deref() == Some(token.as_str());
    if !ok {
        log!("calibrate: ready={ready_ms} post={post_ms}: test paste mismatch");
    }
    Ok(ok)
}

/// `n` clean trials in a row (stops at the first failure).
fn passes(cx: &mut Ctx, ready_ms: u64, post_ms: u64, n: u32) -> Result<bool, String> {
    for _ in 0..n {
        if !trial(cx, ready_ms, post_ms)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Smallest wait in [0, start] (doubling `start` if even that fails) for
/// which `ok` holds, to RESOLUTION_MS.
fn bisect(cx: &mut Ctx, name: &str, start: u64, mut ok: impl FnMut(&mut Ctx, u64) -> Result<bool, String>) -> Result<u64, String> {
    let mut hi = start.max(RESOLUTION_MS);
    while !ok(cx, hi)? {
        if hi >= MAX_MS {
            return Err(format!("pasting still fails with {name} at {hi} ms"));
        }
        hi = (hi * 2).min(MAX_MS);
    }
    if ok(cx, 0)? {
        log!("calibrate: {name} = 0");
        return Ok(0);
    }
    let mut lo = 0; // known to fail
    while hi - lo > RESOLUTION_MS {
        let mid = (lo + hi) / 2;
        let pass = ok(cx, mid)?;
        log!("calibrate: {name} {mid} ms -> {}", if pass { "ok" } else { "fail" });
        if pass { hi = mid } else { lo = mid }
    }
    log!("calibrate: {name} = {hi}");
    Ok(hi)
}

fn margin(ms: u64) -> u64 {
    ms + ms / 4 + RESOLUTION_MS
}

fn calibrate(cx: &mut Ctx) -> Result<Settings, String> {
    if read_line(cx)?.is_some() {
        // Never delete the user's text.
        return Err("Put the caret on an empty line and try again.".into());
    }
    if !passes(cx, cx.base.ready_ms.max(400), cx.base.post_ms.max(300), 1)? {
        return Err("a test paste didn't show up. Use an editable text field where Ctrl+C / Ctrl+V and Home / Shift+End work.".into());
    }

    let ready_hi = cx.base.ready_ms.max(100);
    let post = bisect(cx, "wait after paste", cx.base.post_ms, |cx, ms| passes(cx, ready_hi, ms, STEP_PASSES))?;
    let ready = bisect(cx, "wait before paste", cx.base.ready_ms, |cx, ms| passes(cx, ms, margin(post), STEP_PASSES))?;

    let (mut ready, mut post) = (margin(ready), margin(post));
    loop {
        log!("calibrate: confirming ready={ready} post={post}");
        if passes(cx, ready, post, CONFIRM_PASSES)? {
            break;
        }
        if ready.max(post) >= MAX_MS {
            return Err("timings never became reliable".into());
        }
        ready = margin(ready + ready / 2);
        post = margin(post + post / 2);
    }
    // A missed copy waits the full timeout, so keep it close to what was seen.
    let copy_ms = (cx.copy_max_ms * 2 + 30).clamp(50, 1000);
    Ok(Settings { copy_ms, ready_ms: ready, post_ms: post, ..cx.base.clone() })
}

/// Calibrates against whatever window has focus shortly after. `interactive`
/// explains first, gives the user 3 s to click into the app and asks before
/// saving; otherwise the caller has already focused the target and the
/// result is saved straight away (for scripts).
pub fn run(hwnd: HWND, interactive: bool) {
    if interactive {
        let intro = "Calibration finds the shortest waits that still paste correctly.\n\n\
            After you press OK, click into an empty line in the app to tune (a text editor; \
            pick the slowest app you use, the timings apply everywhere). Three seconds later \
            drawer pastes and deletes test text there for about half a minute. \
            Don't type meanwhile; press Esc to stop.";
        if message(intro, MB_OKCANCEL | MB_ICONINFORMATION) != IDOK {
            return;
        }
    }
    pump_for(if interactive { 3000 } else { 300 });
    let fg = unsafe { GetForegroundWindow() };
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    if fg.is_null() || pid == unsafe { GetCurrentProcessId() } {
        log!("calibrate: no target window");
        if interactive {
            message("No app had focus. Click into the app's text field after pressing OK.", MB_OK | MB_ICONWARNING);
        }
        return;
    }
    let app = process_name(pid);
    let base = settings::get();
    log!("calibrate: {app} starting from copy={} ready={} post={}", base.copy_ms, base.ready_ms, base.post_ms);
    let lcid = unsafe { GetKeyboardLayout(tid) } as usize as u32 & 0xFFFF;
    unsafe { GetAsyncKeyState(VK_ESCAPE as i32) }; // reset the "pressed since" state

    let t0 = Instant::now();
    let mut cx = Ctx { hwnd, fg, lcid, base: base.clone(), tokens: 0, trials: 0, copy_max_ms: 0, copies: 0, held: false };
    let mut owed = None;
    let mut result = match clip::begin_calibration(hwnd, fg, SENTINEL) {
        Ok(loan) => {
            cx.copies = loan.copies;
            let result = calibrate(&mut cx);
            match clip::finish(hwnd, loan) {
                Ok(clip::Written::Yes) => result,
                back => {
                    owed = back.err();
                    Err("clipboard changed or could not be restored".into())
                }
            }
        }
        Err((e, was)) => {
            owed = was;
            Err(e)
        }
    };
    if owed.and_then(held::hold_clipboard).is_some() || cx.held {
        result = Err(format!("{}: right-click the tray icon to copy it", held::NOT_PUT_BACK));
    }
    let secs = t0.elapsed().as_secs();

    let new = match result {
        Ok(s) => s,
        Err(e) => {
            log!("calibrate: {app}: failed after {} trials, {secs}s", cx.trials);
            if interactive {
                message(&format!("Calibration in {app} stopped: {e}"), MB_OK | MB_ICONWARNING);
            }
            return;
        }
    };
    let summary = format!(
        "Copy timeout: {} ms (was {})\nWait for app before paste, max: {} ms (was {})\nWait after paste if read early: {} ms (was {})",
        new.copy_ms, base.copy_ms, new.ready_ms, base.ready_ms, new.post_ms, base.post_ms
    );
    log!("calibrate: {app}: {} trials, {secs}s: {}", cx.trials, summary.replace('\n', "; "));
    if interactive {
        let ask = format!("Calibrated in {app} ({} test pastes, {secs} s):\n\n{summary}\n\nSave these timings?", cx.trials);
        if message(&ask, MB_YESNO | MB_ICONQUESTION) != IDYES {
            return;
        }
    }
    if let Err(e) = settings::edit(|s| {
        (s.copy_ms, s.ready_ms, s.post_ms) = (new.copy_ms, new.ready_ms, new.post_ms);
        Ok(())
    }) {
        log!("saving settings failed");
        if interactive {
            message(&e, MB_OK | MB_ICONWARNING);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::{Baseline, Loan, Written};
    use crate::platform::fake::{self, When, EDITOR, OTHER, TRAY};

    fn begin() -> (Ctx, Loan) {
        fake::copies(OTHER, "before");
        let loan = clip::begin_calibration(TRAY, EDITOR, SENTINEL).unwrap();
        let cx = Ctx { hwnd: TRAY, fg: EDITOR, lcid: 0x0409, base: Settings::default(), tokens: 0, trials: 0, copy_max_ms: 0, copies: loan.copies, held: false };
        (cx, loan)
    }

    /// Another program keeps the clipboard open as a trial is to put back
    /// what it found: the sentinel, or what the user copied just before.
    fn stopped(copied: bool, locked: When, step: fn(&mut Ctx) -> bool) {
        let (mut cx, loan) = begin();
        if copied {
            fake::at(fake::next_open(1), || fake::copies(OTHER, "mine"));
        }
        fake::at(locked, || fake::lock(true));
        assert!(step(&mut cx));
        fake::lock(false);
        assert_eq!((cx.held, held::list().len()), (copied, copied as usize));
        if copied {
            assert_eq!(clip::finish(TRAY, loan), Ok(Written::NewerCopy));
            assert_eq!(held::copy(TRAY, held::list()[0].0, Baseline::now()), Ok("Your clipboard"));
            assert_eq!(fake::text().as_deref(), Some("mine"));
        } else {
            assert_eq!(clip::finish(TRAY, loan), Ok(Written::Yes));
            assert_eq!(fake::text().as_deref(), Some("before"));
        }
    }

    #[test]
    fn a_copy_made_meanwhile_is_not_lost_by_reading_the_line() {
        fake::answer_copy(|| fake::copies(EDITOR, "line"));
        for copied in [true, false] {
            // Opened to set the scene, to borrow it, and to read the answer.
            stopped(copied, fake::next_close(4), |cx| read_line(cx).is_err());
        }
    }

    #[test]
    fn a_copy_made_meanwhile_is_not_lost_by_a_test_paste() {
        for copied in [true, false] {
            stopped(copied, When::Pasted, |cx| trial(cx, 0, 0).is_err());
            assert!(!held::any());
        }
        assert_eq!(fake::pasted().len(), 2);
    }
}
