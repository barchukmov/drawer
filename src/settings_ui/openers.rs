//! Settings → Open with: the programs and links the user has Drawer open, each
//! with a group of its own (`crate::openers`).

use super::fields::{bound_input, button_row, look_again, looked, path_field, pick_path};
use super::{cfg, commit, reveal, shortcuts, update};
use crate::elevate::Status;
use crate::icons::icon;
use crate::openers::{self, Gets, Kind, Known, Opener, KNOWN};
use crate::settings::{Choice as _, Settings};
use crate::tools::opens_as_admin;
use gpui_kit::component::{
    button::Button,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    setting::{SettingField, SettingGroup, SettingItem, SettingPage},
    WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// What `looked` looks at.
const ADMIN: &str = "admin";
const INSTALLED: &str = "openers";

fn find<'a>(s: &'a Settings, id: &str) -> Option<&'a Opener> {
    s.openers.iter().find(|o| o.id == id)
}

/// How a field of the one with this id is changed. It may be gone by then.
fn setter<T: 'static>(id: &str, set: fn(&mut Opener, T)) -> impl Fn(&mut Settings, T) + Clone + Send + 'static {
    let id = id.to_string();
    move |s, v| {
        if let Some(o) = s.openers.iter_mut().find(|o| o.id == id) {
            set(o, v);
        }
    }
}

fn getter(id: &str, get: fn(&Opener) -> &String) -> impl Fn(&Settings) -> String + Clone + 'static {
    let id = id.to_string();
    move |s| find(s, &id).map(get).cloned().unwrap_or_default()
}

fn text(title: &'static str, empty: &'static str, id: &str, get: fn(&Opener) -> &String, set: fn(&mut Opener, String)) -> SettingItem {
    let (key, get, set) = (format!("{title}-{id}"), getter(id, get), setter(id, set));
    SettingItem::new(
        title,
        SettingField::render(move |_, window, cx| {
            let input = bound_input(key.clone(), get(cfg(cx)), empty, false, set.clone(), window, cx);
            Input::new(&input).aria_label(title).w_80()
        }),
    )
}

fn gets(id: &str) -> SettingItem {
    const LABELS: [(Gets, &str); 2] = [(Gets::Selection, "Selected files or folder"), (Gets::Folder, "Current folder")];
    let (set, id) = (setter(id, |o, v| o.gets = v), id.to_string());
    SettingItem::new(
        "Opens",
        SettingField::dropdown(
            LABELS.iter().map(|(g, label)| (g.name().into(), (*label).into())).collect(),
            move |cx| find(cfg(cx), &id).map_or("", |o| o.gets.name()).into(),
            move |v: SharedString, cx| {
                if let Some(g) = Gets::named(&v) {
                    let set = set.clone();
                    update(cx, move |s| set(s, g));
                }
            },
        ),
    )
}

fn row_id(id: &str) -> SharedString {
    format!("opener-{id}").into()
}

fn group(o: &Opener) -> SettingGroup {
    let id = o.id.as_str();
    let (gone, named) = (o.id.clone(), openers::item(o));
    let shortcut = SettingItem::new("Shortcut", SettingField::render(move |_, _, cx| shortcuts::hotkey_box(&named, cfg(cx).shortcut_of(&named.id), cx)));
    let remove = SettingItem::render(move |_, _, _| {
        let id = gone.clone();
        button_row(Button::new("remove").outline().label("Remove").on_click(move |_, _, cx| {
            let id = id.clone();
            update(cx, move |s| s.remove_opener(&id));
        }))
    });
    let name = text("Name", "", id, |o| &o.name, |o, v| o.name = v);
    let of_kind = match o.kind {
        Kind::Program => vec![
            path_field("Program", format!("program-{id}"), "", false, getter(id, |o| &o.target), setter(id, |o, v| o.target = v)),
            gets(id),
            text("Arguments", "", id, |o| &o.arguments, |o, v| o.arguments = v),
            path_field("Default folder", format!("folder-{id}"), if o.gets == Gets::Folder { "Your user folder" } else { "None" }, true, getter(id, |o| &o.folder), setter(id, |o, v| o.folder = v)),
        ],
        Kind::Link => vec![text("Address", "https://…", id, |o| &o.target, |o, v| o.target = v)],
        Kind::Zoom => vec![text("Zoom meeting address", "https://…", id, |o| &o.target, |o, v| o.target = v)],
    };
    SettingGroup::new().title(o.title()).item(name.id(row_id(id))).items(of_kind).item(shortcut).item(remove.keywords(["Remove"]))
}

