//! Settings → Search: the bias list (pins, nicknames, folders up and down),
//! as the search bar also edits it. Its file is read and changed in line with the
//! bar's edits (`spotlight::edits`), never on this thread: the page shows the
//! lists as they were read last.

use super::fields::{button_row, note, number_between, number_field, pick_path, program_field};
use super::rows::{row, titled, tool};
use super::{picker, reveal};
use crate::core::refs::ItemRef;
use crate::features::saved;
use crate::icons::{icon, nick_icon};
use crate::spotlight::bias::{Bias, Nick, DEFAULT_BURIED};
use crate::spotlight::edits::{self, Lists, Went};
use crate::spotlight::names::NameBox;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Escape, Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    setting::{SettingGroup, SettingItem, SettingPage},
    ActiveTheme as _, Sizable as _, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// An item picked for a nickname that isn't typed yet.
struct NewNick(Option<ItemRef>);
impl Global for NewNick {}

/// The lists, once they were read.
struct Shown(Option<Lists>);
impl Global for Shown {}

pub fn closed(cx: &mut App) {
    cx.remove_global::<NewNick>();
    cx.remove_global::<Shown>();
}

pub fn init(cx: &mut App) {
    cx.set_global(NewNick(None));
    cx.set_global(Shown(None));
    load(cx);
}

