//! Opens a link, one to a Zoom meeting in the Zoom app without a browser.
//!
//! Zoom registers the `zoommtg:` link type, which starts the app straight
//! into a meeting. The address is on zoom.us, or redirects there, so that
//! changing the redirect is enough to change the meeting.

use crate::http;
use crate::platform::shell::{self, LaunchOutcome};

/// `zoom`: in its app. That blocks on the network: call it on a launch thread.
/// When the app can't be used, the link opens in the browser instead. The errors
/// don't have the link in them.
pub fn open_link(link: &str, zoom: bool) -> Result<LaunchOutcome, String> {
    if link.is_empty() {
        return Err("no address".into());
    }
    if !is_link(link) || (zoom && !link.starts_with("https://")) {
        return Err(if zoom { "the address has to start with https://" } else { "not an address" }.into());
    }
    Ok(if zoom { or_browser(in_app(link), || shell::open(link)) } else { shell::open(link) })
}

/// It's opened as it is, so never a program or a file: `https://...`,
/// `mailto:...`, `slack://...`. One letter would be a drive.
fn is_link(link: &str) -> bool {
    let of = |c: char| c.is_ascii_alphanumeric() || "+-.".contains(c);
    link.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.len() > 1 && scheme.chars().all(of) && scheme.starts_with(|c: char| c.is_ascii_alphabetic()) && !rest.is_empty() && !["file", "shell"].iter().any(|s| scheme.eq_ignore_ascii_case(s))
    })
}

/// The browser is for when the app can't, not for when the user said no.
fn or_browser(app: Result<LaunchOutcome, String>, browser: impl FnOnce() -> LaunchOutcome) -> LaunchOutcome {
    app.unwrap_or_else(|e| {
        crate::log!("Zoom: {e}; opening it in the browser");
        browser()
    })
}

/// Errors are logged, so they never have the link in them.
fn in_app(room: &str) -> Result<LaunchOutcome, String> {
    if !installed() {
        return Err("the Zoom app isn't installed".into());
    }
    let app = match app_link(room) {
        Some(app) => app,
        None => {
            let link = http::redirect(room, (5_000, 5_000)).map_err(|_| "its address doesn't lead to a meeting")?;
            app_link(&link).ok_or("the redirect isn't to a Zoom meeting")?
        }
    };
    match shell::open(&app) {
        LaunchOutcome::Failed(_) => Err("the Zoom app didn't start".into()),
        outcome => Ok(outcome),
    }
}

/// Whether something handles `zoommtg:` links; without this Windows would
/// offer to look for an app in the Store.
fn installed() -> bool {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_REG_SZ};
    let key = crate::platform::wide(r"zoommtg\shell\open\command");
    unsafe { RegGetValueW(HKEY_CLASSES_ROOT, key.as_ptr(), null(), RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut()) == 0 }
}

/// `https://<host>.zoom.us/j/<number>?pwd=<password>` as a link for the app.
/// It ends up on a command line, so only plain characters get through.
fn app_link(link: &str) -> Option<String> {
    let (host, rest) = link.strip_prefix("https://")?.split_once('/')?;
    let plain = |s: &str, more: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c));
    if !(host == "zoom.us" || host.ends_with(".zoom.us")) || !plain(host, ".-") {
        return None;
    }
    let rest = rest.split('#').next()?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let number = path.strip_prefix("j/")?.trim_end_matches('/');
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut out = format!("zoommtg://{host}/join?action=join&confno={number}");
    if let Some(pwd) = query.split('&').find_map(|p| p.strip_prefix("pwd=")) {
        if !plain(pwd, "._-") {
            return None;
        }
        out.push_str(&format!("&pwd={pwd}"));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_links_become_app_links() {
        assert_eq!(app_link("https://us01web.zoom.us/j/1234567890?pwd=aB3.1").as_deref(), Some("zoommtg://us01web.zoom.us/join?action=join&confno=1234567890&pwd=aB3.1"));
        assert_eq!(app_link("https://zoom.us/j/123?a=b#success").as_deref(), Some("zoommtg://zoom.us/join?action=join&confno=123"));
        for bad in ["", "http://zoom.us/j/123", "https://zoom.us.evil.com/j/1", "https://evilzoom.us/j/1", "https://zoom.us/my/name", "https://zoom.us/j/", "https://zoom.us/j/12\" --x", "https://zoom.us/j/1?pwd=a\"b"] {
            assert_eq!(app_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_a_failure_goes_to_the_browser() {
        use LaunchOutcome::*;
        for outcome in [Opened, Declined] {
            assert_eq!(or_browser(Ok(outcome.clone()), || panic!("went to the browser")), outcome);
        }
        for outcome in [Opened, Declined, Failed("no".into())] {
            assert_eq!(or_browser(Err("no app".into()), || outcome.clone()), outcome);
        }
    }

    #[test]
    fn only_an_address_is_opened() {
        for link in ["https://a.b", "http://a.b/c?d", "mailto:me@example.com", "slack://open", "ms-settings:sound"] {
            assert!(is_link(link), "{link}");
        }
        for other in ["", "a.b", r"C:\Windows\notepad.exe", "calc.exe", "file:///C:/x.exe", "shell:startup", ":x", "https:", "a b:c", r"\\server\x.exe"] {
            assert!(!is_link(other), "{other}");
        }
        assert!(open_link("", true).is_err() && open_link("http://zoom.us/j/1", true).is_err());
    }

    /// Needs the network, and an address in ZOOM_ROOM: `cargo test -- --ignored the_room`.
    #[test]
    #[ignore]
    fn the_room_redirects_to_a_meeting() {
        let room = std::env::var("ZOOM_ROOM").expect("an address that redirects to a meeting");
        assert!(installed());
        assert!(app_link(&http::redirect(&room, (5_000, 5_000)).unwrap()).is_some());
    }
}
