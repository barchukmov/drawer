//! Everything Drawer can do to a text, listed once. The shortcuts run a step on
//! the selection; the History and the saved items
//! offer all that work on something kept ([`for_kept`], [`register`]) and name
//! none. Adding one is adding an entry to the list.
//!
//! The list names the features behind the steps, so it stands with them and
//! not with the rest of `core` (see `tests/layers.rs`).

use super::commands::{Command, Does, Meta};
use super::refs::Place;
use super::registry::Registry;
use super::text::{Cancel, Change, CleanConfig, CleanError, Kept, Keyboard, Stage, StepContext, TextStep, Words};
use crate::actions;
use crate::base::messages::Page;
use crate::base::notices::{Button, Problem};
use crate::base::redact;
use crate::cleanup;
use crate::features::layout;
use crate::log;
use crate::platform::wait::pump_until;
use crate::settings::Hotkey;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, TryRecvError};
use std::sync::{Arc, LazyLock};
use std::time::Instant;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_CONTROL, VK_E};

/// The step that cleans a text up, which some features do unasked: dictation,
/// say.
pub const CLEAN: &str = "action:clean-selection";

static STEPS: LazyLock<Vec<TextStep>> = LazyLock::new(|| {
    vec![
        step(CLEAN, Some(COPY_CLEANED), Words { result: "Cleaned text", done: "Cleaned up", unchanged: "Already clean" }, |text, c| clean(text, &crate::settings::get(), c.progress, c.cancel)),
        keyboard_step(actions::LAYOUT_SWAP, layout::swap),
        keyboard_step(actions::CAPS_SWAP, layout::flip_caps),
        #[cfg(test)]
        tests::shout(),
    ]
});

const COPY_CLEANED: Kept = Kept {
    name: "copy-cleaned",
    title: "Copy cleaned text",
    short: "Copy cleaned",
    subtitle: "Its mistakes corrected; what it's from stays as it is",
    keywords: "fix correct spelling clean ai",
    icon: "sparkles",
    key: Some(Hotkey { mods: MOD_CONTROL, vk: VK_E as u32 }),
    on_image: "Read and clean up",
    uses_cloud,
};

pub fn all() -> &'static [TextStep] {
    &STEPS
}

/// `id`: its action's.
pub fn find(id: &str) -> Option<&'static TextStep> {
    all().iter().find(|s| s.meta.id == id)
}

pub fn clean_up() -> &'static TextStep {
    find(CLEAN).expect("the clean-up step")
}

/// Those that can be offered on something kept.
pub fn for_kept() -> impl Iterator<Item = (&'static TextStep, &'static Kept)> {
    all().iter().filter_map(|s| Some((s, s.kept.as_ref()?)))
}

/// The id of a step's command in a list, whose ids start with `list`.
pub fn command_id(list: &str, kept: &Kept) -> String {
    format!("{list}:{}", kept.name)
}

/// The commands of a list for the steps. The list offers them where they have
/// a [`Kept::label`].
pub fn register(to: &Registry, list: &str) {
    for (_, k) in for_kept() {
        let meta = Meta {
            id: command_id(list, k),
            title: k.title.into(),
            subtitle: k.subtitle.into(),
            keywords: k.keywords.into(),
            icon: k.icon.into(),
            default_key: k.key,
            place: Place::of(list),
        };
        to.register(Command { meta: Arc::new(meta), late: true, does: Does::Offered }).unwrap_or_else(|e| log!("{e}"));
    }
}

/// Runs `f`, which does a step, on a worker, and waits while servicing
/// messages. What it says of its progress goes to `say`, here.
pub fn on_worker<T: Send + 'static>(say: &dyn Fn(Stage), f: impl FnOnce(&StepContext<'_>) -> Result<T, Problem> + Send + 'static) -> Result<T, Problem> {
    let (stage, stages) = channel();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let progress = |s| {
            let _ = stage.send(s);
        };
        let _ = tx.send(f(&StepContext { progress: &progress, cancel: &Cancel::default(), keyboard: None }));
    });
    let mut result = None;
    pump_until(u64::MAX / 4, || {
        let done = rx.try_recv();
        stages.try_iter().for_each(say);
        match done {
            Err(TryRecvError::Empty) => return false,
            done => result = done.ok(),
        }
        true
    });
    result.unwrap_or_else(|| Err("It stopped unexpectedly".into()))
}

