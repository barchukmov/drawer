//! What can be done with a row of the one History, and the keys for it.
//!
//! The commands are under the ids they always had (`clipboard:*` for a copy,
//! `dictation:*` for a dictation), so whatever the user set or removed in
//! drawer.ini still holds, and an older Drawer reads it too.
//!
//! **Keys go by the row.** What can be done with a row of either kind has the
//! same keys on both ([`TWINS`]): Ctrl+P keeps a copy and a dictation. Settings
//! has those once. The user may have given the same keys to one thing on a copy
//! and to another on a dictation: both stay, the row's own kind decides
//! ([`pressed`]), and Settings says it at both ([`conflicts`]).
//!
//! What the window does, `rows` being its `list.all()`:
//!
//! - a key: [`pressed`] with `|place| list.binding(place, ks, cx)`, then
//!   [`by_key`]; Ctrl+C and a double click stand for [`copy`];
//! - a menu or a toolbar: [`offers`] with the row as its target, then
//!   [`by_label`], which looks the row up again by its id;
//! - then [`Chosen::step`] says what's the window's to do, and [`begin`] does
//!   the rest.

use super::{copies, said, Entry, Row, Source};
use crate::base::messages::Mode;
use crate::base::notices::Problem;
use crate::bindings::Binding;
use crate::clipboard::store as clips;
use crate::core::commands::{Act, After, Meta, Offer};
use crate::core::refs::Place;
use crate::core::registry::Registry;
use crate::dictation::store as dictations;
use crate::settings::Settings;
use crate::spotlight::keys::{self, Asks};
use futures::FutureExt as _;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

/// Those for the window, whatever is selected in it, if anything is.
const OF_THE_WINDOW: [&str; 1] = [copies::NEXT_TYPE];

/// Those that do the same whatever the entry says by now.
const WHATEVER_IT_SAYS: [&str; 4] = [copies::PIN, copies::NEXT_TYPE, said::KEEP, said::PLAY];

/// Those that copy, and nothing else.
pub const COPIES: [&str; 4] = [copies::COPY, copies::COPY_PLAIN, said::COPY, said::COPY_RAW];

/// What's one thing on both kinds of rows: the copy's command, the dictation's.
pub const TWINS: [(&str, &str); 4] = [(copies::COPY, said::COPY), (copies::COPY_PLAIN, said::COPY_RAW), (copies::PIN, said::KEEP), (copies::REMOVE, said::REMOVE)];

/// The other command of a pair in [`TWINS`].
pub fn twin(id: &str) -> Option<&'static str> {
    TWINS.into_iter().find_map(|(copy, said)| if id == copy { Some(said) } else { (id == said).then_some(copy) })
}

/// The commands of both kinds of rows, as each process starts.
pub fn register(to: &Registry) {
    keys::register_rows(to, &copies::ROWS);
    keys::register_rows(to, &said::ROWS);
}

/// What the offers go by, besides the row.
#[derive(Clone, Copy)]
pub struct Now<'a> {
    pub cfg: &'a Settings,
    /// The [`Row::id`] of the dictation that's playing.
    pub playing: Option<&'a str>,
}

impl Now<'_> {
    fn plays(&self, row: &Row) -> bool {
        self.playing == Some(row.id().as_str())
    }
}

/// What can be done with the selected row, or without one. In the order of its
/// kind's table, those of the window last.
pub fn offers(commands: &Registry, row: Option<&Row>, now: Now) -> Vec<Offer> {
    let mut all = Vec::new();
    let mut copy = None;
    match row.map(|r| (r, &r.entry)) {
        Some((row, Entry::Dictation(e))) => all = keys::offers(commands, &said::ROWS, &said::Target::new((**e).clone(), now.plays(row))),
        Some((_, Entry::Copy(e))) => copy = Some((**e).clone()),
        None => {}
    }
    // Without a copy, that's only what is for the window.
    all.extend(keys::offers(commands, &copies::ROWS, &copies::Target::new(copy, now.cfg)));
    all
}

