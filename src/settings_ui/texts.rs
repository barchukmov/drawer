//! Settings → Clipboard: the saved items, each a name and what it copies: a
//! text, or an image or files pasted or dropped where the text goes.
//! Everything typed here is saved as it is typed.

use super::rows::{chips, row, tool};
use super::search::{name_input, problem_row, remove_nick, save_nick};
use super::{cfg, commit, update};
use crate::bindings::move_to;
use crate::clipboard::{capture, store::Copied, window::lead};
use crate::core::content::{Body, Content};
use crate::saved_texts::{self as texts, Kept, SavedText};
use crate::settings::Secret;
use crate::spotlight::bias::{self, Bias};
use crate::spotlight::names::NameBox;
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
    window.push_notification(Notification::error(crate::base::redact::text(&e)), cx);
}

/// Where the pins and nicknames are: the file, or a test's.
trait List {
    fn load(&self) -> Result<Bias, String>;
    fn update(&self, f: &mut dyn FnMut(&mut Bias)) -> Result<(), String>;
}

struct InFile;

impl List for InFile {
    fn load(&self) -> Result<Bias, String> {
        bias::load()
    }

    fn update(&self, f: &mut dyn FnMut(&mut Bias)) -> Result<(), String> {
        bias::update(f)
    }
}

/// Has `change` rename the saved item `old` to `to`, or remove it (None), and
/// its pins and nicknames with it. They know it by its name: left behind,
/// they'd be nobody's, or the next item's of that name. So they go first, and
/// if they can't be read or saved, that's an error and nothing changes. `change`
/// says whether the settings were saved; if not, the pins go back.
fn change_item(list: &impl List, old: &str, to: Option<&str>, change: impl FnOnce() -> bool) -> Result<(), String> {
    let (id, item) = (texts::item_id(old), to.map(texts::item));
    if !list.load()?.refers_to(&id) {
        change();
        return Ok(());
    }
    let mut was = None;
    list.update(&mut |b| {
        let before = b.clone();
        b.follow(&id, item.as_ref());
        was = Some((before, b.clone()));
    })?;
    let Some((before, after)) = was.filter(|_| !change()) else { return Ok(()) };
    list.update(&mut |b| put_back(b, &before, &after, old, to)).map_err(|e| format!("Its pins and nicknames could not be put back. {e}"))
}

/// Undoes what [`change_item`] did to the list, and nothing else that was done
/// to it since.
fn put_back(b: &mut Bias, before: &Bias, after: &Bias, old: &str, to: Option<&str>) {
    if b == after {
        *b = before.clone();
    } else if let Some(name) = to {
        b.follow(&texts::item_id(name), Some(&texts::item(old)));
    } else {
        let id = texts::item_id(old);
        b.pinned.extend(before.pinned.iter().filter(|s| s.id == id).cloned());
        b.buried_items.extend(before.buried_items.iter().filter(|s| s.id == id).cloned());
        b.nicks.extend(before.nicks.iter().filter(|n| n.item.id == id).cloned());
    }
}

