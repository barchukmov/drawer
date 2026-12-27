//! Settings → Clipboard: the saved items, each a name and what it copies: a
//! text, or an image or files pasted or dropped where the text goes.
//! Everything typed here is saved as it is typed.

use super::rows::{chips, row, tool};
use super::search::{check_nick, name_input, problem_row, try_change};
use super::{cfg, commit, update};
use crate::bindings::move_to;
use crate::clipboard::store::{Copied, Entry, Kind};
use crate::clipboard::{capture, window::{lead, title}};
use crate::saved_texts::{self as texts, Kept, SavedText};
use crate::settings::Secret;
use crate::spotlight::bias::{self, Bias, Saved};
use gpui_kit::component::{
    h_flex,
    input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState},
    notification::Notification,
    setting::{SettingGroup, SettingItem},
    v_flex, ActiveTheme as _, WindowExt as _,
};
use gpui_kit::*;
use std::cell::RefCell;
use std::rc::Rc;

const TITLE: &str = "Saved items";
/// A text's box grows to this many lines, then scrolls.
const LINES: usize = 8;
/// The height of a text's box with one line.
const LINE: Pixels = px(38.);

fn failed(e: String, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(e), cx);
}

/// Where the pins and nicknames are: the file, or a test's.
trait List {
    fn load(&self) -> Result<Bias, String>;
    fn update(&self, f: &dyn Fn(&mut Bias)) -> Result<(), String>;
}

struct InFile;

impl List for InFile {
    fn load(&self) -> Result<Bias, String> {
        bias::load()
    }

    fn update(&self, f: &dyn Fn(&mut Bias)) -> Result<(), String> {
        bias::update(f)
    }
}

/// Renames (old name, new name) and removals (no new one) that the pins and
/// nicknames have yet to follow, oldest first. They know a saved item by its
/// name, so one step missed and they'd be nobody's: after a failed save, the
/// next try starts from the name they were left at.
#[derive(Default)]
struct Behind(Vec<(String, Option<String>)>);

impl Behind {
    fn catch_up(&mut self, list: &impl List) -> Result<(), String> {
        if self.0.is_empty() {
            return Ok(());
        }
        let b = list.load()?;
        if self.0.iter().any(|(old, _)| texts::is_in(&b, old)) {
            list.update(&|b| self.0.iter().for_each(|(old, to)| texts::follow(b, old, to.as_deref())))?;
        }
        self.0.clear();
        Ok(())
    }
}

/// Has `change` rename or remove the saved item `old`, and its pins and
/// nicknames follow. `change` returns the new name, if there is one, or None
/// if it failed. If they can't be read, they couldn't follow: that's an error,
/// and nothing changes. If only saving them fails, that's in the Ok, and they
/// follow later.
fn change_item(behind: &RefCell<Behind>, list: &impl List, old: &str, change: impl FnOnce() -> Option<Option<String>>) -> Result<Result<(), String>, String> {
    list.load()?;
    let Some(to) = change() else { return Ok(Ok(())) };
    let mut behind = behind.borrow_mut();
    behind.0.push((old.into(), to));
    Ok(behind.catch_up(list))
}

/// The bias's own error: it names no item, so it can be logged.
fn bias_failed(e: String, window: &mut Window, cx: &mut App) {
    crate::log!("search bias: {e}");
    failed(e, window, cx);
}

/// Which row is which. A row keeps its key when its text is renamed, and
/// the empty one keeps it when it becomes a saved one, so the box being typed
/// in stays the same box.
#[derive(Default)]
struct Keys {
    saved: Vec<(String, u64)>,
    draft: Option<u64>,
    last: u64,
    /// The row a nickname is being typed for.
    naming: Option<u64>,
}

impl Keys {
    fn new_key(&mut self) -> u64 {
        self.last += 1;
        self.last
    }

    fn of(&mut self, name: &str) -> u64 {
        if let Some((_, key)) = self.saved.iter().find(|(n, _)| n == name) {
            return *key;
        }
        let key = self.new_key();
        self.saved.push((name.into(), key));
        key
    }

