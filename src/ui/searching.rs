//! What a window with a search in it does the same as the others: it begins one
//! (`search::session`), hears what's found, and helps a source that couldn't
//! answer. The search bar, the item picker of Settings and Convert are those.

use crate::base::notices::Problem;
use crate::core::commands::{Act, After, Offer};
use crate::search::item::Kinds;
use crate::search::session::{Asked, Session, Step};
use crate::spotlight::{keys, sources};
use futures::StreamExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::Sizable as _;
use gpui_kit::*;

pub trait Searcher: Sized + 'static {
    /// What a key asks of the top result.
    type Press: 'static;

    fn session(&mut self) -> &mut Session<Self::Press>;
    /// Does what the session says comes next.
    fn step(&mut self, step: Step<Self::Press>, window: &mut Window, cx: &mut Context<Self>);
    /// What would help was done, or not. Not told once it doesn't matter.
    fn mended(&mut self, result: Result<After, Problem>, window: &mut Window, cx: &mut Context<Self>);

    /// Searches for this, in place of the search under way: that ends once what's
    /// given is in the place of the last one.
    #[must_use]
    fn find(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) -> Option<Task<()>> {
        let (step, asked) = self.session().search(text);
        self.step(step, window, cx);
        Some(hear(asked?, window, cx))
    }

    /// The same for files of some kinds ([`Session::browse`]).
    #[must_use]
    fn browse(&mut self, text: String, kinds: Kinds, typing: bool, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let asked = self.session().browse(text, kinds, typing);
        hear(asked, window, cx)
    }

    /// Does what would help the source that couldn't answer (start its program,
    /// say). The results that are there stay in use. Whether there's any such.
    fn mend(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((Offer { meta, act: Act::Work(work), .. }, what)) = self.session().mend() else { return false };
        let done = keys::work(&meta, work);
        cx.spawn_in(window, async move |this, cx| {
            let result = done.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.session().mended(what) {
                    this.mended(result, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        true
    }

    fn fix_button(&self, fix: &Offer, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("fix").xsmall().outline().label(fix.label().to_string()).tooltip(fix.meta.subtitle.clone());
        // The query keeps the focus.
        let button = button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| _ = this.mend(window, cx)));
        div().flex_shrink_0().on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default()).child(button).into_any_element()
    }
}

/// Does a search, and tells its window what's found.
fn hear<S: Searcher>(asked: Asked, window: &mut Window, cx: &mut Context<S>) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        let mut found = asked.run(sources::now, cx.background_executor().clone());
        while let Some(found) = found.next().await {
            let heard = this.update_in(cx, |this, window, cx| {
                let step = this.session().arrived(found);
                this.step(step, window, cx);
            });
            if heard.is_err() {
                return; // the window is gone
            }
        }
    })
}

/// What's under the results.
pub struct Bottom<'a> {
    pub says: Option<String>,
    /// What the keys do: only if there's nothing to say.
    pub hints: bool,
    /// What would help. It's beside either of the others, never in place of one.
    pub fix: Option<&'a Offer>,
}

/// `says`: what the window itself has to say. `warning`: what the search does.
/// `busy`: the box is for something else now, a name or a shortcut.
pub fn bottom<W>(session: &Session<W>, says: Option<String>, warning: Option<String>, busy: bool) -> Bottom<'_> {
    let says = says.or_else(|| session.is_mending().then(|| "One moment…".into())).or(warning);
    Bottom { hints: says.is_none(), says, fix: session.fix().filter(|_| !busy) }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::bottom;
    use crate::core::commands::{Act, After, Offer};
    use crate::search::fake::{commands, Clock, Fake};
    use crate::search::registry::Sources;
    use crate::search::session::{Eligible, Session};
    use crate::search::source::{Unanswered, OPEN};
    use futures::StreamExt as _;
    use std::sync::Arc;

    /// Everything is off, and an app matches: Enter opens the app, so the button is
    /// the only way to it.
    #[test]
    fn what_would_help_is_beside_the_warning_and_the_keys() {
        let fix = Offer { meta: commands().find(OPEN).unwrap().meta, label: Some("Start it".into()), act: Act::Work(Arc::new(|| Ok(After::Changed))) };
        let mut session = Session::<()>::new(9, Eligible::All);
        let asked = session.search("notes".into()).1.unwrap();
        let off = Unanswered { text: "It's off.".into(), fix: Some(fix) };
        let sources = Sources::new([Fake::new("apps").finds(&["Notes"]).source(), Fake::new("files").fails(off).source()]);
        let clock = Clock::default();
        let mut found = asked.run(move || sources, clock.clone());
        while let Some(f) = clock.run(found.next()) {
            session.arrived(f);
        }
        let warning = || Some(session.says().join(" "));
        for (own, warning, says, hints) in [(None, warning(), Some("It's off."), false), (Some("No."), warning(), Some("No."), false), (None, None, None, true)] {
            let b = bottom(&session, own.map(String::from), warning, false);
            assert_eq!((b.says.as_deref(), b.hints), (says, hints));
            assert_eq!(b.fix.map(|f| f.label()), Some("Start it"), "{says:?}");
        }
        assert!(bottom(&session, None, warning(), true).fix.is_none()); // a name is typed
        let (_, what) = session.mend().unwrap();
        let b = bottom(&session, None, Some("It's off.".into()), false);
        assert_eq!((b.says.as_deref(), b.fix.is_none()), (Some("One moment…"), true));
        session.mended(what);
        assert!(bottom(&session, None, None, false).fix.is_some());
    }
}