/// Reads the lists again: the bar may have changed them.
pub fn load(cx: &mut App) {
    let read = edits::lists();
    cx.spawn(async move |cx| {
        let lists = read.await;
        cx.update(|cx| {
            take(lists, cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Shows these, unless newer ones came first or the window has closed.
fn take(lists: Option<Lists>, cx: &mut App) {
    let Some(new) = lists.filter(|_| cx.has_global::<Shown>()) else { return };
    let shown = cx.global_mut::<Shown>();
    if shown.0.as_ref().is_none_or(|old| old.turn < new.turn) {
        shown.0 = Some(new);
    }
}

/// The lists to show. None: not read yet.
pub(super) fn lists(cx: &App) -> Option<&Bias> {
    cx.global::<Shown>().0.as_ref().map(|l| &*l.bias)
}

/// Waits for an edit, and shows the lists as they are then, or why it wasn't made.
/// `then` hears what it gave, or None. If the window has closed meanwhile, the tray
/// says why.
pub(super) fn after<T: 'static>(asked: impl Future<Output = Went<T>> + 'static, window: &mut Window, cx: &mut App, then: impl FnOnce(Option<T>, &mut Window, &mut App) + 'static) {
    window
        .spawn(cx, async move |cx| {
            let Went { result, lists } = asked.await;
            let (value, why) = match result {
                Ok(value) => (Some(value), None),
                Err(why) => (None, Some(why)),
            };
            let told = why.clone();
            let shown = cx.update(move |window, cx| {
                take(lists, cx);
                if let Some(why) = why {
                    window.push_notification(Notification::error(crate::base::redact::text(&why)), cx);
                }
                then(value, window, cx);
                window.refresh();
            });
            if let (Err(_), Some(why)) = (shown, told) {
                edits::tell(&why);
            }
        })
        .detach();
}

fn change(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Bias) + Send + 'static) {
    after(edits::change(f), window, cx, |_, _, _| {});
}

/// What a nickname is typed in, for as long as its row shows.
pub(super) struct Typing {
    name: Arc<Mutex<NameBox>>,
    /// What was asked to be saved last, until that's done.
    asked: Rc<RefCell<Option<String>>>,
}

impl Typing {
    pub fn new(name: NameBox) -> Typing {
        Typing { name: Arc::new(Mutex::new(name)), asked: Rc::default() }
    }

    /// Whether this is to be saved. Not if it's on its way: Enter saves it, and
    /// then the box loses the focus, which would refuse a bad one twice.
    fn begins(&self, typed: &str) -> bool {
        let mut asked = self.asked.borrow_mut();
        let new = asked.as_deref() != Some(typed);
        *asked = Some(typed.into());
        new
    }

    /// Saves what's typed. `then` hears whether it could be.
    pub fn save(&self, typed: String, window: &mut Window, cx: &mut App, then: impl FnOnce(bool, &mut Window, &mut App) + 'static) {
        if !self.begins(&typed) {
            return;
        }
        let asked = self.asked.clone();
        after(edits::save_name(self.name.clone(), typed.clone()), window, cx, move |saved, window, cx| {
            asked.borrow_mut().take_if(|last| *last == typed);
            then(saved.is_some(), window, cx);
        });
    }
}

pub(super) fn remove_nick(item: &ItemRef, nick: &str, window: &mut Window, cx: &mut App) {
    after(edits::remove_name(item.clone(), nick.into()), window, cx, |_, _, _| {});
}

/// What's wrong with the bias list's file, if anything, for where what's in it
/// is shown (`what`: the panel's search finds it by that).
pub(super) fn problem_row(what: &'static str, cx: &App) -> Option<SettingItem> {
    let e = SharedString::from(cx.global::<Shown>().0.as_ref()?.problem.clone()?);
    let row = SettingItem::render(move |_, _, cx| div().w_full().text_sm().text_color(cx.theme().danger).child(e.clone()));
    Some(row.id(SharedString::from(format!("bias-problem-{what}"))).keywords([what]))
}

/// The button under a list. `what` is the list's title: the panel's search
/// finds the button by it too.
fn add_row(what: &'static str, label: &'static str, name: &'static str, add: fn(&mut Window, &mut App)) -> SettingItem {
    SettingItem::render(move |_, _, _| button_row(Button::new("add").outline().icon(icon(name)).label(label).on_click(move |_, window, cx| add(window, cx))))
        .id(SharedString::from(format!("add-{what}")))
        .keywords([what, label])
}

/// A list of saved items: pinned or pushed down. `mv` reorders it, if its
/// order counts.
fn item_rows(list: &'static str, items: &[ItemRef], off: (&'static str, &'static str), mv: Option<fn(usize, usize, &mut Window, &mut App)>, of: fn(&mut Bias) -> &mut Vec<ItemRef>) -> Vec<SettingItem> {
    let each = |(i, item): (usize, &ItemRef)| {
        let item = item.clone();
        let (id, keywords) = (SharedString::from(format!("{list}-{}", item.id)), [list.to_string(), item.title.clone()]);
        SettingItem::render(move |_, _, cx| {
            let gone = item.id.clone();
            let remove = tool("remove", off.0, off.1).on_click(move |_, w, cx| {
                let gone = gone.clone();
                change(w, cx, move |b| of(b).retain(|s| s.id != gone))
            });
            let content = titled(&item.title, &item.id, [remove]);
            match mv {
                Some(mv) => row(list, Some(i), &item.title, mv, content, cx),
                None => content.w_full().into_any_element(),
            }
        })
        .id(id)
        .keywords(keywords)
    };
    items.iter().enumerate().map(each).collect()
}

/// The one the user took is the one that moves, whatever is in its place by the
/// time it's saved.
fn move_pin(from: usize, to: usize, w: &mut Window, cx: &mut App) {
    let Some(id) = lists(cx).and_then(|b| Some(b.pinned.get(from)?.id.clone())) else { return };
    change(w, cx, move |b| b.move_pin(&id, to));
}

fn pinned_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Pinned";
    SettingGroup::new().title(TITLE).items(item_rows(TITLE, &b.pinned, ("pin-off", "Unpin"), Some(move_pin), |b| &mut b.pinned)).item(add_row(TITLE, "Add item", "plus", |window, cx| {
        picker::pick_item(|_| true, window, cx, |item, w, cx| {
            change(w, cx, move |b| b.set_pinned(item, true))
        });
    }))
}

fn buried_items_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Items ranked lower";
    SettingGroup::new().title(TITLE).items(item_rows(TITLE, &b.buried_items, ("x", "Stop ranking lower"), None, |b| &mut b.buried_items)).item(add_row(TITLE, "Add item", "plus", |window, cx| {
        picker::pick_item(|_| true, window, cx, |item, w, cx| {
            change(w, cx, move |b| b.set_buried(item, true))
        });
    }))
}

// --------------------------------------------------------- nicknames ----

/// Whether Windows has an icon for this: a path, or an installed app.
fn has_windows_icon(id: &str) -> bool {
    let b = id.as_bytes();
    id.starts_with("shell:AppsFolder\\") || id.starts_with("\\\\") || (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

/// The files an icon can come from.
fn is_icon_file(path: &str) -> bool {
    let path = path.to_lowercase();
    [".exe", ".lnk", ".ico", ".png", ".jpg", ".jpeg"].iter().any(|e| path.ends_with(e))
}

type OnCommit = dyn Fn(String, &Entity<InputState>, &mut Window, &mut App);

/// An input for a name. Enter, or leaving it, calls `commit` with the
/// text; Esc calls `cancel`.
pub(super) fn name_input(
    label: &'static str,
    key: String,
    value: &str,
    focus: bool,
    commit: Box<OnCommit>,
    cancel: impl Fn(&Entity<InputState>, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let value = value.to_string();
    let state = window.use_keyed_state(SharedString::from(key), cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(label).default_value(value));
        let sub = window.subscribe(&input, cx, move |input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let typed = input.read(cx).value().to_string();
                commit(typed, &input, window, cx);
            }
        });
        if focus {
            let input = input.clone();
            window.defer(cx, move |window, cx| input.update(cx, |s, cx| s.focus(window, cx)));
        }
        (input, sub)
    });
    let input = state.read(cx).0.clone();
    let (esc, out) = (input.clone(), input.clone());
    div()
        .w_48()
        .flex_shrink_0()
        .on_action(move |_: &Escape, window, cx| {
            cancel(&esc, window, cx);
            window.blur(cx);
        })
        // A click elsewhere doesn't take the focus by itself.
        .on_mouse_down_out(move |_, window, cx| {
            if out.read(cx).focus_handle(cx).is_focused(window) {
                window.blur(cx);
            }
        })
        .child(Input::new(&input).aria_label(label))
}

/// A nickname's picture: the one set, else its item's own.
fn picture(item: &ItemRef, set: Option<&str>, cx: &App) -> AnyElement {
    let size = px(20.);
    match (set, crate::core::registry::shared().find(&item.id)) {
        (None, Some(a)) => icon(crate::icons::bundled(&a.meta.icon)).size(size).text_color(cx.theme().primary).into_any_element(),
        _ => nick_icon(set.unwrap_or(&item.id), size, cx),
    }
}

/// The picture as a button, with the menu to change it.
fn icon_button(n: &Nick, cx: &App) -> impl IntoElement {
    fn set(nick: &str, icon: Option<String>, w: &mut Window, cx: &mut App) {
        let nick = nick.to_string();
        change(w, cx, move |b| b.set_nick_icon(&nick, icon));
    }
    let (nick, has_own) = (n.nick.clone(), n.icon.is_some());
    // No padding: it would leave 16 of the 32 px, and cut the picture.
    Button::new("icon").ghost().small().size_8().p_0().child(picture(&n.item, n.icon.as_deref(), cx)).tooltip("Icon").dropdown_menu(move |menu, _, _| {
        let (program, file, own) = (nick.clone(), nick.clone(), nick.clone());
        menu.item(PopupMenuItem::new("From a program…").on_click(move |_, window, cx| {
            let nick = program.clone();
            picker::pick_item(has_windows_icon, window, cx, move |item, w, cx| set(&nick, Some(item.id), w, cx));
        }))
        .item(PopupMenuItem::new("From a file…").on_click(move |_, window, cx| {
            let nick = file.clone();
            pick_path(false, window, cx, move |path, w, cx| {
                if is_icon_file(&path) {
                    set(&nick, Some(path), w, cx);
                } else {
                    w.push_notification(Notification::error("An icon comes from an .exe, .lnk, .ico, .png or .jpg file."), cx);
                }
            });
        }))
        .when(has_own, |menu| menu.item(PopupMenuItem::new("Use its own icon").on_click(move |_, w, cx| set(&own, None, w, cx))))
    })
}

const NICKS: &str = "Aliases";

fn move_nick(from: usize, to: usize, w: &mut Window, cx: &mut App) {
    let Some(nick) = lists(cx).and_then(|b| Some(b.nicks.get(from)?.nick.clone())) else { return };
    change(w, cx, move |b| b.move_nick(&nick, to));
}

/// The box of a nickname in the list.
fn list_box(n: &Nick) -> NameBox {
    NameBox::new(n.item.clone(), Some(&n.nick))
}

/// The box of an item picked for a nickname.
fn new_box(item: &ItemRef) -> NameBox {
    NameBox::new(item.clone(), None)
}

fn nick_row(i: usize, n: &Nick) -> SettingItem {
    let n = n.clone();
    let (id, keywords) = (SharedString::from(format!("nick-{}", n.nick)), [NICKS.to_string(), n.nick.clone(), n.item.title.clone()]);
    SettingItem::render(move |_, window, cx| {
        let (name, before, back, gone) = (Typing::new(list_box(&n)), n.nick.clone(), n.nick.clone(), n.clone());
        let input = name_input(
            "Alias",
            // With the item: the box stays the one of the item it was made for.
            format!("nick-input-{}-{}", n.nick, n.item.id),
            &n.nick,
            false,
            Box::new(move |typed, input, window, cx| {
                let (input, before) = (input.clone(), before.clone());
                name.save(typed.clone(), window, cx, move |saved, window, cx| {
                    // Unless something else is typed by now.
                    if !saved && input.read(cx).value() == typed.as_str() {
                        input.update(cx, |s, cx| s.set_value(before, window, cx));
                    }
                });
            }),
            move |input, window, cx| input.update(cx, |s, cx| s.set_value(back.clone(), window, cx)),
            window,
            cx,
        );
        let remove = tool("remove", "x", "Remove alias").on_click(move |_, w, cx| remove_nick(&gone.item, &gone.nick, w, cx));
        let content = h_flex().flex_1().min_w_0().gap_2().items_center().child(icon_button(&n, cx)).child(input).child(titled(&n.item.title, &n.item.id, [remove]));
        row(NICKS, Some(i), &n.nick, move_nick, content, cx)
    })
    .id(id)
    .keywords(keywords)
}

const NEW_NICK_ROW: &str = "new-nick";

fn drop_new_nick(window: &mut Window, cx: &mut App) {
    cx.set_global(NewNick(None));
    window.refresh();
}

/// The row of an item picked for a nickname: the name is typed here, and
/// saved by Enter or by leaving the box. Left empty, the row goes.
fn new_nick_row(item: &ItemRef) -> SettingItem {
    let item = item.clone();
    SettingItem::render(move |_, window, cx| {
        let (saved, name) = (item.clone(), Typing::new(new_box(&item)));
        let input = name_input(
            "Alias",
            format!("new-nick-{}", item.id),
            "",
            true,
            Box::new(move |typed, _, window, cx| {
                // Saving removes the row, and the box loses the focus then too.
                if cx.global::<NewNick>().0.as_ref() != Some(&saved) {
                    return;
                }
                let saved = saved.clone();
                name.save(typed, window, cx, move |done, window, cx| {
                    // The user may have picked another one meanwhile.
                    if done && cx.global::<NewNick>().0.as_ref() == Some(&saved) {
                        drop_new_nick(window, cx);
                    }
                });
            }),
            |_, window, cx| drop_new_nick(window, cx),
            window,
            cx,
        );
        let cancel = tool("cancel", "x", "Cancel").on_click(|_, w, cx| drop_new_nick(w, cx));
        let image = div().size_8().flex_shrink_0().flex().items_center().justify_center().child(picture(&item, None, cx));
        let content = h_flex().flex_1().min_w_0().gap_2().items_center().child(image).child(input).child(titled(&item.title, &item.id, [cancel]));
        row(NICKS, None, "", move_nick, content, cx)
    })
    .id(NEW_NICK_ROW)
    .keywords([NICKS])
}

fn nicknames_group(b: &Bias, cx: &App) -> SettingGroup {
    let rows = b.nicks.iter().enumerate().map(|(i, n)| nick_row(i, n));
    SettingGroup::new().title(NICKS).items(rows).items(cx.global::<NewNick>().0.iter().map(new_nick_row)).item(add_row(NICKS, "Add alias", "plus", |window, cx| {
        picker::pick_item(|_| true, window, cx, |item, w, cx| {
            cx.set_global(NewNick(Some(item)));
            w.refresh();
            reveal(NEW_NICK_ROW.into(), cx);
        });
    }))
}

// ----------------------------------------------------------- folders ----

fn folder_rows(list: &'static str, folders: &[String], of: fn(&mut Bias) -> &mut Vec<String>) -> Vec<SettingItem> {
    let each = |folder: &String| {
        let folder = folder.clone();
        let (id, keywords) = (SharedString::from(format!("{list}-{folder}")), [list.to_string(), folder.clone()]);
        SettingItem::render(move |_, _, _| {
            let gone = folder.clone();
            let remove = tool("remove", "x", "Remove").on_click(move |_, w, cx| {
                let gone = gone.clone();
                change(w, cx, move |b| of(b).retain(|f| *f != gone))
            });
            titled(&folder, "", [remove]).w_full()
        })
        .id(id)
        .keywords(keywords)
    };
    folders.iter().map(each).collect()
}

fn favorites_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Folders ranked higher";
    SettingGroup::new().title(TITLE).items(folder_rows(TITLE, &b.favorite_folders, |b| &mut b.favorite_folders)).item(add_row(TITLE, "Add folder…", "folder-plus", |window, cx| {
        pick_path(true, window, cx, |p, w, cx| {
            change(w, cx, move |b| b.set_favorite_folder(&p, true))
        });
    }))
}