    fn draft(&mut self) -> u64 {
        let key = self.draft.unwrap_or_else(|| self.new_key());
        self.draft = Some(key);
        key
    }

    /// The empty row is now this text's, and another takes its place.
    fn draft_saved(&mut self, name: &str) {
        let key = self.draft();
        self.saved.retain(|(n, _)| n != name);
        self.saved.push((name.into(), key));
        self.draft = None;
    }

    fn renamed(&mut self, old: &str, name: &str) {
        let key = self.of(old);
        self.saved.retain(|(n, k)| n != name && *k != key);
        self.saved.push((name.into(), key));
    }

    fn removed(&mut self, name: &str) {
        self.saved.retain(|(n, _)| n != name);
    }
}

thread_local! {
    static KEYS: RefCell<Keys> = RefCell::default();
    static BEHIND: RefCell<Behind> = RefCell::default();
    /// The empty row's name box.
    static DRAFT: RefCell<Option<WeakEntity<InputState>>> = const { RefCell::new(None) };
}

fn keys<R>(f: impl FnOnce(&mut Keys) -> R) -> R {
    KEYS.with_borrow_mut(f)
}

/// A row's two boxes, and the name its text is saved under (None: the empty
/// row, not saved yet).
#[derive(Clone)]
struct Boxes {
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    saved: Rc<RefCell<Option<String>>>,
    /// The name when its box got the focus, for Esc.
    before: Rc<RefCell<String>>,
}

impl Boxes {
    /// Saves what's typed as it's typed. A name that can't be (yet) is left
    /// for `left_name`.
    fn changed(&self, window: &mut Window, cx: &mut App) {
        let (typed, value) = (self.name.read(cx).value().to_string(), self.text.read(cx).value().replace("\r\n", "\n").trim().to_string());
        let saved = self.saved.borrow().clone();
        let list = &cfg(cx).saved_texts;
        let checked = texts::check_name(list, &typed, saved.as_deref());
        let Some(old) = saved else {
            let Ok(name) = checked else { return };
            if value.is_empty() {
                return;
            }
            let added = commit(cx, |s| {
                let name = texts::check_name(&s.saved_texts, &name, None)?;
                s.saved_texts.push(SavedText::plain(&name, &value));
                Ok(name)
            });
            if let Some(name) = added {
                self.now_saved(name);
            }
            return;
        };
        let Some(now) = list.iter().find(|t| t.name == old) else { return }; // just removed
        if now.whole().is_none() && now.text.0.trim() != value {
            // The formatting was of the text before.
            let was = commit(cx, |s| {
                let t = s.saved_texts.iter_mut().find(|t| t.name == old);
                Ok(t.and_then(|t| {
                    t.text = Secret(value);
                    t.copy.take()
                }))
            });
            texts::discard(was.flatten());
        }
        if checked.is_ok_and(|n| n != old) {
            // Refused: `left_name` says so, once and not at every letter.
            let _ = self.rename(&old, &typed, window, cx);
        }
    }

    /// An error if it can't be now, as its pins and nicknames can't be read.
    fn rename(&self, old: &str, typed: &str, window: &mut Window, cx: &mut App) -> Result<(), String> {
        let followed = BEHIND.with(|behind| {
            change_item(behind, &InFile, old, || {
                let name = commit(cx, |s| texts::rename(s, old, typed))?;
                keys(|k| k.renamed(old, &name));
                *self.saved.borrow_mut() = Some(name.clone());
                Some(Some(name))
            })
        })?;
        if let Err(e) = followed {
            bias_failed(e, window, cx);
        }
        Ok(())
    }

    /// The empty row is this one's now.
    fn now_saved(&self, name: String) {
        keys(|k| k.draft_saved(&name));
        *self.saved.borrow_mut() = Some(name);
    }

    /// Whether an image or files can go here: not over a text.
    fn takes(&self, cx: &App) -> bool {
        self.text.read(cx).value().trim().is_empty()
    }