/// The command for a double click, or Ctrl+C.
pub fn copy(row: &Row) -> &'static str {
    match row.source() {
        Source::Clipboard => copies::COPY,
        Source::Dictation => said::COPY,
    }
}

/// The command some keys are for on this row. `look` finds what they are in the
/// window of a place. It's what the row's own kind has them for, or else what
/// they do for the window; never something for the other kind.
pub fn pressed(row: Option<&Row>, look: impl Fn(Place) -> Option<Result<Arc<Meta>, Problem>>) -> Option<Result<Arc<Meta>, Problem>> {
    let of_window = |c: &Result<Arc<Meta>, Problem>| c.as_ref().is_ok_and(|m| OF_THE_WINDOW.contains(&m.id.as_str()));
    row.and_then(|r| look(r.source().place())).or_else(|| look(Place::Clipboard).filter(of_window))
}

/// An offer to do now, and the row it's for as it is now.
pub struct Chosen {
    pub row: Option<Row>,
    pub offer: Offer,
}

/// What a key does to the selected row.
pub fn by_key(commands: &Registry, row: Option<&Row>, what: &Meta, now: Now) -> Result<Chosen, Problem> {
    let offer = keys::by_key(&offers(commands, row, now), what)?;
    Ok(Chosen { row: row.cloned(), offer })
}

/// What a menu's entry or a button does, which was `shown` when the row was
/// `was`. It's done to the row that has its id in `rows` now, and refused if
/// that's gone, or says something else than what the user saw.
pub fn by_label(commands: &Registry, rows: &[Row], was: &Row, shown: &Offer, now: Now) -> Result<Chosen, Problem> {
    let Some(row) = rows.iter().find(|r| r.id() == was.id()) else {
        let gone = match was.source() {
            Source::Clipboard => "That copy is gone.",
            Source::Dictation => "That dictation is gone.",
        };
        return Err(gone.into());
    };
    let id = shown.meta.id.as_str();
    if !WHATEVER_IT_SAYS.contains(&id) && !says_the_same(was, row) {
        return Err("That item has changed meanwhile, so nothing was done.".into());
    }
    let offers = offers(commands, Some(row), now);
    let offer = keys::by_label(&offers, shown)?;
    // Play and Stop are the same command: the window does the other one.
    if id == said::PLAY && !offers.iter().any(|o| o.meta.id == id && o.label() == shown.label()) {
        return Err("Playback has changed.".into());
    }
    Ok(Chosen { row: Some(row.clone()), offer })
}

/// Not whether it's kept, when it was copied or where.
fn says_the_same(a: &Row, b: &Row) -> bool {
    match (&a.entry, &b.entry) {
        (Entry::Copy(a), Entry::Copy(b)) => a.content.body == b.content.body,
        (Entry::Dictation(a), Entry::Dictation(b)) => (&a.raw, &a.text) == (&b.raw, &b.text),
        _ => false,
    }
}

pub type Work = Arc<dyn Fn() -> Result<After, Problem> + Send + Sync>;

/// What it takes of the window.
pub enum Step {
    /// The [next](super::Filter::next) filter.
    NextFilter,
    /// To ask for a name, and save this copy under it.
    Name(Arc<clips::Entry>),
    /// To play this one's recording, or stop if that's what's playing.
    Play(Arc<dictations::Entry>),
    Switch(Mode),
    /// To show Convert with these.
    Convert(Vec<PathBuf>),
    /// To [`begin`] it, and do what comes of it.
    Begin {
        meta: Arc<Meta>,
        work: Work,
        /// First stop what's playing: the file can't go meanwhile.
        silence: bool,
    },
}