fn buried_folders_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Folders ranked lower";
    let add = SettingItem::render(|_, window, cx| {
        let input = window
            .use_keyed_state("bury-pattern", cx, |window, cx| cx.new(|cx| InputState::new(window, cx).placeholder("node_modules or %TEMP%")))
            .read(cx)
            .clone();
        let field = input.clone();
        let add_text = Button::new("add-text").outline().label("Add").on_click(move |_, w, cx| {
            let v = field.read(cx).value().trim().to_string();
            if !v.is_empty() {
                let (field, folder) = (field.clone(), v.clone());
                // It stays in the box if it couldn't be added.
                after(edits::change(move |b| b.add_buried_folder(&folder)), w, cx, move |done, w, cx| {
                    if done.is_some() && field.read(cx).value().trim() == v {
                        field.update(cx, |st, cx| st.set_value("", w, cx));
                    }
                });
            }
        });
        let add_folder = Button::new("add-folder")
            .outline()
            .icon(icon("folder-plus"))
            .label("Add folder…")
            .on_click(|_, w, cx| pick_path(true, w, cx, |p, w, cx| change(w, cx, move |b| b.add_buried_folder(&p))));
        let defaults = Button::new("defaults").outline().icon(icon("rotate-ccw")).label("Restore defaults").on_click(|_, w, cx| {
            change(w, cx, |b| b.buried_folders = DEFAULT_BURIED.iter().map(|s| s.to_string()).collect())
        });
        h_flex().w_full().gap_2().justify_end().child(Input::new(&input).aria_label("Folder name or path").w_56()).children([add_text, add_folder, defaults])
    });
    SettingGroup::new()
        .title(TITLE)
        .items(folder_rows(TITLE, &b.buried_folders, |b| &mut b.buried_folders))
        .item(add.id("add-buried-folder").keywords([TITLE, "Add folder", "Restore defaults"]))
}