    /// Saves an image or files here, once `read` has them: under the name
    /// typed, else one of their own, to type over.
    fn fill(&self, read: impl FnOnce() -> Option<Copied> + Send + 'static, window: &mut Window, cx: &mut App) {
        let this = self.clone();
        let kept = cx.background_spawn(async move {
            match read()? {
                Copied::Text { .. } => None,
                copied => Some(texts::keep_new(copied)),
            }
        });
        window
            .spawn(cx, async move |cx| {
                let kept = kept.await;
                let _ = cx.update(|window, cx| match kept {
                    Some(Ok((_, Some(copy)))) => this.filled(copy, window, cx),
                    Some(Err(e)) => failed(e, window, cx),
                    _ => {}
                });
            })
            .detach();
    }

    fn filled(&self, copy: Kept, window: &mut Window, cx: &mut App) {
        let typed = self.name.read(cx).value().to_string();
        let saved = self.saved.borrow().clone();
        let mut spare = Some(copy.clone());
        let done = if !self.takes(cx) {
            None // typed meanwhile
        } else if let Some(name) = &saved {
            commit(cx, |s| {
                let t = s.saved_texts.iter_mut().find(|t| t.name == *name).ok_or("That saved item is gone.")?;
                t.text = Secret::default();
                Ok((name.clone(), t.copy.replace(copy)))
            })
        } else {
            commit(cx, |s| {
                let list = &s.saved_texts;
                let name = texts::check_name(list, &typed, None).unwrap_or_else(|_| texts::free_name(list, &own_name(&copy.0)));
                s.saved_texts.push(SavedText { name: name.clone(), text: Secret::default(), copy: Some(copy) });
                Ok((name, None))
            })
        };
        if let Some((name, was)) = done {
            spare = was;
            if saved.is_none() {
                self.now_saved(name.clone());
                self.name.update(cx, |s, cx| {
                    s.set_value(name, window, cx);
                    s.focus(window, cx);
                    s.select_all(window, cx);
                });
            }
        }
        texts::discard(spare);
    }

    /// Done with the name: one that can't be is said, and goes back.
    fn left_name(&self, window: &mut Window, cx: &mut App) {
        // The last letter's rename may have left the pins behind.
        if let Err(e) = BEHIND.with(|b| b.borrow_mut().catch_up(&InFile)) {
            bias_failed(e, window, cx);
        }
        let typed = self.name.read(cx).value().to_string();
        let saved = self.saved.borrow().clone();
        if saved.as_ref().is_some_and(|s| *s == typed || !cfg(cx).saved_texts.iter().any(|t| t.name == *s)) || (saved.is_none() && typed.trim().is_empty()) {
            return; // nothing to say, or the row was removed
        }
        match (texts::check_name(&cfg(cx).saved_texts, &typed, saved.as_deref()), &saved) {
            (Err(e), _) => failed(e, window, cx),
            // It was refused while typing; the pins may be readable by now.
            (Ok(name), Some(old)) if name != *old => {
                if let Err(e) = self.rename(old, &typed, window, cx) {
                    bias_failed(e, window, cx);
                }
            }
            _ => {}
        }
        let saved = self.saved.borrow().clone();
        if let Some(saved) = saved {
            self.name.update(cx, |s, cx| s.set_value(saved, window, cx));
        }
    }
}

/// What to call an image or files until the user does.
fn own_name(e: &Entry) -> String {
    match e.kind {
        Kind::Image => "Image".into(),
        _ => title(e),
    }
}

/// What a paste brings, if it's an image or files rather than text.
fn pasted(item: &ClipboardItem) -> bool {
    let files = item.entries().iter().any(|e| matches!(e, ClipboardEntry::ExternalPaths(_)));
    files || item.text().is_none_or(|t| t.trim().is_empty())
}

