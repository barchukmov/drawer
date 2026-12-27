//! Everything Drawer can do to a text, listed once. Shortcuts, menus and the
//! history ask this list ([`all`], [`find`], [`for_kept`]) instead of naming a
//! step. Adding one is adding an entry to it.
//!
//! The list names the features behind the steps, so it stands with them and
//! not with the rest of `core` (see `tests/layers.rs`).

use super::commands::Meta;
use super::text::{Cancel, Change, CleanConfig, CleanError, Keyboard, Stage, StepContext, TextStep};
use crate::actions::{self, Action};
use crate::base::messages::Page;
use crate::base::notices::{Button, Problem};
use crate::base::redact;
use crate::bindings::Where;
use crate::cleanup;
use crate::layout::{convert, lang, Hkl, Layout, LANG_ENGLISH, LANG_HEBREW};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};

static STEPS: LazyLock<Vec<TextStep>> = LazyLock::new(|| {
    vec![
        step("clean-selection", |text, c| clean(text, &crate::settings::get(), c.progress, c.cancel)),
        keyboard_step("layout-swap", swap),
        keyboard_step("caps-swap", flip_caps),
        #[cfg(test)]
        tests::shout(),
    ]
});

pub fn all() -> &'static [TextStep] {
    &STEPS
}

/// `id`: its action's.
pub fn find(id: &str) -> Option<&'static TextStep> {
    all().iter().find(|s| s.meta.id == id)
}

/// Those that can be offered on something kept: it has no keyboard.
pub fn for_kept() -> impl Iterator<Item = &'static TextStep> {
    all().iter().filter(|s| !s.needs_keyboard)
}

