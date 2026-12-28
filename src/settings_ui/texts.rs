//! Settings → Clipboard: the saved items, each a name and what it copies: a
//! text, or an image or files pasted or dropped where the text goes.
//! Everything typed here is saved as it is typed.

use super::rows::{chips, row, tool};
use super::search::{lists, name_input, problem_row, remove_nick, Typing};
use crate::base::gate;
use crate::clipboard::{capture, store::Copied};
use crate::core::content::{Body, Content};
use crate::features::saved::{self, Asked, Listed, Row, Stands};
use crate::saved_texts::store::check;
use crate::saved_texts::{Now, SavedId, SavedItem};
use crate::spotlight::bias::Bias;
use crate::spotlight::names::NameBox;
use crate::ui::history::copies::lead;
use gpui_kit::component::{
    h_flex,
    input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState},
    notification::Notification,
    setting::{SettingGroup, SettingItem},
    v_flex, ActiveTheme as _, WindowExt as _,
};
use gpui_kit::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const TITLE: &str = "Saved items";
/// A text's box grows to this many lines, then scrolls.
const LINES: usize = 8;
/// The height of a text's box with one line.
const LINE: Pixels = px(38.);

fn failed(e: String, window: &mut Window, cx: &mut App) {
    window.push_notification(Notification::error(crate::base::redact::text(&e)), cx);
}

/// The items as the page shows them.
#[derive(Default)]
struct Shown {
    now: Now,
    /// Since which change ([`Listed`]).
    turn: u64,
    /// Why they can't be read. What's in `now` is from before.
    unread: Option<String>,
    /// Whether that's all of them: they were read, and are moved.
    known: bool,
    /// Why a change wasn't made. With the row, if it's one that has to be made
    /// again there: that stays until it is. What's typed and not saved is in
    /// [`saved::unsaved`].
    unmade: Vec<(Option<u64>, String)>,
}
impl Global for Shown {}

fn shown(cx: &App) -> &Shown {
    cx.global::<Shown>()
}

pub(super) fn init(cx: &mut App) {
    cx.set_global(Shown::default());
    saved::settle();
    load(cx);
}

pub(super) fn closed(cx: &mut App) {
    // What can't be saved now either is kept, and shown when it's opened again.
    again(cx);
    cx.remove_global::<Shown>();
    GO_ON.set(None);
}

/// What's wrong with them, for the top of the window.
pub(super) fn problems(cx: &App) -> Vec<String> {
    let s = shown(cx);
    s.unread.iter().cloned().chain(s.unmade.iter().map(|(_, e)| format!("Change not saved. {e}"))).chain(saved::unsaved()).collect()
}

/// The items to show, which may be of an older build while they can't be moved.
pub(super) fn now(cx: &App) -> &Now {
    &shown(cx).now
}

/// The items, if it's known which there are now: only then is one that's not
/// among them gone.
pub(super) fn known(cx: &App) -> Option<&Now> {
    let s = shown(cx);
    (s.known && s.unread.is_none()).then_some(&s.now)
}

/// Reads them again: another start of Drawer may have moved them by now. Then
/// what couldn't be saved may work too.
pub(super) fn load(cx: &mut App) {
    again(cx);
    let look = cx.background_spawn(async { (saved::look(), gate::closed().is_none()) });
    cx.spawn(async move |cx| {
        let ((now, turn), known) = look.await;
        cx.update(|cx| {
            if !cx.has_global::<Shown>() || shown(cx).turn > turn {
                return; // closed, or changed since
            }
            let s = cx.global_mut::<Shown>();
            match now {
                Ok(now) => (s.now, s.turn, s.unread, s.known) = (now, turn, None, known),
                Err(e) => s.unread = Some(e),
            }
            super::retitle(cx);
        });
    })
    .detach();
}

/// After a change, by any of this process's windows.
pub(super) fn changed(listed: Option<Listed>, problem: Option<String>, cx: &mut App) {
    let works = listed.is_some() && problem.is_none();
    heard(None, listed, problem, cx);
    if works {
        again(cx);
    }
}

/// Shows how a change went. `key`: the row it was made in, for [`Shown::unmade`].
fn heard(key: Option<u64>, listed: Option<Listed>, problem: Option<String>, cx: &mut App) {
    if cx.has_global::<Shown>() {
        let s = cx.global_mut::<Shown>();
        // Another row's stays: what it's about still isn't saved.
        s.unmade.retain(|(of, _)| of.is_some() && *of != key);
        s.unmade.extend(problem.map(|e| (key, e)));
        if let Some(new) = listed.filter(|l| l.turn > s.turn) {
            (s.now, s.turn, s.unread, s.known) = (Now::listed(new.items), new.turn, None, true);
        }
        super::retitle(cx);
    }
    saved::settle(); // the page has them now
}