fn boxes(key: u64, t: Option<&SavedText>, window: &mut Window, cx: &mut App) -> Boxes {
    let (name, text) = t.map(|t| (t.name.clone(), t.text.0.clone())).unwrap_or_default();
    let state = window.use_keyed_state(SharedString::from(format!("boxes-{key}")), cx, move |window, cx| {
        let saved = Rc::new(RefCell::new((!name.is_empty()).then(|| name.clone())));
        let b = Boxes {
            name: cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(name)),
            // Enter goes on; Shift+Enter is a new line, and Tab leaves.
            text: cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, LINES).submit_on_enter(true).indent_with_tab(false).placeholder("Text, image or files").default_value(text)),
            saved,
            before: Rc::default(),
        };
        let (on_name, on_text) = (b.clone(), b.clone());
        let subs = [
            window.subscribe(&b.name, cx, move |input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => on_name.changed(window, cx),
                InputEvent::Focus => *on_name.before.borrow_mut() = input.read(cx).value().to_string(),
                InputEvent::Blur => on_name.left_name(window, cx),
                InputEvent::PressEnter { .. } => on_name.text.update(cx, |s, cx| s.focus(window, cx)),
            }),
            window.subscribe(&b.text, cx, move |_, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => on_text.changed(window, cx),
                // On to the next one, or back for the name this one needs.
                InputEvent::PressEnter { shift: false, .. } => {
                    let next = on_text.saved.borrow().is_some().then(|| DRAFT.with_borrow(|d| d.as_ref().and_then(|d| d.upgrade()))).flatten();
                    next.unwrap_or_else(|| on_text.name.clone()).update(cx, |s, cx| s.focus(window, cx));
                }
                _ => {}
            }),
        ];
        (b, subs)
    });
    state.read(cx).0.clone()
}

/// An image, files or a long text, in place of the text's box.
fn shown(e: &Entry, cx: &App) -> Div {
    let picture = (e.kind == Kind::Image).then(|| crate::clipboard::store::file(&texts::dir(), &e.id, "view.png"));
    let theme = cx.theme();
    let content = match picture {
        Some(p) => h_flex().child(img(p).h(px(72.)).max_w(px(260.)).rounded(px(4.)).object_fit(ObjectFit::ScaleDown)),
        None => h_flex().gap_2().min_w_0().child(lead(e, &texts::dir(), cx)).child(div().flex_1().min_w_0().truncate().text_sm().child(title(e))),
    };
    content.w_full().p_1p5().border_1().border_color(theme.border).rounded(theme.radius)
}

/// The two boxes, side by side; `whole` is what's saved if it's no text to
/// edit.
fn drawn(b: &Boxes, whole: Option<&Entry>, cx: &App) -> [Div; 2] {
    let (esc, out) = (b.clone(), b.name.clone());
    let name = div()
        .w_48()
        .pt(px(3.)) // level with the text's first line
        .flex_shrink_0()
        .on_action(move |_: &Escape, window, cx| {
            let before = esc.before.borrow().clone();
            esc.name.update(cx, |s, cx| s.set_value(before, window, cx));
            esc.changed(window, cx);
            // It was the empty row's: a saved text can't go back to no name.
            if let Some(saved) = esc.saved.borrow().clone() {
                esc.name.update(cx, |s, cx| s.set_value(saved, window, cx));
            }
            window.blur(cx);
        })
        // A click elsewhere doesn't take the focus by itself.
        .on_mouse_down_out(move |_, window, cx| {
            if out.read(cx).focus_handle(cx).is_focused(window) {
                window.blur(cx);
            }
        })
        .child(Input::new(&b.name).aria_label("Name"));
    let (paste, over, drop) = (b.clone(), b.clone(), b.clone());
    let ring = cx.theme().ring;
    let text = div().flex_1().min_w_0().rounded(cx.theme().radius);
    let text = match whole {
        Some(e) => text.child(shown(e, cx)),
        None => text
            .child(Textarea::new(&b.text).aria_label("Text").on_paste(move |item, window, cx| {
                let takes = pasted(item) && paste.takes(cx);
                if takes {
                    paste.fill(|| capture::read(std::ptr::null_mut()), window, cx);
                }
                takes
            }))
            .can_drop(move |drag, _, cx| drag.is::<ExternalPaths>() && over.takes(cx))
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.border_1().border_color(ring))
            .on_drop(move |paths: &ExternalPaths, window, cx| {
                let files = paths.paths().iter().map(|p| p.to_string_lossy().into_owned()).collect();
                drop.fill(move || Some(Copied::Files(files)), window, cx);
            }),
    };
    [name, text]
}

