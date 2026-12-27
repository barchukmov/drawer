//! Settings → Search: the bias list (pins, nicknames, folders up and down),
//! as the search bar also edits it.

use super::fields::{button_row, pick_path, program_field};
use super::rows::{row, titled, tool};
use super::{picker, reveal};
use crate::bindings::move_to;
use crate::icons::{icon, nick_icon};
use crate::spotlight::bias::{self, Bias, Nick, Saved};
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

/// An item picked for a nickname that isn't typed yet.
struct NewNick(Option<Saved>);
impl Global for NewNick {}

pub fn closed(cx: &mut App) {
    cx.remove_global::<NewNick>();
}

pub fn init(cx: &mut App) {
    cx.set_global(NewNick(None));
}

/// Saves a change to the bias list and redraws. A failure is shown and
/// returned as false.
pub(super) fn try_change(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Bias) -> Result<(), String>) -> bool {
    let mut done = Ok(());
    let saved = bias::update(|b| done = f(b));
    // Not `done`: it may say a nickname and what it's for.
    if saved.is_err() {
        crate::log!("could not save search preferences");
    }
    let r = saved.and(done);
    if let Err(e) = &r {
        window.push_notification(Notification::error(crate::base::redact::text(e)), cx);
    }
    window.refresh();
    r.is_ok()
}

fn change(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Bias)) {
    try_change(window, cx, |b| {
        f(b);
        Ok(())
    });
}

/// What's wrong with the bias list's file, if anything, for where what's in it
/// is shown (`what`: the panel's search finds it by that).
pub(super) fn problem_row(what: &'static str) -> Option<SettingItem> {
    let e = SharedString::from(bias::problem()?);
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
fn item_rows(list: &'static str, items: &[Saved], off: (&'static str, &'static str), mv: Option<fn(&mut Bias, usize, usize)>, of: fn(&mut Bias) -> &mut Vec<Saved>) -> Vec<SettingItem> {
    let each = |(i, item): (usize, &Saved)| {
        let item = item.clone();
        let (id, keywords) = (SharedString::from(format!("{list}-{}", item.id)), [list.to_string(), item.title.clone()]);
        SettingItem::render(move |_, _, cx| {
            let gone = item.id.clone();
            let remove = tool("remove", off.0, off.1).on_click(move |_, w, cx| change(w, cx, |b| of(b).retain(|s| s.id != gone)));
            let content = titled(&item.title, &item.id, [remove]);
            match mv {
                Some(mv) => row(list, Some(i), &item.title, move |from, to, w, cx| change(w, cx, |b| mv(b, from, to)), content, cx),
                None => content.w_full().into_any_element(),
            }
        })
        .id(id)
        .keywords(keywords)
    };
    items.iter().enumerate().map(each).collect()
}

fn pinned_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Pinned";
    SettingGroup::new().title(TITLE).items(item_rows(TITLE, &b.pinned, ("pin-off", "Unpin"), Some(Bias::move_pin), |b| &mut b.pinned)).item(add_row(TITLE, "Add item", "plus", |window, cx| {
        picker::pick_item(|_| true, window, cx, |item, w, cx| {
            change(w, cx, |b| b.set_pinned(item, true))
        });
    }))
}

fn buried_items_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Pushed-down items";
    SettingGroup::new().title(TITLE).items(item_rows(TITLE, &b.buried_items, ("x", "Bring back"), None, |b| &mut b.buried_items)).item(add_row(TITLE, "Add item", "plus", |window, cx| {
        picker::pick_item(|_| true, window, cx, |item, w, cx| {
            change(w, cx, |b| b.set_buried(item, true))
        });
    }))
}

// --------------------------------------------------------- nicknames ----