/// Tries again to save what couldn't be, in rows that may not be shown any more.
fn again(cx: &mut App) {
    for asked in saved::again() {
        let key = asked.row().key();
        let done = cx.background_spawn(async move { asked.wait() });
        cx.spawn(async move |cx| {
            let (result, listed) = done.await;
            cx.update(|cx| {
                let item = result.ok().flatten().and_then(|now| now.item.map(|(id, _)| (id, now.bad_name)));
                let bad_name = item.and_then(|(id, bad_name)| {
                    keys(|k| k.is_now(key, &id));
                    bad_name
                });
                heard(Some(key), listed, bad_name, cx);
            });
        })
        .detach();
    }
}

/// After what was asked for before, which `wait` waits for. `then` hears what
/// became of it before the page shows it. An error of None is told elsewhere.
fn after<T: Send + 'static>(
    key: Option<u64>,
    wait: impl FnOnce() -> (Result<T, Option<String>>, Option<Listed>) + Send + 'static,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(T, &mut Window, &mut App) + 'static,
) {
    let done = cx.background_spawn(async move { wait() });
    window
        .spawn(cx, async move |cx| {
            let (result, listed) = done.await;
            let _ = cx.update(|window, cx| {
                let works = result.is_ok();
                let problem = match result {
                    Ok(value) => {
                        then(value, window, cx);
                        None
                    }
                    Err(e) => e,
                };
                heard(key, listed, problem, cx);
                if works {
                    again(cx);
                }
            });
        })
        .detach();
}

/// A change, for [`heard`] with this key.
fn change<T: Send + 'static>(key: Option<u64>, asked: Asked<T>, window: &mut Window, cx: &mut App, then: impl FnOnce(T, &mut Window, &mut App) + 'static) {
    let wait = move || {
        let (result, listed) = asked.wait();
        (result.map_err(Some), listed)
    };
    after(key, wait, window, cx, then);
}

/// Which row is which. The empty one keeps its key when it becomes a saved one,
/// so the box being typed in stays the same box.
#[derive(Default)]
struct Keys {
    saved: Vec<(SavedId, u64)>,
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

    fn of(&mut self, id: &SavedId) -> u64 {
        if let Some((_, key)) = self.saved.iter().find(|(x, _)| x == id) {
            return *key;
        }
        let key = self.new_key();
        self.saved.push((id.clone(), key));
        key
    }

    fn draft(&mut self) -> u64 {
        let key = self.draft.unwrap_or_else(|| self.new_key());
        self.draft = Some(key);
        key
    }

    /// Whether it's the empty row, not known to be saved yet.
    fn is_draft(&self, key: u64) -> bool {
        self.draft == Some(key)
    }

    /// The row is this item's. If it was the empty one, another takes its place.
    fn is_now(&mut self, key: u64, id: &SavedId) {
        self.saved.retain(|(x, _)| x != id);
        self.saved.push((id.clone(), key));
        if self.draft == Some(key) {
            self.draft = None;
        }
    }
}

thread_local! {
    static KEYS: RefCell<Keys> = RefCell::default();
    /// The empty row's name box.
    static DRAFT: RefCell<Option<WeakEntity<InputState>>> = const { RefCell::new(None) };
    /// The empty row where Enter was pressed just before it became a saved one:
    /// the next empty row takes the focus.
    static GO_ON: Cell<Option<u64>> = const { Cell::new(None) };
}

fn keys<R>(f: impl FnOnce(&mut Keys) -> R) -> R {
    KEYS.with_borrow_mut(f)
}

/// A row's two boxes.
#[derive(Clone)]
struct Boxes {
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    row: Row,
    /// The name when its box got the focus, for Esc.
    before: Rc<RefCell<String>>,
}

impl Boxes {
    /// Saves what's typed as it's typed. A name that can't be (yet) stays in the
    /// box until it's left (`leaving`): then that's said, and it goes back.
    fn changed(&self, leaving: bool, window: &mut Window, cx: &mut App) {
        let (typed, text) = (self.name.read(cx).value().to_string(), self.text.read(cx).value().replace("\r\n", "\n").trim().to_string());
        if leaving && (self.row.is_saved_as(&typed) || self.row.is_untouched()) {
            return; // all of it is saved
        }
        // Nothing to say if it never had one.
        let silent = typed.trim().is_empty() && self.before.borrow().trim().is_empty();
        let asked = saved::typed(&self.row, typed, text);
        let (this, turn) = (self.clone(), asked.turn());
        let wait = move || {
            let (result, listed) = asked.wait();
            (result.map_err(|_| None), listed) // the row has it
        };
        after(Some(self.row.key()), wait, window, cx, move |stands, window, cx| {
            let Some(Stands { item, bad_name }) = stands else { return };
            if let Some((id, _)) = item {
                this.is_now(&id);
            }
            if !leaving || !this.row.is_last(turn) {
                return;
            }
            if let Some(why) = bad_name.filter(|_| !silent) {
                failed(why, window, cx);
            }
            if let Some(name) = this.row.name().filter(|_| !this.name.read(cx).focus_handle(cx).is_focused(window)) {
                this.name.update(cx, |s, cx| s.set_value(name, window, cx));
            }
        });
    }