/// The text's other names: nicknames, the same ones Settings → Search lists.
fn other_names(key: u64, t: &SavedText, nicks: Vec<String>, window: &mut Window, cx: &mut App) -> Option<Div> {
    let naming = keys(|k| k.naming == Some(key));
    if nicks.is_empty() && !naming {
        return None;
    }
    let chips = chips(nicks, "Remove nickname", |nick, w, cx| {
        try_change(w, cx, |b| Ok(b.remove_nick(nick)));
    }, cx);
    let item = Saved { source: texts::SOURCE.into(), id: texts::item_id(&t.name), title: t.name.clone() };
    let done = move |window: &mut Window| {
        keys(|k| k.naming = None);
        window.refresh();
    };
    let input = naming.then(|| {
        name_input(
            "Nickname",
            format!("text-nick-{key}"),
            "",
            true,
            Box::new(move |typed, enter, _, window, cx| {
                // Saving removes the box, and it loses the focus then too.
                if keys(|k| k.naming != Some(key)) {
                    return;
                }
                let dropped = !enter && typed.trim().is_empty();
                if dropped || try_change(window, cx, |b| check_nick(b, &typed, None).and_then(|nick| b.set_nick(&nick, item.clone()))) {
                    done(window);
                }
            }),
            move |_, window, _| done(window),
            window,
            cx,
        )
    });
    Some(h_flex().flex_wrap().gap_2().items_center().children(chips).children(input))
}

fn add_nick(key: u64, window: &mut Window) {
    keys(|k| k.naming = Some(key));
    window.refresh();
}

fn text_row(i: usize, t: &SavedText, bias: &Bias) -> SettingItem {
    let t = t.clone();
    let key = keys(|k| k.of(&t.name));
    let nicks: Vec<String> = bias.nicks_of(&texts::item_id(&t.name)).map(String::from).collect();
    let keywords: Vec<String> = [TITLE.to_string(), t.name.clone()].into_iter().chain(nicks.clone()).collect();
    SettingItem::render(move |_, window, cx| {
        let b = boxes(key, Some(&t), window, cx);
        let more = tool("add-nick", "tag", "Add nickname").on_click(move |_, window, _| {
            add_nick(key, window);
        });
        let gone = t.name.clone();
        let remove = tool("remove", "x", "Remove").on_click(move |_, window, cx| {
            let removed = BEHIND.with(|behind| {
                change_item(behind, &InFile, &gone, || {
                    let copy = commit(cx, |s| Ok(texts::remove(s, &gone)))?;
                    texts::discard(copy);
                    keys(|k| k.removed(&gone));
                    Some(None)
                })
            });
            if let Err(e) = removed.and_then(|followed| followed) {
                bias_failed(e, window, cx);
            }
        });
        let line = h_flex().w_full().gap_2().items_start().children(drawn(&b, t.whole(), cx)).child(h_flex().h(LINE).gap_2().child(more).child(remove));
        let content = v_flex().flex_1().min_w_0().gap_2().child(line).children(other_names(key, &t, nicks.clone(), window, cx));
        row(TITLE, Some(i), &t.name, |from, to, _, cx| update(cx, |s| move_to(&mut s.saved_texts, from, to)), content, cx)
    })
    .id(SharedString::from(format!("text-{key}")))
    .keywords(keywords)
}