/// The item stays as it was, as its pins and nicknames couldn't follow.
/// `what`: not done.
fn refused(what: &str, e: String, window: &mut Window, cx: &mut App) {
    crate::log!("a saved item was not {what}: its pins could not be saved");
    failed(format!("Not {what}. {e}"), window, cx);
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

    /// The box for a new nickname of the item in this row, by the name it has
    /// now: it may have been renamed since the box opened. None: it's gone.
    fn name_box(&self, key: u64) -> Option<NameBox> {
        self.saved.iter().find(|(_, k)| *k == key).map(|(name, _)| NameBox::new(texts::item(name), None))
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
    fn changed(&self, cx: &mut App) {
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
        if let Some(name) = checked.ok().filter(|n| *n != old) {
            // Refused: `left_name` says so, once and not at every letter.
            let _ = self.rename(&old, &name, cx);
        }
    }

    /// `name` is a checked one. An error if the old name stays because the pins
    /// and nicknames couldn't follow.
    fn rename(&self, old: &str, name: &str, cx: &mut App) -> Result<(), String> {
        change_item(&InFile, old, Some(name), || {
            let Some(name) = commit(cx, |s| texts::rename(s, old, name)) else { return false };
            keys(|k| k.renamed(old, &name));
            super::search::item_changed(&texts::item_id(old), Some(texts::item(&name)), cx);
            *self.saved.borrow_mut() = Some(name);
            true
        })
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
                let name = texts::check_name(list, &typed, None).unwrap_or_else(|_| texts::free_name(list, &own_name(&copy.0.content)));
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
        let typed = self.name.read(cx).value().to_string();
        let saved = self.saved.borrow().clone();
        if saved.as_ref().is_some_and(|s| *s == typed || !cfg(cx).saved_texts.iter().any(|t| t.name == *s)) || (saved.is_none() && typed.trim().is_empty()) {
            return; // nothing to say, or the row was removed
        }
        match (texts::check_name(&cfg(cx).saved_texts, &typed, saved.as_deref()), &saved) {
            (Err(e), _) => failed(e, window, cx),
            // It was refused while typing; the pins may follow by now.
            (Ok(name), Some(old)) if name != *old => {
                if let Err(e) = self.rename(old, &name, cx) {
                    refused("renamed", e, window, cx);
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
fn own_name(c: &Content) -> String {
    match c.body {
        Body::Image(_) => "Image".into(),
        _ => c.title(),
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
                InputEvent::Change => on_name.changed(cx),
                InputEvent::Focus => *on_name.before.borrow_mut() = input.read(cx).value().to_string(),
                InputEvent::Blur => on_name.left_name(window, cx),
                InputEvent::PressEnter { .. } => on_name.text.update(cx, |s, cx| s.focus(window, cx)),
            }),
            window.subscribe(&b.text, cx, move |_, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => on_text.changed(cx),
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
fn shown(c: &Content, cx: &App) -> Div {
    let theme = cx.theme();
    let content = match &c.body {
        Body::Image(i) => h_flex().child(img(i.view()).h(px(72.)).max_w(px(260.)).rounded(px(4.)).object_fit(ObjectFit::ScaleDown)),
        _ => h_flex().gap_2().min_w_0().child(lead(c, cx)).child(div().flex_1().min_w_0().truncate().text_sm().child(c.title())),
    };
    content.w_full().p_1p5().border_1().border_color(theme.border).rounded(theme.radius)
}

/// The two boxes, side by side; `whole` is what's saved if it's no text to
/// edit.
fn drawn(b: &Boxes, whole: Option<&Content>, cx: &App) -> [Div; 2] {
    let (esc, out) = (b.clone(), b.name.clone());
    let name = div()
        .w_48()
        .pt(px(3.)) // level with the text's first line
        .flex_shrink_0()
        .on_action(move |_: &Escape, window, cx| {
            let before = esc.before.borrow().clone();
            let named = !before.trim().is_empty();
            esc.name.update(cx, |s, cx| s.set_value(before, window, cx));
            esc.changed(cx);
            if named {
                esc.left_name(window, cx); // says so if it can't go back
            }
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
        Some(c) => text.child(shown(c, cx)),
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
    let item = texts::item(&t.name);
    let chips = chips(nicks, "Remove nickname", move |nick, w, cx| remove_nick(&item, nick, w, cx), cx);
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
            Box::new(move |typed, _, window, cx| {
                // Saving removes the box, and it loses the focus then too.
                if keys(|k| k.naming != Some(key)) {
                    return;
                }
                if keys(|k| k.name_box(key)).is_none_or(|mut name| save_nick(&mut name, &typed, window, cx)) {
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
            let removed = change_item(&InFile, &gone, None, || {
                let Some(copy) = commit(cx, |s| Ok(texts::remove(s, &gone))) else { return false };
                texts::discard(copy);
                keys(|k| k.removed(&gone));
                super::search::item_changed(&texts::item_id(&gone), None, cx);
                true
            });
            if let Err(e) = removed {
                refused("removed", e, window, cx);
            }
        });
        let line = h_flex().w_full().gap_2().items_start().children(drawn(&b, t.whole().map(|e| &e.content), cx)).child(h_flex().h(LINE).gap_2().child(more).child(remove));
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
    use super::{change_item, Keys, List};
    use crate::saved_texts::{self as texts, item, SavedText};
    use crate::settings::Settings;
    use crate::spotlight::bias::Bias;
    use crate::spotlight::names::tests::World as Nicknames;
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

        fn update(&self, f: &mut dyn FnMut(&mut Bias)) -> Result<(), String> {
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
        /// Called where the settings are saved, which then fails.
        read_only: Option<fn(&Flaky)>,
    }

    impl World {
        fn new() -> World {
            let saved_texts = vec![SavedText::plain("m", "x"), SavedText::plain("other", "y")];
            let list = Flaky::default();
            list.bias.borrow_mut().set_pinned(item("m"), true);
            crate::spotlight::names::add_in(&mut list.bias.borrow_mut(), &item("m"), "n").unwrap();
            World { settings: Settings { saved_texts, ..Settings::default() }, list, read_only: None }
        }

        fn rename(&mut self, old: &str, to: &str) -> Result<(), String> {
            self.change(old, Some(to), |s| texts::rename(s, old, to).is_ok())
        }

        fn remove(&mut self, name: &str) -> Result<(), String> {
            self.change(name, None, |s| {
                texts::remove(s, name);
                true
            })
        }

        fn change(&mut self, old: &str, to: Option<&str>, f: impl FnOnce(&mut Settings) -> bool) -> Result<(), String> {
            let (settings, list, read_only) = (&mut self.settings, &self.list, self.read_only);
            change_item(list, old, to, || match read_only {
                Some(meanwhile) => {
                    meanwhile(list);
                    false
                }
                None => f(settings),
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

    #[test]
    fn nothing_is_renamed_or_removed_while_the_pins_cannot_follow() {
        let breaks: [fn(&Flaky) -> &Cell<bool>; 2] = [|l| &l.unreadable, |l| &l.unsaved];
        for broken in breaks {
            let mut w = World::new();
            broken(&w.list).set(true);
            assert!(w.rename("m", "ma").is_err() && w.remove("m").is_err());
            assert_eq!((w.names(), w.pinned().as_deref()), (vec!["m", "other"], Some("m")));
            // The next letter starts from the name it still has.
            broken(&w.list).set(false);
            assert_eq!(w.rename("m", "mai"), Ok(()));
            assert_eq!((w.names(), w.pinned().as_deref()), (vec!["mai", "other"], Some("mai")));
            // A new item of the old name gets nothing.
            assert_eq!(w.rename("other", "m"), Ok(()));
            assert_eq!(w.pinned().as_deref(), Some("mai"));
            assert_eq!(w.remove("mai"), Ok(()));
            assert_eq!((w.names(), w.pinned()), (vec!["m"], None));
        }
    }

    #[test]
    fn the_pins_go_back_if_the_settings_are_not_saved() {
        let mut w = World::new();
        let before = w.list.bias.borrow().clone();
        w.read_only = Some(|_| {});
        assert_eq!((w.rename("m", "ma"), w.remove("m")), (Ok(()), Ok(())));
        assert_eq!((w.names(), &*w.list.bias.borrow()), (vec!["m", "other"], &before));

        // With what the search bar did meanwhile.
        w.read_only = Some(|l| l.bias.borrow_mut().set_pinned(item("new"), true));
        let mut both = before.clone();
        both.set_pinned(item("new"), true);
        assert_eq!(w.rename("m", "ma"), Ok(()));
        assert_eq!(*w.list.bias.borrow(), both);
        w.read_only = Some(|l| l.bias.borrow_mut().set_pinned(item("new"), false));
        assert_eq!(w.remove("m"), Ok(()));
        assert_eq!(*w.list.bias.borrow(), before);

        // If they can't, the user hears of it.
        w.read_only = Some(|l| l.unsaved.set(true));
        assert!(w.rename("m", "ma").is_err());
        assert_eq!(w.names(), ["m", "other"]);
    }

    #[test]
    fn an_unpinned_one_needs_no_save() {
        let mut w = World::new();
        w.list.unsaved.set(true);
        assert_eq!(w.rename("other", "else"), Ok(()));
        assert_eq!((w.names(), w.pinned().as_deref(), w.list.saves.get()), (vec!["m", "else"], Some("m"), 0));
        w.list.unsaved.set(false);
        assert_eq!(w.rename("m", "else"), Ok(())); // taken meanwhile, so not renamed
        assert_eq!((w.names(), w.pinned().as_deref()), (vec!["m", "else"], Some("m")));
    }

    #[test]
    fn an_items_nicknames_keep_the_rules() {
        let mut k = Keys::default();
        let key = k.of("notes");
        Nicknames::new("settings-saved", item("notes")).check_adds(|| k.name_box(key).unwrap());
        // Renamed while the box is open, or removed.
        k.renamed("notes", "ideas");
        assert_eq!(k.name_box(key).unwrap().item(), &item("ideas"));
        k.removed("ideas");
        assert!(k.name_box(key).is_none());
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