    /// Enter in the text: on to the next one, or back for the name this one needs.
    fn go_on(&self, window: &mut Window, cx: &mut App) {
        let (typed, text) = (self.name.read(cx).value().to_string(), self.text.read(cx).value().to_string());
        let next = if !keys(|k| k.is_draft(self.row.key())) {
            DRAFT.with_borrow(|d| d.as_ref().and_then(|d| d.upgrade()))
        } else if !text.trim().is_empty() && check(&now(cx).items, &typed, None).is_ok() {
            // Its last letter is being saved. The next row comes after that.
            return GO_ON.set(Some(self.row.key()));
        } else {
            None
        };
        next.unwrap_or_else(|| self.name.clone()).update(cx, |s, cx| s.focus(window, cx));
    }

    fn is_now(&self, id: &SavedId) {
        keys(|k| k.is_now(self.row.key(), id));
    }

    /// Whether an image or files can go here: not over a text.
    fn takes(&self, cx: &App) -> bool {
        self.text.read(cx).value().trim().is_empty()
    }

    /// Saves an image or files here, which `read` gets: under the name typed,
    /// else one of their own, to type over.
    fn fill(&self, read: impl FnOnce() -> Option<Copied> + Send + 'static, window: &mut Window, cx: &mut App) {
        let (this, typed) = (self.clone(), self.name.read(cx).value().to_string());
        change(Some(self.row.key()), saved::fill(&self.row, typed.clone(), read), window, cx, move |done, window, cx| {
            let Some((id, name)) = done else { return };
            let was_new = keys(|k| k.is_draft(this.row.key()));
            this.is_now(&id);
            if this.name.read(cx).value() != typed.as_str() {
                return this.changed(false, window, cx); // it has another name by now
            }
            if was_new {
                this.name.update(cx, |s, cx| {
                    s.set_value(name, window, cx);
                    s.focus(window, cx);
                    s.select_all(window, cx);
                });
            }
        });
    }
}

/// What a paste brings, if it's an image or files rather than text.
fn pasted(item: &ClipboardItem) -> bool {
    let files = item.entries().iter().any(|e| matches!(e, ClipboardEntry::ExternalPaths(_)));
    files || item.text().is_none_or(|t| t.trim().is_empty())
}

fn boxes(key: u64, t: Option<&SavedItem>, window: &mut Window, cx: &mut App) -> Boxes {
    let t = t.cloned();
    let state = window.use_keyed_state(SharedString::from(format!("boxes-{key}")), cx, move |window, cx| {
        // What was typed here before and isn't saved yet, else what is.
        let (row, name, text) = saved::kept(key).unwrap_or_else(|| {
            let (name, text) = t.as_ref().map(|t| (t.name.clone(), t.text.0.clone())).unwrap_or_default();
            (Row::of(key, t.map(|t| (t.id, t.name))), name, text)
        });
        let b = Boxes {
            row,
            name: cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(name)),
            // Enter goes on; Shift+Enter is a new line, and Tab leaves.
            text: cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, LINES).submit_on_enter(true).indent_with_tab(false).placeholder("Text, image or files").default_value(text)),
            before: Rc::default(),
        };
        let (on_name, on_text) = (b.clone(), b.clone());
        let subs = [
            window.subscribe(&b.name, cx, move |input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => on_name.changed(false, window, cx),
                InputEvent::Focus => *on_name.before.borrow_mut() = input.read(cx).value().to_string(),
                InputEvent::Blur => on_name.changed(true, window, cx),
                InputEvent::PressEnter { .. } => on_name.text.update(cx, |s, cx| s.focus(window, cx)),
            }),
            window.subscribe(&b.text, cx, move |_, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    GO_ON.set(None);
                    on_text.changed(false, window, cx);
                }
                InputEvent::PressEnter { shift: false, .. } => on_text.go_on(window, cx),
                _ => {}
            }),
        ];
        (b, subs)
    });
    state.read(cx).0.clone()
}