/// The empty row at the end. Once it has a name and a text it's saved, and
/// another comes below it.
fn draft_row() -> SettingItem {
    let key = keys(Keys::draft);
    SettingItem::render(move |_, window, cx| {
        let b = boxes(key, None, window, cx);
        DRAFT.set(Some(b.name.downgrade()));
        #[cfg(test)]
        DRAWN.set(Some(b.clone()));
        // The space of the rows' two buttons.
        let line = h_flex().flex_1().min_w_0().gap_2().items_start().children(drawn(&b, None, cx)).children([div().size_6().flex_shrink_0(), div().size_6().flex_shrink_0()]);
        row(TITLE, None, "", |_, _, _, _| {}, line, cx)
    })
    .id(SharedString::from(format!("text-{key}")))
    .keywords([TITLE, "Add text", "image", "files", "snippet", "copy"])
}

pub fn group(cx: &App) -> SettingGroup {
    let bias = bias::current();
    let rows = cfg(cx).saved_texts.iter().enumerate().map(|(i, t)| text_row(i, t, &bias));
    SettingGroup::new().title(TITLE).items(problem_row(TITLE)).items(rows).item(draft_row())
}

#[cfg(test)]
thread_local! {
    static DRAWN: RefCell<Option<Boxes>> = const { RefCell::new(None) };
}

/// For the window test: pastes into the empty row, as Ctrl+V does.
#[cfg(test)]
pub(super) fn fill_draft(copied: Copied, window: &mut Window, cx: &mut App) {
    DRAWN.with_borrow(|b| b.clone()).unwrap().fill(move || Some(copied), window, cx);
}

/// For the window test: the empty row's name box, and a text's tag button.
#[cfg(test)]
pub(super) fn focus_draft(window: &mut Window, cx: &mut App) {
    let name = DRAFT.with_borrow(|d| d.as_ref().and_then(|d| d.upgrade())).unwrap();
    name.update(cx, |s, cx| s.focus(window, cx));
}

