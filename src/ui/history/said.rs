//! What the History has of a dictation: its commands, and how its row and its
//! preview look, with the corrected and the raw text.

use super::pane::History;
use super::Row as HistoryRow;
use crate::core::commands::{After, Offer};
use crate::dictation::{ask, store::{Entry, State}, Do};
use crate::icons::icon;
use crate::spotlight::keys::{self, key, Can, Row};
use crate::spotlight::views::ago;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex, ActiveTheme as _};
use gpui_kit::*;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

/// Of a text, only so much is drawn in the preview.
const SHOWN_CHARS: usize = 20_000;

/// The cleaned-up text, or the raw one if there's none. Empty if neither.
pub fn best(e: &Entry) -> &str {
    if e.text.trim().is_empty() { e.raw.trim() } else { e.text.trim() }
}

/// An entry's name in the list, and whether it's its own words (else it's
/// drawn muted).
pub fn title(e: &Entry) -> (String, bool) {
    match best(e).lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) => (line.chars().take(200).collect(), true),
        None if e.state == State::Working => ("Transcribing…".into(), false),
        None if e.state == State::Cancelled => ("Canceled".into(), false),
        None => ("No text".into(), false),
    }
}

/// A recording's length, as 0:42 or 1:02:03.
fn length(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

fn words(text: &str) -> String {
    let n = text.split_whitespace().count();
    format!("{n} word{}", if n == 1 { "" } else { "s" })
}

/// One text of the preview, and what its copy button asks for.
#[derive(Debug, PartialEq)]
struct Section<'a> {
    label: &'static str,
    text: &'a str,
    copy: Do,
}

/// The texts to show, and what to say about them.
fn sections(e: &Entry) -> (Vec<Section<'_>>, Option<String>) {
    let (text, raw) = (e.text.trim(), e.raw.trim());
    let mut shown = Vec::new();
    if !text.is_empty() {
        shown.push(Section { label: "Cleaned up", text, copy: Do::Copy });
    }
    // The same twice says nothing: once is enough.
    let same = !text.is_empty() && text == raw;
    if !raw.is_empty() && !same {
        shown.push(Section { label: "Original", text: raw, copy: Do::CopyRaw });
    }
    let note = match &e.state {
        State::Working => Some("Transcribing…".into()),
        State::Failed(why) => Some(crate::base::redact::text(why)),
        State::Cancelled => Some("Canceled".into()),
        State::Done if same => Some("Already clean".into()),
        State::Done if shown.is_empty() => Some("No text".into()),
        State::Done => None,
    };
    (shown, note)
}

/// What the commands are for: the selected dictation.
pub struct Target {
    entry: Entry,
    /// Its recording is.
    playing: bool,
}

impl Target {
    pub fn new(entry: Entry, playing: bool) -> Target {
        Target { entry, playing }
    }

    fn asks(&self, what: Do, then: After) -> Can {
        let id = self.entry.id.clone();
        Can::work(move || {
            ask(what, &id)?;
            Ok(then)
        })
    }

    /// Whether it's still being made into text: the tray refuses changes to it.
    fn working(&self) -> bool {
        self.entry.state == State::Working
    }
}

pub const COPY: &str = "dictation:copy";
pub const COPY_RAW: &str = "dictation:copy-raw";
pub const AGAIN: &str = "dictation:again";
pub const PLAY: &str = "dictation:play";
pub const KEEP: &str = "dictation:keep";
pub const REMOVE: &str = "dictation:remove";