/// A step that has an action of its own, which describes it.
fn step(action: &str, kept: Option<Kept>, words: Words, run: impl Fn(&str, &StepContext<'_>) -> Result<Change, Problem> + Send + Sync + 'static) -> TextStep {
    TextStep { meta: actions::meta(action).expect("a text step's action"), words, kept, run: Arc::new(run) }
}

fn keyboard_step(action: &str, run: fn(&str, &Keyboard) -> Change) -> TextStep {
    let run = move |text: &str, c: &StepContext<'_>| Ok(run(text, c.keyboard.ok_or("The keyboard layout isn't known")?));
    let words = Words { result: "Retyped text", done: "Retyped", unchanged: "Nothing to retype" };
    step(action, None, words, run)
}

// --------------------------------------------------------- clean-up ----

/// Cleans `text` with the engine the settings say, loading the local model
/// first if needed. A request that's out can't be taken back, but once
/// `cancel` is set its answer is dropped.
pub fn clean(text: &str, cfg: &CleanConfig, progress: &dyn Fn(Stage), cancel: &Cancel) -> Result<Change, Problem> {
    let (t, cloud) = (Instant::now(), cleanup::use_cloud(text, cfg));
    let go_on = || if cancel.load(Ordering::Relaxed) { Err(problem(CleanError::Cancelled)) } else { Ok(()) };
    let clean = || -> Result<Change, Problem> {
        go_on()?;
        let change = if cloud {
            progress(Stage::CleaningCloud);
            cleanup::clean_cloud(text, cfg)
        } else {
            if !cleanup::healthy(cfg) {
                progress(Stage::LoadingModel);
                cleanup::start_server(cfg)?;
                go_on()?;
            }
            progress(Stage::CleaningLocal);
            cleanup::clean_local(text, cfg)
        };
        go_on()?;
        change.map_err(problem)
    };
    let result = clean().map_err(|e| Problem { text: redact::text(&e.text), ..e });
    let (length, how) = (text.chars().count(), if cloud { "cloud" } else { "local" });
    let became = match &result {
        Ok(Change::Unchanged) => "unchanged".into(),
        Ok(Change::Changed(new)) => format!("{} characters", new.chars().count()),
        Err(_) => "failed".into(),
    };
    log!("cleanup ({how}): {length} characters -> {became} in {} ms", t.elapsed().as_millis());
    result
}

/// Whether cleaning up a text that starts so sends it to a cloud service.
/// `whole`: that's all of it. None: it depends on the rest.
pub fn uses_cloud(start: &str, whole: bool, cfg: &CleanConfig) -> Option<bool> {
    let cloud = cleanup::use_cloud(start, cfg);
    // Hebrew further on may decide.
    if whole || cloud == cleanup::use_cloud(&format!("{start}\u{5D0}"), cfg) { Some(cloud) } else { None }
}

fn problem(e: CleanError) -> Problem {
    match e {
        CleanError::NoKey => Problem { text: "No cloud cleanup key. Set a Gemini or Anthropic one.".into(), button: Some(Button::Settings(Page::Refinement)) },
        CleanError::EngineFailed(why) => why.into(),
        CleanError::TooLong => "The text is too long to clean up".into(),
        CleanError::Empty => "Cleanup returned nothing".into(),
        CleanError::Refused => "The cleanup service declined this text".into(),
        CleanError::Cancelled => "The clean-up was cancelled".into(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;
    use crate::clip;
    use crate::clipboard::store::{self, Copied, Copies, Store};
    use crate::core::commands::Meta;
    use crate::core::content::{Content, Origin};
    use crate::core::refs::Place;
    use crate::settings::Settings;
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// A step only the tests have, registered as the others are.
    pub(super) fn shout() -> TextStep {
        let meta = Meta { id: "test-shout".into(), title: "Shout".into(), subtitle: String::new(), keywords: String::new(), icon: "type".into(), default_key: None, place: Place::Anywhere };
        let run = |text: &str, _: &StepContext<'_>| match text.to_uppercase() {
            _ if text.contains("fail") => Err("It didn't work".into()),
            new if new == text => Ok(Change::Unchanged),
            new => Ok(Change::Changed(new)),
        };
        let kept = Kept { name: "copy-shouted", title: "Copy shouted", short: "Copy shouted", subtitle: "Louder", keywords: "loud", icon: "sparkles", key: None, on_image: "Read and shout", uses_cloud: |_, _, _| Some(false) };
        let words = Words { result: "Shouted text", done: "Shouted", unchanged: "Loud already" };
        TextStep { meta: Arc::new(meta), words, kept: Some(kept), run: Arc::new(run) }
    }

    /// The clean-up with a stand-in for llama-server, which answers with this
    /// once.
    fn answering(reply: serde_json::Value) -> TextStep {
        let (fluid_port, _) = crate::http::tests::answer_each(vec![("200 OK".into(), "{}".into()), ("200 OK".into(), reply.to_string())]);
        let cfg = Settings { engine: crate::settings::Engine::Fluid, fluid_port, ..Settings::default() };
        TextStep { run: Arc::new(move |text, c| clean(text, &cfg, c.progress, c.cancel)), ..clean_up().clone() }
    }

    /// The engine makes this of a text. It only ever knows bare `\n`s.
    pub fn cleans_to(answer: &str) -> TextStep {
        answering(json!({"stop_type": "eos", "content": answer}))
    }

    /// The engine's answer is cut off.
    pub fn cut_off() -> TextStep {
        answering(json!({"stop_type": "limit", "content": "The st"}))
    }

    pub const CUT_OFF: &str = "The text is too long to clean up";

    #[test]
    fn progress_is_told_on_the_thread_that_waits() {
        let said = std::cell::RefCell::new(Vec::new());
        let step = cleans_to("Hi.");
        let r = on_worker(&|s| said.borrow_mut().push(s), move |c| (step.run)("hi", c));
        assert_eq!((r, said.take()), (Ok(Change::Changed("Hi.".into())), vec![Stage::CleaningLocal]));
        let died = on_worker(&|_| {}, |_| -> Result<(), Problem> { std::panic::resume_unwind(Box::new(())) });
        assert!(died.is_err());
    }

    #[test]
    fn every_way_to_fail_has_its_words() {
        for (e, text) in [(CleanError::Empty, "nothing"), (CleanError::TooLong, "too long"), (CleanError::Refused, "declined"), (CleanError::EngineFailed("Claude: HTTP 500".into()), "Claude: HTTP 500")] {
            assert!(problem(e).text.contains(text), "{text}");
        }
        let cut = cut_off();
        assert_eq!(on_worker(&|_| {}, move |c| (cut.run)("The start", c)).unwrap_err().text, CUT_OFF);
    }

    #[test]
    fn whether_it_goes_to_the_cloud_is_known_before() {
        use crate::settings::{Engine, Secret};
        let auto = Settings { gemini_key: Secret("k".into()), ..Settings::default() };
        assert_eq!((uses_cloud("hi", true, &auto), uses_cloud("שלום", true, &auto)), (Some(false), Some(true)));
        assert_eq!((uses_cloud("hi", false, &auto), uses_cloud("שלום", false, &auto)), (None, Some(true)));
        assert_eq!(uses_cloud("hi", false, &Settings::default()), Some(false)); // no key
        for (engine, cloud) in [(Engine::Cloud, true), (Engine::Fluid, false)] {
            assert_eq!(uses_cloud("hi", false, &Settings { engine, ..auto.clone() }), Some(cloud));
        }
    }

    fn context<'a>(cancel: &'a Cancel, keyboard: Option<&'a Keyboard>) -> StepContext<'a> {
        StepContext { progress: &|_| {}, cancel, keyboard }
    }

    #[test]
    fn listed_once_and_described_by_their_actions() {
        let ids: Vec<_> = all().iter().map(|s| (s.meta.id.as_str(), s.kept.is_none())).collect();
        assert_eq!(ids, [(CLEAN, false), ("action:layout-swap", true), ("action:caps-swap", true), ("test-shout", false)]);
        assert_eq!(for_kept().map(|(s, _)| s.meta.id.as_str()).collect::<Vec<_>>(), [CLEAN, "test-shout"]);
        assert_eq!(Some(&find("action:clean-selection").unwrap().meta), actions::meta("action:clean-selection").as_ref());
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
        assert_eq!(run("action:layout-swap", "akuo", &on(en, false)), changed("שלום"));
        assert_eq!(run("action:layout-swap", "שלום", &on(he, false)), changed("akuo"));
        assert_eq!(run("action:layout-swap", "AKUO", &on(he, true)), changed("שלום"));
        assert_eq!(run("action:layout-swap", "123", &on(en, false)), Change::Unchanged);
        assert_eq!(run("action:layout-swap", "akuo", &Keyboard { others: vec![en], ..on(en, false) }), Change::Unchanged);
        assert_eq!(run("action:layout-swap", "akuo", &on(0x0407, false)), Change::Unchanged); // German
        assert_eq!(run("action:caps-swap", "hELLO", &on(en, true)), changed("Hello"));
        // Without a keyboard there's nothing to go by.
        let step = find("action:layout-swap").unwrap();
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
        let mut store = Store::open(dir.clone(), Copies).unwrap();
        let cancel = Cancel::default();
        let step = find("test-shout").unwrap();
        for long in ["", &"ש".repeat(16 << 10)] {
            for (text, copied) in [
                (format!("DONE{long}\r\nEND"), Ok(format!("DONE{long}\r\nEND"))),
                (format!("done{long}\r\nend"), Ok(format!("DONE{long}\r\nEND"))),
                (format!("start{long} fail"), Err("It didn't work")),
            ] {
                store.copied(Copied::Text { text: text.clone(), html: Some(b"<b>".to_vec()), rtf: None }, "Zed".into(), Some(100)).outcome.whole().unwrap();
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