fn same_nick(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// A nickname as typed, with single spaces; not empty, and not one that
/// names something already (other than `except`).
pub(super) fn check_nick(b: &Bias, typed: &str, except: Option<&str>) -> Result<String, String> {
    let nick = typed.split_whitespace().collect::<Vec<_>>().join(" ");
    if nick.is_empty() {
        return Err("A nickname can't be empty.".into());
    }
    match b.nicks.iter().find(|n| same_nick(&n.nick, &nick) && !except.is_some_and(|e| same_nick(e, &nick))) {
        Some(n) => Err(format!("{} is already the nickname of {}.", n.nick, n.item.title)),
        None => Ok(nick),
    }
}

/// Renames a nickname in place: its item, icon and position stay. One that's
/// gone (renamed a moment ago, or removed in the bar) is left alone.
fn rename_nick(b: &mut Bias, old: &str, typed: &str) -> Result<(), String> {
    let Some(i) = b.nicks.iter().position(|n| same_nick(&n.nick, old)) else { return Ok(()) };
    b.nicks[i].nick = check_nick(b, typed, Some(old))?;
    Ok(())
}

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

type OnCommit = dyn Fn(String, bool, &Entity<InputState>, &mut Window, &mut App);

/// An input for a name. Enter, or leaving it, calls `commit` with the
/// text (and whether it was Enter); Esc calls `cancel`.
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
            let enter = matches!(ev, InputEvent::PressEnter { .. });
            if enter || matches!(ev, InputEvent::Blur) {
                let typed = input.read(cx).value().to_string();
                commit(typed, enter, &input, window, cx);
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
fn picture(item: &Saved, set: Option<&str>, cx: &App) -> AnyElement {
    let size = px(20.);
    match (set, crate::core::registry::shared().find(&item.id)) {
        (None, Some(a)) => icon(crate::icons::bundled(&a.meta.icon)).size(size).text_color(cx.theme().primary).into_any_element(),
        _ => nick_icon(set.unwrap_or(&item.id), size, cx),
    }
}

/// The picture as a button, with the menu to change it.
fn icon_button(n: &Nick, cx: &App) -> impl IntoElement {
    fn set(nick: &str, icon: Option<String>, w: &mut Window, cx: &mut App) {
        change(w, cx, |b| b.set_nick_icon(nick, icon));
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

const NICKS: &str = "Nicknames";

fn move_nick(from: usize, to: usize, w: &mut Window, cx: &mut App) {
    change(w, cx, |b| move_to(&mut b.nicks, from, to));
}

fn nick_row(i: usize, n: &Nick) -> SettingItem {
    let n = n.clone();
    let (id, keywords) = (SharedString::from(format!("nick-{}", n.nick)), [NICKS.to_string(), n.nick.clone(), n.item.title.clone()]);
    SettingItem::render(move |_, window, cx| {
        let (old, back, gone) = (n.nick.clone(), n.nick.clone(), n.nick.clone());
        let input = name_input(
            "Nickname",
            format!("nick-input-{}", n.nick),
            &n.nick,
            false,
            Box::new(move |typed, _, input, window, cx| {
                if typed != old && !try_change(window, cx, |b| rename_nick(b, &old, &typed)) {
                    input.update(cx, |s, cx| s.set_value(old.clone(), window, cx));
                }
            }),
            move |input, window, cx| input.update(cx, |s, cx| s.set_value(back.clone(), window, cx)),
            window,
            cx,
        );
        let remove = tool("remove", "x", "Remove nickname").on_click(move |_, w, cx| change(w, cx, |b| b.remove_nick(&gone)));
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
fn new_nick_row(item: &Saved) -> SettingItem {
    let item = item.clone();
    SettingItem::render(move |_, window, cx| {
        let saved = item.clone();
        let input = name_input(
            "Nickname",
            format!("new-nick-{}", item.id),
            "",
            true,
            Box::new(move |typed, enter, _, window, cx| {
                // Saving removes the row, and the box loses the focus then too.
                if cx.global::<NewNick>().0.as_ref() != Some(&saved) {
                    return;
                }
                let dropped = !enter && typed.trim().is_empty();
                if dropped || try_change(window, cx, |b| check_nick(b, &typed, None).and_then(|nick| b.set_nick(&nick, saved.clone()))) {
                    drop_new_nick(window, cx);
                }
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
    SettingGroup::new().title(NICKS).items(rows).items(cx.global::<NewNick>().0.iter().map(new_nick_row)).item(add_row(NICKS, "Add nickname", "plus", |window, cx| {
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
            let remove = tool("remove", "x", "Remove").on_click(move |_, w, cx| change(w, cx, |b| of(b).retain(|f| *f != gone)));
            titled(&folder, "", [remove]).w_full()
        })
        .id(id)
        .keywords(keywords)
    };
    folders.iter().map(each).collect()
}

fn favorites_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Favorite folders";
    SettingGroup::new().title(TITLE).items(folder_rows(TITLE, &b.favorite_folders, |b| &mut b.favorite_folders)).item(add_row(TITLE, "Add folder…", "folder-plus", |window, cx| {
        pick_path(true, window, cx, |p, w, cx| {
            change(w, cx, |b| b.set_favorite_folder(&p, true))
        });
    }))
}

fn buried_folders_group(b: &Bias) -> SettingGroup {
    const TITLE: &str = "Pushed-down folders";
    let add = SettingItem::render(|_, window, cx| {
        let input = window
            .use_keyed_state("bury-pattern", cx, |window, cx| cx.new(|cx| InputState::new(window, cx).placeholder("node_modules or %TEMP%")))
            .read(cx)
            .clone();
        let field = input.clone();
        let add_text = Button::new("add-text").outline().label("Add").on_click(move |_, w, cx| {
            let v = field.read(cx).value().trim().to_string();
            if !v.is_empty() {
                field.update(cx, |st, cx| st.set_value("", w, cx));
                change(w, cx, |b| b.add_buried_folder(&v));
            }
        });
        let add_folder = Button::new("add-folder")
            .outline()
            .icon(icon("folder-plus"))
            .label("Add folder…")
            .on_click(|_, w, cx| pick_path(true, w, cx, |p, w, cx| change(w, cx, |b| b.add_buried_folder(&p))));
        let defaults = Button::new("defaults").outline().icon(icon("rotate-ccw")).label("Restore defaults").on_click(|_, w, cx| {
            change(w, cx, |b| b.buried_folders = bias::DEFAULT_BURIED.iter().map(|s| s.to_string()).collect())
        });
        h_flex().w_full().gap_2().justify_end().child(Input::new(&input).aria_label("Folder name or path").w_56()).children([add_text, add_folder, defaults])
    });
    SettingGroup::new()
        .title(TITLE)
        .items(folder_rows(TITLE, &b.buried_folders, |b| &mut b.buried_folders))
        .item(add.id("add-buried-folder").keywords([TITLE, "Add folder", "Restore defaults"]))
}

pub fn page(cx: &App) -> SettingPage {
    let b = bias::current();
    // Always a group, if an empty one, which doesn't show: the others keep
    // their places, and with them what's being typed.
    let problem = SettingGroup::new().items(problem_row("Pins and nicknames"));
    // With nothing to show of the file, only what's wrong: not empty lists.
    let unknown = bias::problem().is_some() && b.is_unset();
    let lists = [pinned_group(&b), nicknames_group(&b, cx), favorites_group(&b), buried_folders_group(&b), buried_items_group(&b)];
    let ranks = add_row("Ranking", "Show ranking…", "list-ordered", super::ranking::show);
    let clear = add_row("Recent searches", "Clear recent searches", "rotate-ccw", |window, cx| {
        if let Err(e) = crate::spotlight::recent::clear() {
            window.push_notification(Notification::error(crate::base::redact::text(&e)), cx);
        }
    });
    SettingPage::new("Search").icon(icon("search")).group(problem).groups(lists.map(|g| if unknown { SettingGroup::new() } else { g })).groups([
        SettingGroup::new().title("Ranking").item(ranks),
        SettingGroup::new().title("Recent searches").item(clear),
        SettingGroup::new().title("Everything").item(program_field(&crate::programs::EVERYTHING)),
    ])
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{check_nick, has_windows_icon, is_icon_file, rename_nick};
    use crate::spotlight::bias::{Bias, Saved};

    fn two() -> Bias {
        let item = |id: &str| Saved { source: "t".into(), id: id.into(), title: id.to_uppercase() };
        let mut b = Bias::default();
        b.set_nick("b3.1", item("x")).unwrap();
        b.set_nick("Ae", item("y")).unwrap();
        b.set_nick_icon("b3.1", Some(r"C:\blender.ico".into()));
        b
    }

    #[test]
    fn renaming_keeps_icon_and_place() {
        let mut b = two();
        rename_nick(&mut b, "b3.1", "  blender   3 ").unwrap();
        assert_eq!(b.nicks[0].nick, "blender 3");
        assert_eq!(b.nicks[0].icon.as_deref(), Some(r"C:\blender.ico"));
        assert_eq!(b.nicks[0].item.id, "x");
        // only its case changes: not a clash with itself
        rename_nick(&mut b, "Ae", "AE").unwrap();
        assert_eq!(b.nicks[1].nick, "AE");
    }

    #[test]
    fn a_clash_or_an_empty_name_changes_nothing() {
        let mut b = two();
        let before = b.clone();
        assert!(rename_nick(&mut b, "b3.1", "AE").is_err());
        assert!(rename_nick(&mut b, "b3.1", "  ").is_err());
        assert!(rename_nick(&mut b, "gone", "z").is_ok());
        assert_eq!(b, before);
        assert!(check_nick(&b, "ae", None).is_err());
        assert_eq!(check_nick(&b, "new", None).as_deref(), Ok("new"));
    }

    #[test]
    fn icon_sources() {
        assert!(has_windows_icon(r"C:\Program Files\Blender\blender.exe"));
        assert!(has_windows_icon(r"shell:AppsFolder\Blender"));
        assert!(!has_windows_icon("action:ocr"));
        assert!(is_icon_file(r"C:\a\Logo.PNG") && is_icon_file(r"C:\a\b.lnk"));
        assert!(!is_icon_file(r"C:\a\b.txt"));
    }
}