/// The window goes after a copy: the text is wanted in the one below it.
pub static ROWS: [Row<Target>; 6] = [
    Row {
        id: COPY,
        title: "Copy",
        subtitle: "The cleaned-up text, or the original if there's none",
        keywords: "use again",
        icon: "copy",
        key: key(0, VK_RETURN),
        late: false,
        offer: |t| (!best(&t.entry).is_empty()).then(|| t.asks(Do::Copy, After::Hide)),
    },
    Row {
        id: COPY_RAW,
        title: "Copy the original text",
        subtitle: "As it was heard, before it was cleaned up",
        keywords: "raw uncorrected",
        icon: "file-text",
        key: key(MOD_SHIFT, VK_RETURN),
        late: false,
        offer: |t| (!t.entry.raw.trim().is_empty()).then(|| t.asks(Do::CopyRaw, After::Hide)),
    },
    Row {
        id: PLAY,
        title: "Play the recording",
        subtitle: "Or stop it",
        keywords: "listen hear sound audio stop",
        icon: "play",
        key: key(MOD_CONTROL, VK_SPACE),
        late: false,
        offer: |t| Some(if t.playing { Can::host().called("Stop") } else { Can::host() }),
    },
    Row {
        id: AGAIN,
        title: "Transcribe again",
        subtitle: "From the recording",
        keywords: "retry redo repeat",
        icon: "refresh-cw",
        key: key(MOD_CONTROL, VK_R),
        late: false,
        offer: |t| (!t.working()).then(|| t.asks(Do::Again, After::Changed)),
    },
    Row {
        id: KEEP,
        title: "Pin",
        subtitle: "Never cleared, however many come after it",
        keywords: "keep unkeep unpin favorite save hold",
        icon: "pin",
        key: key(MOD_CONTROL, VK_P),
        late: true,
        offer: |t| {
            let (what, label) = if t.entry.kept { (Do::Unkeep, "Unpin") } else { (Do::Keep, "Pin") };
            Some(t.asks(what, After::Changed).called(label))
        },
    },
    Row {
        id: REMOVE,
        title: "Delete",
        subtitle: "The text and its recording",
        keywords: "remove forget",
        icon: "x",
        key: key(0, VK_DELETE),
        late: false,
        offer: |t| (!t.working()).then(|| t.asks(Do::Remove, After::Changed)),
    },
];

fn when(e: &Entry) -> Option<SystemTime> {
    (e.time > 0).then(|| UNIX_EPOCH + Duration::from_secs(e.time))
}

/// The line under its title: where it was dictated, when, and how long it is.
pub fn below(e: &Entry) -> Vec<String> {
    vec![e.app.clone(), when(e).map(ago).unwrap_or_default(), length(e.ms)]
}

/// What the preview says it is.
pub fn about(e: &Entry) -> String {
    if best(e).is_empty() { length(e.ms) } else { format!("{} · {}", length(e.ms), words(best(e))) }
}

pub fn lead(e: &Entry, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let sign = if matches!(e.state, State::Failed(_)) { "triangle-alert" } else { "mic" };
    let lead = div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().rounded(px(5.)).bg(theme.muted);
    lead.child(icon(sign).size(px(16.)).text_color(theme.muted_foreground)).into_any_element()
}

/// The preview's content, in `body`. `copied`: the command of the small copy
/// button that did its work last.
pub fn preview(row: &HistoryRow, e: &Entry, offers: &[Offer], copied: Option<&str>, body: Stateful<Div>, cx: &mut Context<History>) -> Stateful<Div> {
    let (texts, note) = sections(e);
    let mut column = v_flex().w_full().gap_4();
    if let Some(note) = note {
        column = column.child(div().w_full().text_xs().text_color(cx.theme().muted_foreground).child(note));
    }
    for s in &texts {
        column = column.child(section(row, s, offers, copied, cx));
    }
    body.overflow_y_scroll().child(column)
}