/// Adds one and goes to it.
fn add(make: impl Fn(String) -> Opener + Send + 'static, cx: &mut App) {
    // The same in what's shown and in the file.
    let id = Opener::new_id(&cfg(cx).openers);
    let row = row_id(&id);
    if commit(cx, move |s| Ok(s.openers.push(make(id.clone()))), |(), _| ()) {
        reveal(row, cx);
    }
}

/// Those that are installed, any other program, and the kinds of links.
fn add_button(cx: &mut App) -> Div {
    let installed = looked(INSTALLED, || KNOWN.iter().enumerate().filter(|(_, k)| k.find().is_some()).map(|(i, _)| i).collect::<Vec<_>>(), cx).unwrap_or_default();
    let listed = |k: &Known| cfg(cx).openers.iter().any(|o| o.known().is_some_and(|known| known.file == k.file));
    let offered: Vec<&'static Known> = installed.into_iter().map(|i| &KNOWN[i]).filter(|k| !listed(k)).collect();
    h_flex().w_full().justify_end().child(
        Button::new("opener-add").outline().icon(icon("plus")).label("Add").dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            let menu = offered.iter().fold(menu, |menu, k| {
                let k: &'static Known = k;
                menu.item(PopupMenuItem::new(k.name).on_click(move |_, _, cx| add(|id| k.opener(id), cx)))
            });
            menu.when(!offered.is_empty(), |m| m.separator())
                .item(PopupMenuItem::new("Program…").on_click(|_, window, cx| pick_path(false, window, cx, |path, _, cx| add(move |id| Opener::program(id, &path), cx))))
                .item(PopupMenuItem::new("Link").on_click(|_, _, cx| add(|id| Opener::link(id, Kind::Link), cx)))
                .item(PopupMenuItem::new("Zoom meeting").on_click(|_, _, cx| add(|id| Opener::link(id, Kind::Zoom), cx)))
        }),
    )
}

/// Runs the elevated setup (or removal) off the UI thread: it waits on the
/// UAC prompt and the setup process. Then reports and redraws.
fn admin_setup(window: &mut Window, cx: &mut App, remove: bool) {
    let (tx, rx) = futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(crate::elevate::run_elevated(remove));
    });
    window
        .spawn(cx, async move |cx| {
            let r = rx.await.unwrap_or_else(|_| Err("The setup stopped unexpectedly".into()));
            let _ = cx.update(|window, cx| {
                match r {
                    Ok(()) if remove => window.push_notification(Notification::success("Removed"), cx),
                    Ok(()) => window.push_notification(Notification::success("Set up"), cx),
                    Err(e) if e == "Cancelled" => {}
                    Err(e) => window.push_notification(Notification::error(crate::base::redact::text(&e)), cx),
                }
                look_again(ADMIN, cx);
            });
        })
        .detach();
}

/// Setup weakens a protection, so what it opens up is said before it runs.
fn confirm_admin_setup(window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, |dialog, _, _| {
        dialog
            .confirm()
            .title("Open Zed and Terminal as administrator without asking?")
            .description(
                "Any program on this account will be able to open Zed and Terminal as administrator.",
            )
            .ok_text("Set up")
            .on_ok(|_, window, cx| {
                admin_setup(window, cx, false);
                true
            })
    });
}

/// Its buttons say whether it's set up.
fn as_admin() -> SettingGroup {
    let row = SettingItem::new(
        "Open Zed and Terminal as administrator without a prompt",
        SettingField::render(|_, _, cx| {
            let Some(status) = looked(ADMIN, crate::elevate::status, cx) else { return h_flex() };
            let setup = Button::new("admin-setup")
                .outline()
                .label(if status == Status::Off { "Set up…" } else { "Set up again…" })
                .on_click(|_, window, cx| confirm_admin_setup(window, cx));
            let remove = Button::new("admin-remove").outline().label("Remove…").on_click(|_, window, cx| admin_setup(window, cx, true));
            h_flex().gap_2().when(status != Status::Ready, |d| d.child(setup)).when(status != Status::Off, |d| d.child(remove))
        }),
    );
    SettingGroup::new().title("Administrator").item(row.keywords(["UAC", "elevated"]))
}

pub fn page(cx: &mut App) -> SettingPage {
    let add = SettingItem::render(|_, _, cx| add_button(cx)).id("opener-add").keywords(["Add", "program", "link", "Zoom"]);
    let list: Vec<SettingGroup> = cfg(cx).openers.iter().map(group).collect();
    // Only for those the helper opens; or to remove it, once there are none.
    let admin = cfg(cx).openers.iter().any(opens_as_admin) || looked(ADMIN, crate::elevate::status, cx).is_some_and(|s| s != Status::Off);
    super::tools::page(crate::base::messages::Page::OpenWith).groups(list).group(SettingGroup::new().item(add)).groups(admin.then(as_admin))
}