/// An image, files or a long text, in place of the text's box.
fn drawn_content(c: &Content, cx: &App) -> Div {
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
            // Leaving the box saves it, and says so if it can't go back. One that
            // was the empty row's keeps its new name.
            let before = esc.before.borrow().clone();
            esc.name.update(cx, |s, cx| s.set_value(before, window, cx));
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
        Some(c) => text.child(drawn_content(c, cx)),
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
fn other_names(key: u64, t: &SavedItem, nicks: Vec<String>, window: &mut Window, cx: &mut App) -> Option<Div> {
    let naming = keys(|k| k.naming == Some(key));
    if nicks.is_empty() && !naming {
        return None;
    }
    let (item, named) = (t.item_ref(), t.item_ref());
    let chips = chips(nicks, "Remove nickname", move |nick, w, cx| remove_nick(&item, nick, w, cx), cx);
    let done = move |window: &mut Window| {
        keys(|k| k.naming = None);
        window.refresh();
    };
    let input = naming.then(|| {
        let name = Typing::new(NameBox::new(named, None));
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
                name.save(typed, window, cx, move |saved, window, _| {
                    if saved && keys(|k| k.naming == Some(key)) {
                        done(window);
                    }
                });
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

fn text_row(i: usize, t: &SavedItem, bias: &Bias) -> SettingItem {
    let t = t.clone();
    let key = keys(|k| k.of(&t.id));
    let nicks: Vec<String> = bias.nicks_of(&t.id.to_ref()).map(String::from).collect();
    let keywords: Vec<String> = [TITLE.to_string(), t.name.clone()].into_iter().chain(nicks.clone()).collect();
    SettingItem::render(move |_, window, cx| {
        let b = boxes(key, Some(&t), window, cx);
        let more = tool("add-nick", "tag", "Add nickname").on_click(move |_, window, _| {
            add_nick(key, window);
        });
        let gone = t.id.clone();
        let remove = tool("remove", "x", "Remove").on_click(move |_, window, cx| {
            let id = gone.clone();
            change(None, saved::change(move |s| s.remove(id.as_str()).outcome.whole()), window, cx, move |_, _, cx| {
                // Nothing is to be made again in a row that's gone.
                if cx.has_global::<Shown>() {
                    cx.global_mut::<Shown>().unmade.retain(|(of, _)| *of != Some(key));
                }
            });
        });
        let line = h_flex().w_full().gap_2().items_start().children(drawn(&b, t.whole().map(|e| &e.content), cx)).child(h_flex().h(LINE).gap_2().child(more).child(remove));
        let content = v_flex().flex_1().min_w_0().gap_2().child(line).children(other_names(key, &t, nicks.clone(), window, cx));
        row(TITLE, Some(i), &t.name, moved, content, cx)
    })
    .id(SharedString::from(format!("text-{key}")))
    .keywords(keywords)
}

fn moved(from: usize, to: usize, window: &mut Window, cx: &mut App) {
    let Some(id) = now(cx).items.get(from).map(|t| t.id.clone()) else { return };
    change(None, saved::change(move |s| s.move_to(&id, to).outcome.whole()), window, cx, |_, _, _| {});
}

/// The empty row at the end. Once it has a name and a text it's saved, and
/// another comes below it.
fn draft_row() -> SettingItem {
    let key = keys(Keys::draft);
    SettingItem::render(move |_, window, cx| {
        let b = boxes(key, None, window, cx);
        DRAFT.set(Some(b.name.downgrade()));
        if GO_ON.get().is_some_and(|from| from != key) {
            GO_ON.set(None);
            let name = b.name.clone();
            window.defer(cx, move |window, cx| name.update(cx, |s, cx| s.focus(window, cx)));
        }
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
    let none = Bias::default();
    let bias = lists(cx).unwrap_or(&none);
    let rows = now(cx).items.iter().enumerate().map(|(i, t)| text_row(i, t, bias));
    SettingGroup::new().title(TITLE).items(problem_row(TITLE, cx)).items(rows).item(draft_row())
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
pub(super) fn press_add_nick(id: &SavedId, window: &mut Window) {
    add_nick(keys(|k| k.of(id)), window);
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::Keys;
    use crate::saved_texts::SavedId;

    #[test]
    fn a_row_keeps_its_key() {
        let mut k = Keys::default();
        let id = |n: u32| SavedId::parse(&format!("{n}-1")).unwrap();
        let (notes, draft) = (k.of(&id(1)), k.draft());
        assert_eq!((k.of(&id(1)), k.draft()), (notes, draft));
        // the row typed in becomes the saved one, and a new empty one comes
        k.is_now(draft, &id(2));
        assert_eq!(k.of(&id(2)), draft);
        let next = k.draft();
        assert!(![notes, draft].contains(&next));
        // each letter says so again
        k.is_now(draft, &id(2));
        assert_eq!((k.of(&id(1)), k.of(&id(2)), k.draft()), (notes, draft, next));
        // the page may have shown it before that was known
        let early = k.of(&id(3));
        k.is_now(next, &id(3));
        assert!(early != next && k.of(&id(3)) == next && k.draft() != next);
    }
}