/// A labelled text with its own copy button, after which the window stays.
fn section(row: &HistoryRow, s: &Section, offers: &[Offer], copied: Option<&str>, cx: &mut Context<History>) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let (accent, muted) = (theme.primary, theme.muted_foreground);
    let command = if s.copy == Do::CopyRaw { COPY_RAW } else { COPY };
    let done = copied == Some(command);
    let button = offers.iter().find(|o| o.meta.id == command).map(|offer| {
        let name = offer.label();
        let tip = SharedString::from(keys::hint(command).map_or(name.to_string(), |keys| format!("{name} ({keys} closes too)")));
        let (offer, row) = (offer.clone(), row.clone());
        div()
            .id(s.label)
            .p_1()
            .rounded(px(6.))
            .hover(|s| s.bg(accent.opacity(0.12)))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .child(icon(if done { "check" } else { "copy" }).size(px(14.)).text_color(muted))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.press(&row, &offer, true, window, cx)))
    });
    v_flex()
        .w_full()
        .gap_1()
        .child(h_flex().gap_2().items_center().child(div().flex_1().text_xs().text_color(muted).child(s.label)).children(button))
        .child(div().w_full().child(s.text.chars().take(SHOWN_CHARS).collect::<String>()))
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{length, sections, title, words, Do, Entry, State, Target, ROWS};
    use crate::core::commands::Offer;
    use crate::core::refs::Place;
    use crate::spotlight::keys::{self, tests::{commands, ids, keys_agree}};

    fn entry(raw: &str, text: &str, app: &str, state: State) -> Entry {
        Entry { raw: raw.into(), text: text.into(), app: app.into(), state, ..Entry::default() }
    }

    fn offered(entry: &Entry, playing: bool) -> Vec<Offer> {
        keys::offers(&commands(), &ROWS, &Target { entry: entry.clone(), playing })
    }

    #[test]
    fn what_can_be_done_with_each_dictation() {
        let r = commands();
        let all = vec!["copy", "copy-raw", "play", "again", "keep", "remove"];
        for (what, e, has) in [
            ("done", entry("um yes", "Yes.", "", State::Done), all.clone()),
            ("not corrected", entry("yes", " ", "", State::Done), all.clone()),
            ("failed with a text", entry("yes", "", "", State::Failed("No key.".into())), all),
            ("failed", entry("", "", "", State::Failed("No model.".into())), vec!["play", "again", "keep", "remove"]),
            ("empty", entry(" ", "\n", "", State::Done), vec!["play", "again", "keep", "remove"]),
            ("cancelled", entry("", "", "", State::Cancelled), vec!["play", "again", "keep", "remove"]),
            ("working", entry("", "", "", State::Working), vec!["play", "keep"]),
            ("working again", entry("um yes", "Yes.", "", State::Working), vec!["copy", "copy-raw", "play", "keep"]),
        ] {
            let offers = offered(&e, false);
            keys_agree(&r, Place::Dictation, &offers);
            assert_eq!(ids(&offers).iter().map(|id| id.strip_prefix("dictation:").unwrap()).collect::<Vec<_>>(), has, "{what}");
        }
        let play = |playing| offered(&entry("a", "", "", State::Done), playing).into_iter().find(|o| o.meta.id == "dictation:play").unwrap().label().to_string();
        assert_eq!((play(false), play(true)), ("Play the recording".into(), "Stop".into()));
        let keep = |kept| offered(&Entry { kept, ..entry("a", "", "", State::Done) }, false).into_iter().find(|o| o.meta.id == super::KEEP).unwrap().label().to_string();
        assert_eq!((keep(false), keep(true)), ("Pin".into(), "Unpin".into()));
    }

    #[test]
    fn titles() {
        assert_eq!(title(&entry("raw", "\n  Clean.\nmore", "", State::Done)), ("Clean.".into(), true));
        assert_eq!(title(&entry("raw words", " ", "", State::Working)), ("raw words".into(), true));
        assert_eq!(title(&entry("", "", "", State::Working)), ("Transcribing…".into(), false));
        assert_eq!(title(&entry("", "", "", State::Failed("no".into()))), ("No text".into(), false));
        assert_eq!(title(&entry("", "", "", State::Cancelled)), ("Canceled".into(), false));
    }

    #[test]
    fn lengths_and_word_counts() {
        assert_eq!([0, 42_000, 61_499, 61_500, 3_723_000].map(length), ["0:00", "0:42", "1:01", "1:02", "1:02:03"]);
        assert_eq!([words(""), words("one"), words(" two\nwords ")], ["0 words", "1 word", "2 words"]);
    }

    #[test]
    fn what_the_preview_shows() {
        let shown = |raw, text, state| {
            let e = entry(raw, text, "", state);
            let (texts, note) = sections(&e);
            (texts.iter().map(|s| (s.label, s.copy)).collect::<Vec<_>>(), note)
        };
        let both = vec![("Cleaned up", Do::Copy), ("Original", Do::CopyRaw)];
        let raw = vec![("Original", Do::CopyRaw)];
        assert_eq!(shown("um yes", "Yes.", State::Done), (both, None));
        assert_eq!(shown("Yes.", "Yes. ", State::Done), (vec![("Cleaned up", Do::Copy)], Some("Already clean".into())));
        assert_eq!(shown("yes", "", State::Done), (raw.clone(), None));
        assert_eq!(shown("yes", "", State::Failed("No key.".into())), (raw, Some("No key.".into())));
        assert_eq!(shown("", "", State::Working), (vec![], Some("Transcribing…".into())));
        assert_eq!(shown("", "", State::Cancelled), (vec![], Some("Canceled".into())));
    }
}