pub fn page(cx: &App) -> SettingPage {
    let shown = cx.global::<Shown>().0.as_ref();
    let b = shown.map(|l| saved::titled(&l.bias, super::texts::now(cx))).unwrap_or_default();
    // Always a group, if an empty one, which doesn't show: the others keep
    // their places, and with them what's being typed.
    let problem = SettingGroup::new().items(problem_row("Pins and aliases", cx));
    // With nothing to show of the file, only what's wrong: not empty lists. Nor
    // before it was read.
    let unknown = shown.is_none_or(|l| l.problem.is_some() && b.is_unset());
    let lists = [pinned_group(&b), nicknames_group(&b, cx), favorites_group(&b), buried_folders_group(&b), buried_items_group(&b)];
    let ranks = add_row("Ranking", "Show ranking…", "list-ordered", super::ranking::show);
    let clear = add_row("Recent searches", "Clear recent searches", "rotate-ccw", |window, cx| {
        after(edits::clear_recent(), window, cx, |_, _, _| {});
    });
    SettingPage::new("Search").icon(icon("search")).group(problem).groups(lists.map(|g| if unknown { SettingGroup::new() } else { g })).groups([
        SettingGroup::new()
            .title("Ranking")
            .item(note(
                "Points decide the order. How well the name matches: 0 to 100. Opened before: 3 each time, up to 15, and with the same search \
                 12 each time, up to 36. An app that matches well: up to 35. In a folder ranked higher: +25, ranked lower: −60. \
                 An item ranked lower: −80. A full alias comes before everything, then pinned items that match.",
            ))
            .item(ranks)
            .item(number_between("Results to show", 10., 200., |s| s.search_results as u64, |s, v| s.search_results = v as u32)),
        SettingGroup::new()
            .title("Recent searches")
            .item(number_field("Recent searches to keep", 1000., |s| s.recent_searches as u64, |s, v| s.recent_searches = v as u32))
            .item(clear),
        SettingGroup::new().title("Everything").item(program_field(&crate::programs::EVERYTHING)),
    ])
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{new_box, Typing};
    use crate::spotlight::names::tests::item;

    /// Enter, and then the box loses the focus: refused, it's said once. Typed
    /// again after that, it's another try.
    #[test]
    fn one_that_is_on_its_way_is_not_saved_twice() {
        let typing = Typing::new(new_box(&item("x")));
        assert!(typing.begins("ae") && !typing.begins("ae"));
        assert!(typing.begins("aft") && !typing.begins("aft") && typing.begins("ae"));
        typing.asked.take();
        assert!(typing.begins("ae"));
    }
}