impl Chosen {
    pub fn step(self, now: Now) -> Result<Step, Problem> {
        let Chosen { row, offer: Offer { meta, act, .. } } = self;
        let row = row.as_ref();
        Ok(match (act, meta.id.as_str(), row.map(|r| &r.entry)) {
            (Act::Host, copies::NEXT_TYPE, _) => Step::NextFilter,
            (Act::Host, copies::SAVE, Some(Entry::Copy(e))) => Step::Name(e.clone()),
            (Act::Host, copies::CONVERT, Some(Entry::Copy(e))) => Step::Convert(copies::convertible(&e.content)),
            (Act::Host, said::PLAY, Some(Entry::Dictation(e))) => Step::Play(e.clone()),
            (Act::Host, ..) => return Err("The history can't do that.".into()),
            (Act::Switch(mode), ..) => Step::Switch(mode),
            (Act::Work(work), id, _) => {
                let silence = id == said::REMOVE && row.is_some_and(|r| now.plays(r));
                Step::Begin { meta, work, silence }
            }
        })
    }
}

/// One line for both lists: what's asked of the tray about one row mustn't get
/// ahead of what was asked before about another.
static ASKS: Asks = Asks::new();

/// Does it: what asks the tray in its turn, and what opens something at once.
pub fn begin(meta: &Meta, work: Work) -> impl Future<Output = Result<After, Problem>> + use<> {
    if meta.id == copies::OPEN { keys::work(meta, work).left_future() } else { ASKS.work(meta, work).right_future() }
}

