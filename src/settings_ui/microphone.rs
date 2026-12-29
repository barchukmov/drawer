//! Which microphone dictation records, and whether it hears anything.

use super::fields::looked;
use super::{cfg, update};
use crate::dictation::{self, Device, Mic};
use gpui_kit::component::{
    button::Button,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    setting::{SettingField, SettingItem},
    ActiveTheme as _,
};
use gpui_kit::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TITLE: &str = "Microphone";
const LONGEST: Duration = Duration::from_secs(60);
/// As often as the recording has news.
const TICK: Duration = Duration::from_millis(50);
/// A Bluetooth headset takes a while before it gives anything.
const SILENT_AFTER: Duration = Duration::from_millis(1500);

#[derive(Clone, PartialEq)]
struct Found {
    default: Option<String>,
    all: Vec<Device>,
}

fn look() -> Found {
    Found { default: dictation::default_name(), all: dictation::devices() }
}

/// What there is to choose, each with its id, and what the chosen one is called.
fn choices(found: &Found, chosen: &str, name_of: impl Fn(&str) -> String) -> (Vec<(String, String)>, String) {
    let default = found.default.as_ref().map_or("Windows default".into(), |name| format!("Windows default: {name}"));
    let mut all = vec![(String::new(), default)];
    all.extend(found.all.iter().map(|d| (d.id.clone(), d.name.clone())));
    if !all.iter().any(|(id, _)| id == chosen) {
        all.push((chosen.into(), format!("Not connected: {}", name_of(chosen))));
    }
    let now = all.iter().find(|(id, _)| id == chosen).map(|(_, name)| name.clone()).unwrap_or_default();
    (all, now)
}

pub fn choose() -> SettingItem {
    SettingItem::new(
        TITLE,
        SettingField::render(|_, _, cx| {
            let chosen = cfg(cx).microphone.clone();
            let (all, now) = match looked(TITLE, look, cx) {
                Some(found) => choices(&found, &chosen, dictation::name_of),
                None => Default::default(),
            };
            Button::new("microphone").outline().accessibility_label(format!("{TITLE}: {now}")).child(div().max_w_96().truncate().child(now)).dropdown_caret(true).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                all.iter().fold(menu, |menu, (id, name)| {
                    let new = id.clone();
                    menu.item(PopupMenuItem::new(name.clone()).checked(*id == chosen).on_click(move |_, _, cx| {
                        let new = new.clone();
                        update(cx, move |s| s.microphone = new.clone());
                    }))
                })
            })
        }),
    )
    .keywords(["input", "device", "headset"])
}

/// A test under way. Dropped with its row, so leaving the page ends it.
struct Running {
    mic: Mic,
    ended: Arc<AtomicBool>,
    since: Instant,
    _tick: Task<()>,
}

#[derive(Default)]
struct Test {
    running: Option<Running>,
    problem: Option<String>,
}

impl Test {
    fn start(&mut self, cx: &mut Context<Self>) {
        (self.running, self.problem) = (None, None);
        let ended = Arc::new(AtomicBool::new(false));
        let tell = ended.clone();
        let opened = Mic::open(&cfg(cx).microphone, LONGEST, move |news| {
            if let dictation::News::Ended = news {
                tell.store(true, Ordering::SeqCst);
            }
        });
        match opened {
            Ok(mic) => {
                let _tick = cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(TICK).await;
                    if this.update(cx, Self::tick).is_err() {
                        break;
                    }
                });
                self.running = Some(Running { mic, ended, since: Instant::now(), _tick });
            }
            Err(e) => self.problem = Some(e),
        }
        cx.notify();
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let Some(running) = &self.running else { return };
        if running.ended.load(Ordering::SeqCst) {
            if let Some(Err(why)) = self.running.take().map(|r| r.mic.finish()) {
                self.problem = Some(match why {
                    dictation::Failure::NotConnected(_) => "Not connected".into(), // the row above names it
                    why => crate::base::notices::Problem::from(why).text,
                });
            }
        } else if running.mic.device() != cfg(cx).microphone {
            return self.start(cx); // another was chosen meanwhile
        }
        cx.notify();
    }
}

pub fn test() -> SettingItem {
    SettingItem::new(
        "Test microphone",
        SettingField::render(|_, window, cx| {
            let state = window.use_keyed_state("microphone-test", cx, |_, _| Test::default());
            let test = state.read(cx);
            let running = test.running.is_some();
            let says = match &test.running {
                Some(r) if !r.mic.has_sound() && r.since.elapsed() > SILENT_AFTER => Some("No sound".into()),
                Some(_) => None,
                None => test.problem.clone(),
            };
            let theme = cx.theme();
            let shown = match says {
                Some(says) => div().text_sm().text_color(theme.danger).child(crate::base::redact::text(&says)).into_any_element(),
                None if running => {
                    let loud = div().h_full().rounded_full().bg(theme.primary).w(relative(dictation::loudness()));
                    div().w_40().h_2().rounded_full().overflow_hidden().bg(theme.muted).child(loud).into_any_element()
                }
                None => div().into_any_element(),
            };
            let press = Button::new("microphone-test").outline().label(if running { "Stop" } else { "Test" }).on_click(move |_, _, cx| {
                state.update(cx, |t, cx| {
                    if t.running.take().is_none() {
                        t.start(cx);
                    }
                    cx.notify();
                });
            });
            h_flex().gap_3().items_center().child(shown).child(press)
        }),
    )
    .keywords(["level", "sound", "loudness"])
}

#[cfg(test)]
mod tests {
    // Not all: GPUI has a `test` of its own.
    use super::{choices, Device, Found};

    #[test]
    fn the_chosen_one_is_listed_also_while_unplugged() {
        let found = Found { default: Some("Line in".into()), all: vec![Device { id: "a".into(), name: "Line in".into() }, Device { id: "b".into(), name: "Array".into() }] };
        let now = |chosen: &str| {
            let (all, now) = choices(&found, chosen, |_| "Headset".into());
            (all.len(), now)
        };
        assert_eq!(now(""), (3, "Windows default: Line in".into()));
        assert_eq!(now("b"), (3, "Array".into()));
        assert_eq!(now("c"), (4, "Not connected: Headset".into()));
        assert_eq!(choices(&Found { default: None, all: vec![] }, "", |_| unreachable!()).1, "Windows default");
    }
}