/// A step that has an action of its own, which describes it.
fn step(action: &str, run: impl Fn(&str, &StepContext<'_>) -> Result<Change, Problem> + Send + Sync + 'static) -> TextStep {
    let a = actions::find(action).expect("a text step's action");
    TextStep { meta: Arc::new(meta(a)), needs_keyboard: false, run: Arc::new(run) }
}

fn keyboard_step(action: &str, run: fn(&str, &Keyboard) -> Change) -> TextStep {
    let run = move |text: &str, c: &StepContext<'_>| Ok(run(text, c.keyboard.ok_or("The keyboard layout isn't known")?));
    TextStep { needs_keyboard: true, ..step(action, run) }
}

fn meta(a: &Action) -> Meta {
    Meta {
        id: a.id.into(),
        title: a.title.into(),
        subtitle: a.subtitle.into(),
        keywords: a.keywords.into(),
        icon: a.icon.into(),
        default_key: a.legacy.map(|(_, key)| key),
        place: Where::Anywhere,
    }
}

// --------------------------------------------------------- clean-up ----

/// Cleans `text` with the engine the settings say, loading the local model
/// first if needed. A request that's out can't be taken back, but once
/// `cancel` is set its answer is dropped.
pub fn clean(text: &str, cfg: &CleanConfig, progress: &dyn Fn(Stage), cancel: &Cancel) -> Result<Change, Problem> {
    let go_on = || if cancel.load(Ordering::Relaxed) { Err(problem(CleanError::Cancelled)) } else { Ok(()) };
    let clean = || -> Result<Change, Problem> {
        go_on()?;
        let change = if cleanup::use_cloud(text, cfg) {
            progress(Stage::CleaningCloud);
            cleanup::clean_cloud(text, cfg)
        } else {
            if !cleanup::healthy(cfg) {
                progress(Stage::LoadingModel);
                cleanup::start_server(cfg).map_err(Problem::from)?;
                go_on()?;
            }
            progress(Stage::CleaningLocal);
            cleanup::clean_local(text, cfg)
        };
        go_on()?;
        change.map_err(problem)
    };
    clean().map_err(|e| Problem { text: redact::text(&e.text), ..e })
}

fn problem(e: CleanError) -> Problem {
    match e {
        CleanError::NoKey => Problem { text: "No cloud cleanup key. Set a Gemini or Anthropic one.".into(), button: Some(Button::Settings(Page::Refinement)) },
        CleanError::EngineMissing => "The cleanup model isn't installed".into(),
        CleanError::EngineFailed(why) => why.into(),
        CleanError::TooLong => "The text is too long to clean up".into(),
        CleanError::Empty => "Cleanup returned nothing".into(),
        CleanError::Refused => "The cleanup service declined this text".into(),
        CleanError::Cancelled => "The clean-up was cancelled".into(),
    }
}

// ----------------------------------------------- the wrong keyboard ----

/// As if typed on the other layout, with Caps Lock off.
pub fn swap(text: &str, keyboard: &Keyboard) -> Change {
    let source = lang(keyboard.source as Hkl);
    let to = match source {
        // Caps Lock on the Hebrew layout types English letters.
        _ if keyboard.caps => LANG_HEBREW,
        LANG_ENGLISH => LANG_HEBREW,
        LANG_HEBREW => LANG_ENGLISH,
        _ => return Change::Unchanged,
    };
    match keyboard.others.iter().find(|&&h| lang(h as Hkl) == to) {
        Some(&to) => retype(text, keyboard, to, false),
        None => Change::Unchanged,
    }
}

/// As if typed on the same layout with Caps Lock the other way.
pub fn flip_caps(text: &str, keyboard: &Keyboard) -> Change {
    retype(text, keyboard, keyboard.source, !keyboard.caps)
}

fn retype(text: &str, keyboard: &Keyboard, to: isize, caps: bool) -> Change {
    let new = convert(text, &Layout::load(keyboard.source as Hkl), keyboard.caps, &Layout::load(to as Hkl), caps);
    if new == text { Change::Unchanged } else { Change::Changed(new) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip;
    use crate::clipboard::store::{self, Copied, Store};
    use crate::core::content::{Content, Origin};
    use crate::settings::Settings;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// A step only the tests have, registered as the others are.
    pub fn shout() -> TextStep {
        let meta = Meta { id: "test-shout".into(), title: "Shout".into(), subtitle: String::new(), keywords: String::new(), icon: "type".into(), default_key: None, place: Where::Anywhere };
        let run = |text: &str, _: &StepContext<'_>| match text.to_uppercase() {
            _ if text.contains("fail") => Err("It didn't work".into()),
            new if new == text => Ok(Change::Unchanged),
            new => Ok(Change::Changed(new)),
        };
        TextStep { meta: Arc::new(meta), needs_keyboard: false, run: Arc::new(run) }
    }

    fn context<'a>(cancel: &'a Cancel, keyboard: Option<&'a Keyboard>) -> StepContext<'a> {
        StepContext { progress: &|_| {}, cancel, keyboard }
    }

    #[test]
    fn listed_once_and_described_by_their_actions() {
        let ids: Vec<_> = all().iter().map(|s| (s.meta.id.as_str(), s.needs_keyboard)).collect();
        assert_eq!(ids, [("clean-selection", false), ("layout-swap", true), ("caps-swap", true), ("test-shout", false)]);
        assert_eq!(for_kept().map(|s| s.meta.id.as_str()).collect::<Vec<_>>(), ["clean-selection", "test-shout"]);
        let (clean, action) = (&find("clean-selection").unwrap().meta, actions::find("clean-selection").unwrap());
        assert_eq!((clean.title.as_str(), clean.default_key), (action.title, action.legacy.map(|l| l.1)));
        assert!(find("nope").is_none());
    }

    #[test]
    fn a_wrong_keyboard_is_put_right() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{LoadKeyboardLayoutW, KLF_NOTELLSHELL};
        let load = |id: &str| unsafe { LoadKeyboardLayoutW(crate::platform::wide(id).as_ptr(), KLF_NOTELLSHELL) } as isize;
        let (en, he) = (load("00000409"), load("0002040D"));
        let on = |source, caps| Keyboard { source, caps, others: vec![en, he] };
        let cancel = Cancel::default();
        let run = |id: &str, text: &str, k: &Keyboard| (find(id).unwrap().run)(text, &context(&cancel, Some(k))).unwrap();
        let changed = |t: &str| Change::Changed(t.into());
        assert_eq!(run("layout-swap", "akuo", &on(en, false)), changed("שלום"));
        assert_eq!(run("layout-swap", "שלום", &on(he, false)), changed("akuo"));
        assert_eq!(run("layout-swap", "AKUO", &on(he, true)), changed("שלום"));
        assert_eq!(run("layout-swap", "123", &on(en, false)), Change::Unchanged);
        assert_eq!(run("layout-swap", "akuo", &Keyboard { others: vec![en], ..on(en, false) }), Change::Unchanged);
        assert_eq!(run("layout-swap", "akuo", &on(0x0407, false)), Change::Unchanged); // German
        assert_eq!(run("caps-swap", "hELLO", &on(en, true)), changed("Hello"));
        // Without a keyboard there's nothing to go by.
        let step = find("layout-swap").unwrap();
        assert!((step.run)("akuo", &context(&cancel, None)).is_err());
        assert!(step.on(&Content::plain("akuo".into(), Origin::Unknown), &context(&cancel, None)).unwrap_err().text.contains("selection"));
    }

    #[test]
    fn a_clean_up_that_cannot_start_says_why() {
        let cloud = Settings { engine: crate::settings::Engine::Cloud, ..Settings::default() };
        let stages = Mutex::new(Vec::new());
        let progress = |s| stages.lock().unwrap().push(s);
        let cancel = Cancel::default();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(clean("hi", &cloud, &progress, &cancel).unwrap_err().text, "The clean-up was cancelled");
        assert!(stages.lock().unwrap().is_empty());
        let e = clean("hi", &cloud, &progress, &Cancel::default()).unwrap_err();
        assert_eq!(e.button, Some(Button::Settings(Page::Refinement)));
        assert_eq!(*stages.lock().unwrap(), [Stage::CleaningCloud]);
    }

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What a step on a copied text puts on the clipboard, in full.
    #[test]
    fn steps_on_a_kept_text() {
        let dir = std::env::temp_dir().join(format!("drawer-test-steps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _gone = Temp(dir.clone());
        let mut store = Store::open(dir.clone()).unwrap();
        let cancel = Cancel::default();
        let step = find("test-shout").unwrap();
        for long in ["", &"ש".repeat(16 << 10)] {
            for (text, copied) in [
                (format!("DONE{long}\r\nEND"), Ok(format!("DONE{long}\r\nEND"))),
                (format!("done{long}\r\nend"), Ok(format!("DONE{long}\r\nEND"))),
                (format!("start{long} fail"), Err("It didn't work")),
            ] {
                store.add(Copied::Text { text: text.clone(), html: Some(b"<b>".to_vec()), rtf: None }, "Zed".into(), 100).unwrap();
                let id = store::read(&dir).unwrap()[0].id.clone();
                let entry = store.get(&id).unwrap().clone();
                let result = step.on(&entry.content, &context(&cancel, None));
                match copied {
                    Ok(copied) => {
                        let formats = result.unwrap().formats(false).unwrap();
                        assert_eq!(formats.len(), 1); // the formatting was of another text
                        assert_eq!((formats[0].0, clip::text_of(&formats[0].1)), (clip::CF_UNICODETEXT, copied));
                    }
                    Err(e) => assert_eq!(result.unwrap_err().text, e),
                }
                assert_eq!(store::read(&dir).unwrap()[0], entry);
                assert_eq!(entry.content.text().unwrap().unwrap(), text);
            }
        }
        // Nothing to work on.
        let files = Content { body: crate::core::content::Body::Files(vec!["C:\\x".into()]), origin: Origin::Unknown };
        assert!(step.on(&files, &context(&cancel, None)).is_err());
    }
}