/// The keys that do one thing on a copy and another on a dictation because the
/// user changed them: the copy's and the dictation's, for each. Both stay as
/// they are. Not those that came so, nor what's the same on both.
pub fn conflicts(commands: &Registry, copies: &[Binding], dictations: &[Binding]) -> Vec<(Binding, Binding)> {
    let came_so = |b: &Binding| commands.find(&b.item.id).is_some_and(|c| c.meta.default_key == Some(b.hotkey));
    let pairs = copies.iter().flat_map(|c| dictations.iter().filter(|d| d.hotkey == c.hotkey).map(move |d| (c, d)));
    pairs.filter(|(c, d)| twin(&c.item.id) != Some(&d.item.id) && !(came_so(c) && came_so(d))).map(|(c, d)| (c.clone(), d.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{copy as a_copy, dictation};
    use super::*;
    use crate::base::messages::{asked, ClipboardVerb, DictationVerb, Request, ToTray};
    use crate::core::content::{Body, ImageRef};
    use crate::dictation::store::State;
    use crate::settings::{read_with, to_text, Hotkey};
    use crate::spotlight::keys::tests::{commands, ids};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

    fn now(cfg: &Settings) -> Now<'_> {
        Now { cfg, playing: None }
    }

    fn a_text(id: &str, text: &str) -> Row {
        a_copy(id, 1, text).into()
    }

    fn a_dictation(id: &str, text: &str) -> Row {
        dictation(id, 1, text).into()
    }

    fn shown(row: &Row, id: &str, now: Now) -> Offer {
        offers(&commands(), Some(row), now).into_iter().find(|o| o.meta.id == id).unwrap_or_else(|| panic!("{id}"))
    }

    fn to_copies(what: ClipboardVerb) -> ToTray {
        ToTray::Clipboard(Request { what, id: "2-1".into() })
    }

    fn to_dictations(what: DictationVerb) -> ToTray {
        ToTray::Dictation(Request { what, id: "2-1".into() })
    }

    /// Does what's chosen, and says what the tray was asked.
    fn sent(chosen: Chosen, now: Now) -> ToTray {
        let Ok(Step::Begin { work, .. }) = chosen.step(now) else { panic!() };
        asked();
        work().unwrap();
        let [message] = <[ToTray; 1]>::try_from(asked()).unwrap();
        message
    }

    #[test]
    fn each_kind_of_row_has_its_own() {
        let (cfg, r) = (Settings::default(), commands());
        let mut image = a_copy("1", 1, "");
        image.content.body = Body::Image(ImageRef { png: "".into(), size: (1, 1), bytes: 0 });
        let working = dictations::Entry { raw: String::new(), state: State::Working, ..dictation("1", 1, "") };
        const WINDOW: &str = "clipboard:next-type";
        for (what, row, of, has) in [
            ("a text", Some(a_text("1", "hi")), "clipboard", "copy copy-plain copy-cleaned save pin remove"),
            ("a link", Some(a_text("1", "https://a.b")), "clipboard", "copy copy-plain open save pin remove"),
            ("an image", Some(image.into()), "clipboard", "copy copy-plain read-image save pin remove"),
            ("a dictation", Some(a_dictation("1", "Hi.")), "dictation", "copy copy-raw play again keep remove"),
            ("one in work", Some(working.into()), "dictation", "play keep"),
            ("nothing", None, "", ""),
        ] {
            let offers = offers(&r, row.as_ref(), now(&cfg));
            let want: Vec<String> = has.split_whitespace().map(|name| format!("{of}:{name}")).chain([WINDOW.into()]).collect();
            assert_eq!(ids(&offers), want, "{what}");
        }
    }

    #[test]
    fn both_kinds_are_kept_and_let_go_in_their_own_list() {
        let (cfg, r) = (Settings::default(), commands());
        let now = now(&cfg);
        for kept in [false, true] {
            let mut copy = a_copy("2-1", 1, "hi");
            copy.pinned = kept;
            let said = dictations::Entry { kept, ..dictation("2-1", 1, "Hi.") };
            let to_copy = to_copies(if kept { ClipboardVerb::Unpin } else { ClipboardVerb::Pin });
            let to_said = to_dictations(if kept { DictationVerb::Unkeep } else { DictationVerb::Keep });
            for (row, id, asks) in [(Row::from(copy), copies::PIN, to_copy), (Row::from(said), said::KEEP, to_said)] {
                let offer = shown(&row, id, now);
                assert_eq!(offer.label(), if kept { "Unkeep" } else { "Keep" });
                assert_eq!(sent(by_key(&r, Some(&row), &offer.meta, now).unwrap(), now), asks);
                // Kept or let go meanwhile: it does what it said.
                let mut other = row.clone();
                match &mut other.entry {
                    Entry::Copy(e) => Arc::make_mut(e).pinned = !kept,
                    Entry::Dictation(e) => Arc::make_mut(e).kept = !kept,
                }
                assert_eq!(sent(by_label(&r, &[other], &row, &offer, now).unwrap(), now), asks);
            }
        }
    }

    /// Both lists have a `2-1`.
    #[test]
    fn it_is_done_to_the_row_with_that_id_if_it_is_still_the_same() {
        let (cfg, r) = (Settings::default(), commands());
        let now = now(&cfg);
        let (copy, said) = (a_text("2-1", "one"), a_dictation("2-1", "One."));
        let rows = [copy.clone(), said.clone()];
        let choose = |rows: &[Row], was: &Row, id: &str| by_label(&r, rows, was, &shown(was, id, now), now);
        let why = |c: Result<Chosen, Problem>| c.err().unwrap().text;
        for (was, id, asks) in [
            (&copy, copies::REMOVE, to_copies(ClipboardVerb::Remove)),
            (&copy, copies::COPY, to_copies(ClipboardVerb::Copy)),
            (&said, said::REMOVE, to_dictations(DictationVerb::Remove)),
            (&said, said::COPY, to_dictations(DictationVerb::Copy)),
        ] {
            assert_eq!(sent(choose(&rows, was, id).unwrap(), now), asks);
        }

        // The other list's isn't it.
        assert_eq!(why(choose(&rows[1..], &copy, copies::COPY)), "That copy is gone.");
        assert_eq!(why(choose(&rows[..1], &said, said::REMOVE)), "That dictation is gone.");

        // It says something else now.
        let again = [a_text("2-1", "two"), a_dictation("2-1", "Two.")];
        for (was, ids) in [(&copy, vec![copies::COPY, copies::REMOVE, copies::SAVE]), (&said, vec![said::COPY, "dictation:copy-raw", "dictation:again", said::REMOVE])] {
            for id in ids {
                assert_eq!(why(choose(&again, was, id)), "That item has changed meanwhile, so nothing was done.", "{id}");
            }
        }
        // Which is all the same to these.
        for (was, id) in [(&copy, copies::PIN), (&said, said::KEEP), (&said, said::PLAY)] {
            assert!(choose(&again, was, id).is_ok(), "{id}");
        }

        // Copied again in another program, it's the same copy.
        let mut moved = a_copy("2-1", 9, "one");
        moved.content.origin = "Blender".into();
        assert!(choose(&[moved.into()], &copy, copies::REMOVE).is_ok());

        // It says the same, but can't have that done now.
        let working = [dictations::Entry { state: State::Working, ..dictation("2-1", 1, "One.") }.into()];
        assert_eq!(why(choose(&working, &said, said::REMOVE)), "\"Remove\" can't be done here.");
        assert_eq!(why(by_key(&r, Some(&said), &r.find(copies::COPY).unwrap().meta, now)), "\"Copy\" can't be done here.");
        assert!(asked().is_empty());
    }

    #[test]
    fn the_window_plays_names_and_filters() {
        let (cfg, r) = (Settings::default(), commands());
        let (copy, said) = (a_text("2-1", "one"), a_dictation("2-1", "One."));
        let (quiet, playing) = (now(&cfg), Now { cfg: &cfg, playing: Some(said.id()) });
        let key = |row: Option<&Row>, id: &str, now| by_key(&r, row, &r.find(id).unwrap().meta, now).unwrap().step(now).unwrap();
        assert!(matches!(key(None, copies::NEXT_TYPE, playing), Step::NextFilter));
        assert!(matches!(key(Some(&said), copies::NEXT_TYPE, playing), Step::NextFilter));
        assert!(matches!(key(Some(&copy), copies::SAVE, playing), Step::Name(e) if e.id == "2-1"));
        assert!(matches!(key(Some(&said), said::PLAY, playing), Step::Play(e) if e.id == "2-1"));
        let mut files = a_copy("2-1", 1, "");
        files.content.body = Body::Files(vec!["a.mp4".into(), "b.wav".into()]);
        assert!(matches!(key(Some(&files.into()), copies::CONVERT, playing), Step::Convert(f) if f == [PathBuf::from("a.mp4"), "b.wav".into()]));
        // It stops playing before the recording goes, and only then.
        for (row, id, now, stops) in [(&said, said::REMOVE, playing, true), (&said, said::REMOVE, quiet, false), (&copy, copies::REMOVE, playing, false), (&said, said::COPY, playing, false)] {
            assert!(matches!(key(Some(row), id, now), Step::Begin { silence, .. } if silence == stops), "{id}");
        }
        // "Stop" doesn't start it, nor "Play" stop it.
        let rows = [said.clone()];
        let (play, stop) = (shown(&said, said::PLAY, quiet), shown(&said, said::PLAY, playing));
        assert_eq!((play.label(), stop.label()), ("Play the recording", "Stop"));
        assert!(by_label(&r, &rows, &said, &play, quiet).is_ok() && by_label(&r, &rows, &said, &stop, playing).is_ok());
        for (offer, now) in [(&play, playing), (&stop, quiet)] {
            assert_eq!(by_label(&r, &rows, &said, offer, now).err().unwrap().text, "Playback has changed.");
        }
    }

    /// While the tray is slow to take one, what's asked of the other list waits.
    #[test]
    fn requests_to_both_lists_keep_their_order() {
        use std::sync::{mpsc, Mutex};
        let meta = |id| commands().find(id).unwrap().meta;
        let (go, wait) = mpsc::channel::<()>();
        let (sent, tray) = mpsc::channel();
        let (wait, first) = (Mutex::new(wait), sent.clone());
        let again = begin(&meta("dictation:again"), Arc::new(move || {
            wait.lock().unwrap().recv().unwrap();
            first.send("again").unwrap();
            Ok(After::Changed)
        }));
        let remove = begin(&meta(copies::REMOVE), Arc::new(move || {
            sent.send("remove").unwrap();
            Ok(After::Changed)
        }));
        assert_eq!(futures::executor::block_on(begin(&meta(copies::OPEN), Arc::new(|| Ok(After::Opened)))), Ok(After::Opened));
        assert!(tray.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        go.send(()).unwrap();
        assert_eq!(futures::executor::block_on(async { (again.await, remove.await) }), (Ok(After::Changed), Ok(After::Changed)));
        assert_eq!(tray.iter().collect::<Vec<_>>(), ["again", "remove"]);
    }

    // The keys, as drawer.ini has them.

    const CTRL: u32 = MOD_CONTROL;

    fn key(mods: u32, vk: u16) -> Hotkey {
        Hotkey { mods, vk: vk as u32 }
    }

    /// What a key does on this row, by these settings. A missing one's is what
    /// it says.
    fn does(s: &Settings, row: Option<&Row>, mods: u32, vk: u16) -> Option<String> {
        let (r, keys) = (commands(), s.window_bindings());
        let look = |place| r.pressed(&keys, place, key(mods, vk)).map(|c| c.map(|c| c.meta));
        pressed(row, look).map(|c| c.map_or_else(|e| e.text, |m| m.id.clone()))
    }

    /// The same on a copy, and on a dictation.
    fn on_both(s: &Settings, mods: u32, vk: u16) -> (Option<String>, Option<String>) {
        (does(s, Some(&a_text("1", "hi")), mods, vk), does(s, Some(&a_dictation("1", "Hi.")), mods, vk))
    }

    fn is(id: &str) -> Option<String> {
        Some(id.into())
    }

    #[test]
    fn a_key_goes_by_the_kind_of_row() {
        let s = read_with("", &commands());
        for (mods, vk, on_copy, on_dictation) in [
            (0, VK_RETURN, is("clipboard:copy"), is("dictation:copy")),
            (MOD_SHIFT, VK_RETURN, is("clipboard:copy-plain"), is("dictation:copy-raw")),
            (CTRL, VK_RETURN, is("clipboard:open"), None),
            (CTRL, VK_T, is("clipboard:read-image"), None),
            (CTRL, VK_P, is("clipboard:pin"), is("dictation:keep")),
            (0, VK_DELETE, is("clipboard:remove"), is("dictation:remove")),
            (CTRL, VK_S, is("clipboard:save"), None),
            (CTRL, VK_R, None, is("dictation:again")),
            (CTRL, VK_SPACE, None, is("dictation:play")),
            (CTRL, VK_K, None, None),
            (0, VK_TAB, is("clipboard:next-type"), is("clipboard:next-type")),
            (CTRL, VK_J, None, None),
        ] {
            assert_eq!(on_both(&s, mods, vk), (on_copy, on_dictation), "{mods} {vk}");
        }
        // With nothing selected, only what's for the window.
        assert_eq!((does(&s, None, 0, VK_TAB), does(&s, None, 0, VK_RETURN)), (is("clipboard:next-type"), None));
        assert_eq!((super::copy(&a_text("1", "hi")), super::copy(&a_dictation("1", "Hi."))), ("clipboard:copy", "dictation:copy"));
        // They came so.
        assert!(conflicts(&commands(), &s.clip_bindings, &s.dictation_bindings).is_empty());
    }

    #[test]
    fn what_the_user_removed_stays_removed_on_its_kind() {
        let r = commands();
        let mut s = read_with("", &r);
        for id in ["clipboard:pin", "clipboard:next-type", "dictation:remove", "dictation:keep"] {
            s.unbind(&r.find(id).unwrap().item());
        }
        for _ in 0..2 {
            s = read_with(&to_text(&s), &r);
            assert_eq!(on_both(&s, CTRL, VK_SPACE), (None, is("dictation:play")));
            assert_eq!(on_both(&s, 0, VK_DELETE), (is("clipboard:remove"), None));
            assert_eq!(on_both(&s, CTRL, VK_P), (None, None));
            assert_eq!((on_both(&s, 0, VK_TAB), does(&s, None, 0, VK_TAB)), ((None, None), None));
        }
    }

    #[test]
    fn the_same_keys_chosen_for_both_kinds_stay_and_are_told() {
        let r = commands();
        let item = |id: &str| r.find(id).unwrap().item();
        let mut s = read_with("", &r);
        // One the user chose for both, one that came so with one of them, and
        // one that takes the window's own on its kind.
        for (hotkey, id) in [(key(CTRL, VK_G), "clipboard:save"), (key(CTRL, VK_G), "dictation:again"), (key(CTRL, VK_E), "dictation:keep"), (key(0, VK_TAB), "dictation:play")] {
            assert_eq!(s.bind(hotkey, item(id)), Ok(vec![]), "{id}");
        }
        for _ in 0..2 {
            s = read_with(&to_text(&s), &r);
            assert_eq!(on_both(&s, CTRL, VK_G), (is("clipboard:save"), is("dictation:again")));
            assert_eq!(on_both(&s, CTRL, VK_E), (is("clipboard:copy-cleaned"), is("dictation:keep")));
            assert_eq!((on_both(&s, 0, VK_TAB), does(&s, None, 0, VK_TAB)), ((is("clipboard:next-type"), is("dictation:play")), is("clipboard:next-type")));
            let told = conflicts(&r, &s.clip_bindings, &s.dictation_bindings);
            let mut told: Vec<_> = told.iter().map(|(c, d)| (c.item.id.as_str(), d.item.id.as_str())).collect();
            told.sort();
            assert_eq!(told, [("clipboard:copy-cleaned", "dictation:keep"), ("clipboard:next-type", "dictation:play"), ("clipboard:save", "dictation:again")]);
        }
        // The same thing on both is no clash.
        for ids in [["clipboard:copy", "dictation:copy"], ["clipboard:pin", "dictation:keep"], ["clipboard:copy-plain", "dictation:copy-raw"], ["clipboard:remove", "dictation:remove"]] {
            let both = ids.map(|id| Binding { hotkey: key(CTRL, VK_J), item: item(id) });
            assert!(conflicts(&r, &both[..1], &both[1..]).is_empty(), "{ids:?}");
        }
    }

    /// Ctrl+P played a dictation once, and Ctrl+K kept it: a file from then has
    /// that written down, whether or not the user ever looked at it.
    #[test]
    fn the_old_keys_of_a_dictation_become_the_new_ones_once() {
        let r = commands();
        let (p, k, space, g) = (key(CTRL, VK_P), key(CTRL, VK_K), key(CTRL, VK_SPACE), key(CTRL, VK_G));
        let line = |h: Hotkey, id: &str| format!("dictation_shortcut={},{}\tdictation\tdictation:{id}\tX\n", h.mods, h.vk);
        let file = |keys: &[(Hotkey, &str)], more: &str| format!("shortcuts_saved=1\nshortcuts_known=dictation:keep\ndictation_shortcuts_saved=1\n{more}{}", keys.iter().map(|(h, id)| line(*h, id)).collect::<String>());
        let has = |s: &Settings| (s.shortcut_of(said::PLAY), s.shortcut_of(said::KEEP));
        let everywhere = |h: Hotkey| format!("shortcut={},{}\tapps\tx\tX\n", h.mods, h.vk);
        for (what, keys, more, then) in [
            ("as they came", vec![(p, "play"), (k, "keep")], String::new(), (Some(space), Some(p))),
            ("Keep changed", vec![(p, "play"), (g, "keep")], String::new(), (Some(space), Some(g))),
            ("Keep removed", vec![(p, "play")], String::new(), (Some(space), None)),
            ("Play changed", vec![(g, "play"), (k, "keep")], String::new(), (Some(g), Some(p))),
            ("Play removed", vec![(k, "keep")], String::new(), (None, Some(p))),
            ("both changed", vec![(k, "play"), (g, "keep")], String::new(), (Some(k), Some(g))),
            // The user gave the new keys to something else, which has them still.
            ("Ctrl+Space used", vec![(p, "play"), (k, "keep"), (space, "again")], String::new(), (None, Some(p))),
            ("Ctrl+Space used anywhere", vec![(p, "play"), (k, "keep")], everywhere(space), (None, Some(p))),
            ("Ctrl+P used", vec![(p, "again"), (k, "keep")], String::new(), (None, Some(k))),
            ("Ctrl+P used anywhere", vec![(k, "keep")], everywhere(p), (None, Some(k))),
        ] {
            let s = read_with(&file(&keys, &more), &r);
            assert_eq!(has(&s), then, "{what}");
            let others = |list: &[Binding]| list.iter().filter(|b| ![said::PLAY, said::KEEP].contains(&b.item.id.as_str())).map(|b| b.hotkey).collect::<Vec<_>>();
            assert_eq!(others(&s.dictation_bindings), keys.iter().filter(|(_, id)| *id == "again").map(|(h, _)| *h).collect::<Vec<_>>(), "{what}");
            // Saved, it stays so.
            assert_eq!(has(&read_with(&to_text(&s), &r)), then, "{what}");
        }
        // From before there was a Keep.
        let s = read_with(&file(&[(p, "play")], "").replace("shortcuts_known=dictation:keep\n", ""), &r);
        assert_eq!(has(&s), (Some(space), Some(p)));

        // What the user chooses from now on is a choice, also the old keys, in a
        // file that was there and in a new one. An older Drawer saving it
        // meanwhile doesn't change that.
        for start in [file(&[(p, "play"), (k, "keep")], ""), String::new()] {
            let mut s = read_with(&start, &r);
            s.bind(p, r.find(said::PLAY).unwrap().item()).unwrap();
            s.bind(k, r.find(said::KEEP).unwrap().item()).unwrap();
            let older = read_with(&to_text(&s), &Registry::default());
            for s in [read_with(&to_text(&s), &r), read_with(&to_text(&older), &r)] {
                assert_eq!(has(&s), (Some(p), Some(k)));
            }
        }
    }

    #[test]
    fn what_is_on_both_kinds_has_the_same_keys() {
        let r = commands();
        for (copy, said) in TWINS {
            let [a, b] = [copy, said].map(|id| r.find(id).unwrap().meta);
            assert!(a.default_key.is_some() && a.default_key == b.default_key, "{copy}");
            assert_eq!((twin(copy), twin(said)), (Some(said), Some(copy)));
        }
        assert_eq!((twin(copies::OPEN), twin(said::PLAY)), (None, None));
    }

    /// As from a Drawer that knew more, and from one that knew less.
    #[test]
    fn keys_of_missing_commands_stay_and_new_ones_take_none() {
        let r = commands();
        let old = "shortcuts_saved=1\nshortcuts_known=clipboard,clipboard:save,clipboard:copy-cleaned\nclipboard_shortcuts_saved=1\nclipboard_shortcut=2,71\tclipboard\tclipboard:gone\tGone one\n\
                   dictation_shortcuts_saved=1\ndictation_shortcut=2,71\tdictation\tdictation:again\tTranscribe again\n";
        let s = read_with(old, &r);
        let (on_copy, on_dictation) = on_both(&s, CTRL, VK_G);
        assert!(on_copy.unwrap().contains("Gone one"));
        assert_eq!(on_dictation, is("dictation:again"));
        // Keep is newer than this file: it gets its keys, unless they're taken.
        assert_eq!(on_both(&s, CTRL, VK_P), (None, is("dictation:keep")));
        let taken = read_with(&format!("{old}dictation_shortcut=2,80\tdictation\tdictation:remove\tRemove\n"), &r);
        assert_eq!((on_both(&taken, CTRL, VK_P).1, taken.shortcut_of(said::KEEP)), (is("dictation:remove"), None));
        let told = conflicts(&r, &s.clip_bindings, &s.dictation_bindings);
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].0.item.title.as_str(), told[0].1.item.id.as_str()), ("Gone one", "dictation:again"));
        assert_eq!(read_with(&to_text(&s), &r).window_bindings(), s.window_bindings());
    }
}
