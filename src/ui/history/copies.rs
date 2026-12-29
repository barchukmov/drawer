//! What the History has of a copy: its commands, how its row and its preview
//! look, and what opens it.

use super::pane::History;
use crate::clipboard::{ask, store::Entry, Do};
use crate::base::refs::CLIPBOARD;
use crate::core::commands::{after_launch, After, Offer};
use crate::core::registry::Registry;
use crate::core::content::{file_name, Body, Content, Icon, Look, Origin};
use crate::core::steps;
use crate::icons::{icon, nick_icon};
use crate::platform::shell::LaunchOutcome;
use crate::settings::Settings;
use crate::spotlight::keys::{self, key, Can, Row};
use crate::spotlight::views::{ago, size_text};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// Of a text, only so much is drawn in the preview.
const SHOWN_CHARS: usize = 6000;

/// What the commands are for: the selected entry, if there is one.
pub struct Target {
    entry: Option<Entry>,
    /// The text steps that can be done, by their action's id, and what each is
    /// called on this.
    steps: Vec<(&'static str, String)>,
}

impl Target {
    pub fn new(entry: Option<Entry>, cfg: &Settings) -> Target {
        let steps = entry.iter().flat_map(|e| steps::for_kept().filter_map(|(s, k)| Some((s.meta.id.as_str(), k.label(&e.content, cfg)?)))).collect();
        Target { entry, steps }
    }

    /// Asks the tray for something about the entry.
    fn asks(&self, what: Do, then: After) -> Option<Can> {
        let id = self.entry.as_ref()?.id.clone();
        Some(Can::work(move || {
            ask(what.clone(), &id)?;
            Ok(then)
        }))
    }
}

pub const COPY: &str = "clipboard:copy";
pub const COPY_PLAIN: &str = "clipboard:copy-plain";
pub const OPEN: &str = "clipboard:open";
pub const PIN: &str = "clipboard:pin";
pub const REMOVE: &str = "clipboard:remove";
pub const SAVE: &str = "clipboard:save";
pub const NEXT_TYPE: &str = "clipboard:next-type";

/// Nothing is pasted: a copy, then out of the way. In the toolbar's order, and
/// Settings'. The text steps come in at [`STEPS_AT`].
static ROWS: [Row<Target>; 8] = [
    Row {
        id: COPY,
        title: "Copy",
        subtitle: "The copy as it was, back on the clipboard",
        keywords: "again use",
        icon: "copy",
        key: key(0, VK_RETURN),
        late: false,
        offer: |t| t.asks(Do::Copy, After::Hide),
    },
    Row {
        id: COPY_PLAIN,
        title: "Copy as plain text",
        subtitle: "Without formatting; files as their paths, an image's text",
        keywords: "unformatted paths ocr",
        icon: "file-text",
        key: key(MOD_SHIFT, VK_RETURN),
        late: false,
        offer: |t| t.asks(Do::CopyPlain, After::Hide),
    },
    Row {
        id: "clipboard:read-image",
        title: "Copy text from image",
        subtitle: "Reads the text in it",
        keywords: "ocr scan",
        icon: "scan-text",
        key: key(MOD_CONTROL, VK_T),
        late: false,
        offer: |t| matches!(t.entry.as_ref()?.content.body, Body::Image(_)).then(|| t.asks(Do::ReadImage, After::Hide)).flatten(),
    },
    Row {
        id: OPEN,
        title: "Open link or folder",
        subtitle: "In the browser, or where the files are",
        keywords: "browser explorer reveal show",
        icon: "external-link",
        key: key(MOD_CONTROL, VK_RETURN),
        late: false,
        offer: |t| {
            let content = &t.entry.as_ref()?.content;
            let open = opener(content)?;
            Some(Can::work(move || after_launch(open())).called(if content.link().is_some() { "Open link" } else { "Show in folder" }))
        },
    },
    Row {
        id: SAVE,
        title: "Save",
        subtitle: "Under a name, among the saved items",
        keywords: "keep snippet bookmark name",
        icon: "bookmark",
        key: key(MOD_CONTROL, VK_S),
        late: true,
        offer: |t| t.entry.as_ref().map(|_| Can::host()),
    },
    Row {
        id: PIN,
        title: "Keep",
        subtitle: "Never cleared, however many come after it",
        keywords: "pin unkeep unpin favorite hold",
        icon: "pin",
        key: key(MOD_CONTROL, VK_P),
        late: false,
        offer: |t| {
            let (what, label) = if t.entry.as_ref()?.pinned { (Do::Unpin, "Unkeep") } else { (Do::Pin, "Keep") };
            Some(t.asks(what, After::Changed)?.called(label))
        },
    },
    Row {
        id: REMOVE,
        title: "Remove",
        subtitle: "From the history",
        keywords: "delete forget",
        icon: "x",
        key: key(0, VK_DELETE),
        late: false,
        offer: |t| t.asks(Do::Remove, After::Changed),
    },
    Row {
        id: NEXT_TYPE,
        title: "Next type",
        subtitle: "All, text, links, files, images, dictations, screen text, kept",
        keywords: "filter kind tab",
        icon: "chevron-right",
        key: key(0, VK_TAB),
        late: false,
        offer: |_| Some(Can::host()),
    },
];

/// After those that copy.
const STEPS_AT: usize = 3;

/// As each process starts.
pub fn register(to: &Registry) {
    keys::register_rows(to, &ROWS[..STEPS_AT]);
    steps::register(to, CLIPBOARD);
    keys::register_rows(to, &ROWS[STEPS_AT..]);
}

/// What can be done with it.
pub fn offers(commands: &Registry, target: &Target) -> Vec<Offer> {
    let steps = steps::for_kept().filter_map(|(s, k)| {
        let (_, label) = target.steps.iter().find(|(id, _)| *id == s.meta.id)?;
        target.asks(Do::Step(s.meta.id.clone()), After::Hide)?.called(label).offer(commands, &steps::command_id(CLIPBOARD, k))
    });
    let mut all = keys::offers(commands, &ROWS[..STEPS_AT], target);
    all.extend(steps);
    all.extend(keys::offers(commands, &ROWS[STEPS_AT..], target));
    all
}

/// Where it came from. What Drawer made itself says what that was.
pub fn from(origin: &Origin) -> String {
    let made = match origin {
        Origin::Screen => "screen text",
        Origin::Cleaned => "cleaned text",
        Origin::Dictation => "dictation",
        Origin::App(_) | Origin::Unknown => return origin.name().into(),
    };
    format!("{}, {made}", origin.name())
}

/// The line under its title: where it's from, and when.
pub fn below(e: &Entry) -> Vec<String> {
    vec![from(&e.content.origin), e.when().map(ago).unwrap_or_default()]
}

/// What the preview says it is.
pub fn about(e: &Entry) -> String {
    match &e.content.body {
        Body::Image(i) => format!("{} × {}, {}", i.size.0, i.size.1, size_text(i.bytes)),
        Body::Files(files) => format!("{} file{}", files.len(), if files.len() == 1 { "" } else { "s" }),
        Body::Text(t) => format!("{} character{}", t.chars, if t.chars == 1 { "" } else { "s" }),
    }
}

/// The preview's content, in `body`.
pub fn preview(e: &Entry, body: Stateful<Div>, cx: &mut Context<History>) -> Stateful<Div> {
    let c = &e.content;
    match &c.body {
        Body::Image(i) => body.flex().items_center().justify_center().child(img(i.view()).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown)),
        Body::Files(files) => body.overflow_y_scroll().child(v_flex().gap_2().children(files.iter().take(200).map(|f| {
            let f: &str = &f.to_string_lossy();
            let (name, folder) = (file_name(f).to_string(), f[..f.len() - file_name(f).len().min(f.len())].to_string());
            h_flex().gap_3().min_w_0().child(nick_icon(f, px(24.), cx)).child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name))
                    .child(div().text_xs().truncate().text_color(cx.theme().muted_foreground).child(folder)),
            )
        }))),
        Body::Text(t) => {
            let text: String = t.start.chars().take(SHOWN_CHARS).collect();
            let swatch = match c.look() {
                Look::Color(c) => Some(rgb(c)),
                _ => None,
            };
            body.overflow_y_scroll()
                .when_some(swatch, |d, c| d.child(div().w_full().h(px(120.)).mb_3().rounded(px(8.)).bg(c)))
                .child(div().w_full().when(c.is_code(), |d| d.font_family("Consolas")).child(text))
        }
    }
}

