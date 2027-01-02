//! The selection in another program's window: copied with the program's own
//! Ctrl+C, on a clipboard that's the user's again before this returns.

use super::held;
use crate::core::commands::Ctx;
use crate::base::notices::{Button, Problem};
use crate::platform::wait::{pump_for, pump_until};
use crate::platform::window::in_front;
use crate::{clip, keys, settings};
use windows_sys::Win32::Foundation::HWND;

pub fn require_target(target: HWND) -> Result<(), String> {
    if in_front(target) { Ok(()) } else { Err("The target window lost focus".into()) }
}

/// Until the shortcut's keys are let go: they'd mix with the ones sent.
pub fn wait_for_target(c: &Ctx) -> Result<(), String> {
    if !pump_until(3000, || !keys::any_held(c.vk)) {
        return Err("Release the shortcut keys and try again".into());
    }
    require_target(c.target)
}

/// The selected text, and whether it's a whole line that wasn't selected.
/// None: nothing was copied in time.
pub fn copy(c: &Ctx) -> Result<Option<(String, bool)>, Problem> {
    copy_timed(c, settings::get().copy_ms)
}

pub fn copy_timed(c: &Ctx, timeout_ms: u64) -> Result<Option<(String, bool)>, Problem> {
    require_target(c.target)?;
    let loan = clip::begin_copy(c.hwnd, c.target).map_err(String::from)?;
    let result = (|| {
        require_target(c.target)?;
        if !keys::copy() {
            return Err("Windows could not send the copy shortcut".to_string());
        }
        if !pump_until(timeout_ms, || clip::answered(&loan)) {
            return Ok(None);
        }
        pump_for(20);
        let selected = clip::selection(c.hwnd, &loan)?;
        require_target(c.target)?;
        Ok(Some(selected))
    })();
    let owing = clip::finish(c.hwnd, loan).err().and_then(held::hold_clipboard);
    let Some(id) = owing else { return result.map_err(Problem::from) };
    // Whatever else went wrong, this is what the user has to know.
    let text = match result {
        Err(e) => format!("{e}. {}", held::NOT_PUT_BACK),
        Ok(_) => held::NOT_PUT_BACK.into(),
    };
    Err(Problem::new(text, Button::CopyHeld(id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::fake::{self, EDITOR, OTHER, PAGE, TRAY};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;

    const CTX: Ctx = Ctx { hwnd: TRAY, target: EDITOR, vk: 0 };

    /// A clipboard with two formats, one of them made on demand.
    fn before() -> Vec<(u32, Vec<u8>)> {
        let had = vec![(clip::CF_UNICODETEXT, clip::utf16("mine")), (clip::register("HTML Format"), b"<b>mine".to_vec())];
        fake::copies_formats(OTHER, had.clone(), true);
        had
    }

    #[test]
    fn a_selection_is_copied_and_the_clipboard_given_back() {
        let had = before();
        let copies = clip::user_copies();
        fake::answer_copy(|| fake::copies(EDITOR, "selected"));
        assert_eq!(copy_timed(&CTX, 50), Ok(Some(("selected".into(), false))));
        assert_eq!(fake::on_clipboard(), had);
        // The program's answer wasn't the user copying, nor what came back.
        assert_eq!(clip::user_copies(), copies);
        assert!(!clip::borrowed());
        assert_eq!(clip::restored(), clip::seq());
    }

    /// WebView2 programs copy and paste from another process than their window's.
    #[test]
    fn a_page_inside_the_window_is_the_program_too() {
        let had = before();
        let copies = clip::user_copies();
        fake::answer_copy(|| fake::copies(PAGE, "selected"));
        assert_eq!(copy_timed(&CTX, 50), Ok(Some(("selected".into(), false))));
        assert_eq!((fake::on_clipboard(), clip::user_copies()), (had.clone(), copies));

        fake::paste_in_page();
        let loan = clip::offer_text(TRAY, EDITOR, "new", 0x409, None).unwrap();
        assert!(keys::paste());
        assert!(clip::target_read());
        assert_eq!(clip::finish(TRAY, loan), Ok(clip::Written::Yes));
        assert_eq!(fake::on_clipboard(), had);

        // Once it's over, what it copies is the user's own.
        fake::copies(PAGE, "theirs");
        assert_eq!(clip::user_copies(), copies + 1);
    }

    #[test]
    fn a_whole_line_is_told_from_a_selection() {
        let line = clip::register("vscode-editor-metadata");
        fake::answer_copy(move || fake::copies_formats(EDITOR, vec![(clip::CF_UNICODETEXT, clip::utf16("line\r\n")), (line, br#"{"is_entire_line": true}"#.to_vec())], false));
        assert_eq!(copy_timed(&CTX, 50), Ok(Some(("line\r\n".into(), true))));
    }

    /// Whatever goes wrong with Ctrl+C, the user's clipboard comes back, and
    /// what went wrong is what's said.
    #[test]
    fn a_failed_copy_gives_the_clipboard_back() {
        // nothing was selected
        let had = before();
        assert_eq!(copy_timed(&CTX, 5), Ok(None));
        assert_eq!(fake::on_clipboard(), had);

        // it answers with something that's not a text, so not in time
        let had = before();
        fake::answer_copy(|| fake::copies_formats(EDITOR, vec![(8, vec![1])], false));
        assert_eq!(copy_timed(&CTX, 5), Ok(None));
        assert_eq!(fake::on_clipboard(), had);

        // it answers just as we stop waiting
        let had = before();
        fake::answer_copy(|| {});
        fake::at(fake::next_open(2), || fake::copies(EDITOR, "late"));
        assert_eq!(copy_timed(&CTX, 5), Ok(None));
        assert_eq!(fake::on_clipboard(), had);

        // it's still writing as we read
        let had = before();
        fake::answer_copy(|| fake::copies(EDITOR, "half"));
        fake::at(fake::next_open(2), || fake::copies_formats(EDITOR, vec![(8, vec![1])], false));
        assert_eq!(copy_timed(&CTX, 50), Err("Could not read the selected text".into()));
        assert_eq!(fake::on_clipboard(), had);

        // the window changed
        let had = before();
        fake::answer_copy(|| {
            fake::copies(EDITOR, "selected");
            fake::set_front(OTHER);
        });
        assert!(copy_timed(&CTX, 50).unwrap_err().text.contains("lost focus"));
        assert_eq!(fake::on_clipboard(), had);
        fake::set_front(EDITOR);

        // Windows doesn't let the keys through
        let had = before();
        fake::refuse_keys();
        assert!(copy_timed(&CTX, 5).unwrap_err().text.contains("copy shortcut"));
        assert_eq!(fake::on_clipboard(), had);
        assert_eq!(fake::pressed(VK_CONTROL), 0); // it goes with C, not by itself
    }

    #[test]
    fn a_copy_the_user_makes_meanwhile_stays() {
        before();
        let copies = clip::user_copies();
        fake::answer_copy(|| fake::copies(OTHER, "newer"));
        assert!(copy_timed(&CTX, 50).is_err());
        assert_eq!(fake::text().as_deref(), Some("newer"));
        assert_eq!(clip::user_copies(), copies + 1);
    }

    /// Another program keeps the clipboard open when it's to be put back.
    #[test]
    fn a_clipboard_that_cannot_be_put_back_is_held() {
        // The copy went well, or failed itself.
        for (front, error) in [(EDITOR, "Could not restore your clipboard"), (OTHER, "The target window lost focus. Could not restore your clipboard")] {
            let had = before();
            fake::answer_copy(|| fake::copies(EDITOR, "selected"));
            fake::at(fake::next_close(2), move || {
                fake::set_front(front);
                fake::lock(true);
            });
            let e = copy_timed(&CTX, 50).unwrap_err();
            fake::lock(false);
            fake::set_front(EDITOR);
            assert_eq!(e.text, error);
            assert!(!clip::borrowed());
            let Some(Button::CopyHeld(id)) = e.button else { panic!() };
            assert_eq!(held::copy(TRAY, id, clip::Baseline::now()), Ok("Your clipboard"));
            let there = fake::on_clipboard();
            assert!(had.iter().all(|f| there.contains(f)));
        }
    }

    #[test]
    fn a_clipboard_that_stays_locked_is_left_alone() {
        let had = before();
        fake::lock(true);
        assert!(copy_timed(&CTX, 5).unwrap_err().text.contains("unavailable"));
        fake::lock(false);
        assert_eq!((fake::on_clipboard(), fake::pressed(b'C' as u16)), (had, 0));
    }

    #[test]
    fn without_a_target_nothing_is_touched() {
        let had = before();
        let none = Ctx { target: std::ptr::null_mut(), ..CTX };
        assert!(copy_timed(&none, 0).is_err());
        assert_eq!((fake::on_clipboard(), fake::pressed(b'C' as u16)), (had, 0));
    }
}