#[cfg(test)]
pub(super) fn press_add_nick(name: &str, window: &mut Window) {
    add_nick(keys(|k| k.of(name)), window);
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{change_item, Behind, Keys, List};
    use crate::saved_texts::{self as texts, SavedText};
    use crate::settings::Settings;
    use crate::spotlight::bias::{Bias, Saved};
    use std::cell::{Cell, RefCell};

    /// Pins and nicknames whose file can be out of reach, or read-only.
    #[derive(Default)]
    struct Flaky {
        bias: RefCell<Bias>,
        unreadable: Cell<bool>,
        unsaved: Cell<bool>,
        saves: Cell<u32>,
    }

    impl List for Flaky {
        fn load(&self) -> Result<Bias, String> {
            if self.unreadable.get() { Err("unreadable".into()) } else { Ok(self.bias.borrow().clone()) }
        }

        fn update(&self, f: &dyn Fn(&mut Bias)) -> Result<(), String> {
            if self.unreadable.get() || self.unsaved.get() {
                return Err("not saved".into());
            }
            self.saves.set(self.saves.get() + 1);
            f(&mut self.bias.borrow_mut());
            Ok(())
        }
    }

    /// The items `m` and `other`; `m` has a pin and a nickname.
    struct World {
        settings: Settings,
        list: Flaky,
        behind: RefCell<Behind>,
    }

    impl World {
        fn new() -> World {
            let saved_texts = vec![SavedText::plain("m", "x"), SavedText::plain("other", "y")];
            let list = Flaky::default();
            list.bias.borrow_mut().set_pinned(item("m"), true);
            list.bias.borrow_mut().set_nick("n", item("m")).unwrap();
            World { settings: Settings { saved_texts, ..Settings::default() }, list, behind: RefCell::default() }
        }

        fn rename(&mut self, old: &str, to: &str) -> Result<Result<(), String>, String> {
            change_item(&self.behind, &self.list, old, || texts::rename(&mut self.settings, old, to).ok().map(Some))
        }

        fn remove(&mut self, name: &str) -> Result<Result<(), String>, String> {
            change_item(&self.behind, &self.list, name, || {
                texts::remove(&mut self.settings, name);
                Some(None)
            })
        }

        fn names(&self) -> Vec<&str> {
            self.settings.saved_texts.iter().map(|t| t.name.as_str()).collect()
        }

        /// The item the pin and the nickname are both on.
        fn pinned(&self) -> Option<String> {
            let b = self.list.bias.borrow();
            assert_eq!(b.pinned.first(), b.nicks.first().map(|n| &n.item));
            b.pinned.first().map(|s| s.title.clone())
        }
    }

    fn item(name: &str) -> Saved {
        Saved { source: texts::SOURCE.into(), id: texts::item_id(name), title: name.into() }
    }

    #[test]
    fn nothing_is_renamed_or_removed_while_the_pins_cannot_be_read() {
        let mut w = World::new();
        w.list.unreadable.set(true);
        assert!(w.rename("m", "ma").is_err() && w.remove("m").is_err());
        assert_eq!((w.names(), w.pinned().as_deref()), (vec!["m", "other"], Some("m")));
        assert!(w.behind.borrow().0.is_empty());
        // The next letter starts from the name it still has.
        w.list.unreadable.set(false);
        assert_eq!(w.rename("m", "mai"), Ok(Ok(())));
        assert_eq!((w.names(), w.pinned().as_deref()), (vec!["mai", "other"], Some("mai")));
    }

    #[test]
    fn pins_left_behind_follow_at_the_next_try() {
        let mut w = World::new();
        w.list.unsaved.set(true);
        assert!(w.rename("m", "ma").unwrap().is_err() && w.rename("ma", "mai").unwrap().is_err());
        assert_eq!((w.names(), w.pinned().as_deref()), (vec!["mai", "other"], Some("m")));
        w.list.unsaved.set(false);
        assert_eq!(w.rename("mai", "mail"), Ok(Ok(())));
        assert_eq!(w.pinned().as_deref(), Some("mail"));

        // Without another letter: when the box is left. Another item took the
        // name meanwhile, and doesn't get the pin.
        w.list.unsaved.set(true);
        assert!(w.rename("mail", "post").unwrap().is_err() && w.rename("other", "mail").unwrap().is_err());
        assert!(w.behind.borrow_mut().catch_up(&w.list).is_err());
        w.list.unsaved.set(false);
        assert_eq!(w.behind.borrow_mut().catch_up(&w.list), Ok(()));
        assert_eq!(w.pinned().as_deref(), Some("post"));
        assert!(w.behind.borrow().0.is_empty());

        // Removed under a name the pins never had.
        w.list.unsaved.set(true);
        assert!(w.rename("post", "gone").unwrap().is_err());
        w.list.unsaved.set(false);
        assert_eq!(w.remove("gone"), Ok(Ok(())));
        assert_eq!((w.names(), w.pinned()), (vec!["mail"], None));
    }

    #[test]
    fn a_failed_or_unpinned_rename_leaves_the_pins_alone() {
        let mut w = World::new();
        assert_eq!(w.rename("m", "other"), Ok(Ok(()))); // taken, so not renamed
        assert_eq!(w.rename("other", "else"), Ok(Ok(())));
        assert_eq!((w.names(), w.pinned().as_deref(), w.list.saves.get()), (vec!["m", "else"], Some("m"), 0));
        assert!(w.behind.borrow().0.is_empty());
    }

    #[test]
    fn a_row_keeps_its_key() {
        let mut k = Keys::default();
        let (notes, draft) = (k.of("notes"), k.draft());
        assert_eq!((k.of("notes"), k.draft()), (notes, draft));
        // the row typed in becomes the saved one, and a new empty one comes
        k.draft_saved("m");
        assert_eq!(k.of("m"), draft);
        k.renamed("m", "mail");
        assert_eq!(k.of("mail"), draft);
        assert!(![notes, draft].contains(&k.draft()));
        // the name is free again: another text with it is another row
        assert!(![notes, draft].contains(&k.of("m")));
        k.removed("notes");
        assert_ne!(k.of("notes"), notes);
    }
}