/// Before a row's title: the image itself, the files' icon, a colour, or an
/// icon for the kind of text.
pub fn lead(c: &Content, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let frame = div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().rounded(px(5.)).overflow_hidden();
    match c.icon() {
        Icon::Picture(f) => frame.bg(theme.muted).child(img(f).size_full().rounded(px(5.)).object_fit(ObjectFit::Cover)),
        Icon::OfFile(f) => frame.child(nick_icon(&f.to_string_lossy(), px(28.), cx)),
        Icon::Swatch(c) => frame.bg(rgb(c)).border_1().border_color(theme.border),
        // No background, as behind the icon of a file.
        Icon::Sign(name) => frame.when(!matches!(c.body, Body::Files(_)), |d| d.bg(theme.muted)).child(icon(name).size(px(16.)).text_color(theme.muted_foreground)),
    }
    .into_any_element()
}

/// What opens a link, or the folder the files are in. None for anything else.
fn opener(c: &Content) -> Option<impl Fn() -> LaunchOutcome + Send + Sync + 'static> {
    let link = c.link().map(String::from);
    let first = match &c.body {
        Body::Files(files) => files.first().cloned(),
        _ => None,
    };
    if link.is_none() && first.is_none() {
        return None;
    }
    Some(move || match (&link, &first) {
        (Some(url), _) => crate::platform::shell::open(url),
        (None, Some(f)) if !f.exists() => LaunchOutcome::Failed(format!("{} is gone.", f.display())),
        (None, Some(f)) => crate::platform::shell::reveal(f),
        (None, None) => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{from, offers, steps, Entry, Settings, Target};
    use crate::clipboard::store;
    use crate::core::commands::Offer;
    use crate::core::content::Origin;
    use crate::core::refs::Place;
    use crate::spotlight::keys::tests::{commands, ids, keys_agree};

    fn entries() -> Vec<Entry> {
        let lines = [
            r#"{"id":"1","kind":"text","text":"\n  Hello שלום\nmore","app":"Zed","time":0,"pinned":false,"long":false,"chars":18,"files":[],"w":0,"h":0,"bytes":22,"hash":1}"#,
            r#"{"id":"2","kind":"image","w":1920,"h":1080,"app":"Blender","time":0,"pinned":false,"text":"","long":false,"chars":0,"files":[],"bytes":512,"hash":2}"#,
            r#"{"id":"3","kind":"files","files":["D:\\Renders\\a.mov","D:\\Renders\\b.mov"],"app":"Explorer","time":0,"pinned":false,"text":"","long":false,"chars":0,"w":0,"h":0,"bytes":0,"hash":3}"#,
            r#"{"id":"4","kind":"text","text":"https://example.com","app":"Google Chrome","pinned":true,"time":0,"long":false,"chars":19,"files":[],"w":0,"h":0,"bytes":19,"hash":4}"#,
        ];
        store::parse(&lines.join("\n"), std::path::Path::new(r"C:\clips")).unwrap()
    }

    #[test]
    fn a_text_is_cleaned_and_the_cloud_is_named_first() {
        use crate::core::content::Content;
        use crate::settings::{Engine, Secret};
        let all = entries();
        let clean_up = |c: &Content, cfg: &Settings| steps::for_kept().next().unwrap().1.label(c, cfg);
        let is = |label: &str| Some(label.to_string());
        let local = Settings::default();
        assert_eq!([0, 1, 2, 3].map(|i: usize| clean_up(&all[i].content, &local)), [is("Copy cleaned text"), is("Read and clean up"), None, None]);
        let text = |t: &str| Content::plain(t.into(), Origin::Unknown);
        assert_eq!([" \n", "#fa0"].map(|t| clean_up(&text(t), &local)), [None, None]);
        let auto = Settings { gemini_key: Secret("k".into()), ..Settings::default() };
        assert_eq!([" hi", "שלום"].map(|t| clean_up(&text(t), &auto)), [is("Copy cleaned text"), is("Copy cleaned text, with a cloud service")]);
        assert_eq!(clean_up(&text("hi"), &Settings { engine: Engine::Cloud, ..auto.clone() }), is("Copy cleaned text, with a cloud service"));
        // Only the start of a long one is known here.
        let mut long = text("hi");
        if let super::Body::Text(t) = &mut long.body {
            t.full = Some("x.txt".into());
        }
        assert_eq!((clean_up(&long, &auto), clean_up(&long, &local)), (is("Copy cleaned text, maybe with a cloud service"), is("Copy cleaned text")));
    }

    fn offered(e: Option<&Entry>) -> Vec<Offer> {
        offers(&commands(), &Target::new(e.cloned(), &Settings::default()))
    }

    /// The files of these entries aren't there: an offer that reads one would
    /// miss it.
    #[test]
    fn what_can_be_done_with_each_kind_of_copy() {
        let all = entries();
        let r = commands();
        for (what, e, has) in [
            ("a text", Some(&all[0]), "copy copy-plain copy-cleaned copy-shouted save pin remove next-type"),
            ("an image", Some(&all[1]), "copy copy-plain read-image copy-cleaned copy-shouted save pin remove next-type"),
            ("files", Some(&all[2]), "copy copy-plain open save pin remove next-type"),
            ("a link", Some(&all[3]), "copy copy-plain open save pin remove next-type"),
            ("nothing", None, "next-type"),
        ] {
            let offers = offered(e);
            keys_agree(&r, Place::Clipboard, &offers);
            assert_eq!(ids(&offers).iter().map(|id| id.strip_prefix("clipboard:").unwrap()).collect::<Vec<_>>().join(" "), has, "{what}");
        }
        let label = |i: usize, id: &str| offered(Some(&all[i])).into_iter().find(|o| o.meta.id == id).unwrap().label().to_string();
        assert_eq!((label(2, "clipboard:open"), label(3, "clipboard:open")), ("Show in folder".into(), "Open link".into()));
        assert_eq!((label(0, "clipboard:pin"), label(3, "clipboard:pin")), ("Keep".into(), "Unkeep".into()));
        assert_eq!(label(0, "clipboard:copy-cleaned"), "Copy cleaned text");
    }

    #[test]
    fn it_says_what_drawer_made() {
        let all = [Origin::App("Zed".into()), Origin::Unknown, Origin::Screen, Origin::Cleaned, Origin::Dictation];
        assert_eq!(all.map(|o| from(&o)), ["Zed", "", "Drawer, screen text", "Drawer, cleaned text", "Drawer, dictation"]);
    }
}
