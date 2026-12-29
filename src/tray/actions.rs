//! What Drawer's own commands do. What each is called, its key and how it runs
//! are in `crate::actions`, below: more goes by that than by this.

use crate::actions::{self, Do};
use crate::base::messages::Mode;
use crate::base::notices::Problem;
use crate::core::commands::{Ctx, Run};
use crate::core::registry::Registry;
use crate::features::layout;
use crate::openers::Opener;
use crate::platform::shell::LaunchOutcome;
use crate::{dictation, jobs, spotlight};
use std::sync::Arc;

/// As each process starts.
pub fn register(to: &Registry) {
    actions::register(to, run);
}

/// At first, and whenever the user changed them.
pub fn openers(to: &Registry, list: &[Opener]) {
    actions::openers(to, list, |o| Run::Launch(Arc::new(move |c| jobs::open_with(c, &o))));
}

fn run(what: Do) -> Run {
    match what {
        Do::LayoutSwap => job(|c| layout::lang_swap(c).map_err(Into::into)),
        Do::CapsSwap => job(|c| layout::caps_swap(c).map_err(Into::into)),
        Do::CleanSelection => job(jobs::clean),
        Do::Ocr => job(jobs::snip_text),
        Do::OcrClean => job(jobs::snip_text_clean),
        Do::Screenshot => job(jobs::screenshot),
        Do::Dictate => job(dictation::toggle),
        Do::Dictations => job(|_| show(Mode::Dictations)),
        Do::SevenZip => launch(jobs::seven_zip),
        Do::Convert => job(|_| Ok(spotlight::convert()?)),
        Do::SearchBar => job(jobs::search_bar),
        Do::History => job(|_| show(Mode::History)),
        Do::Settings => job(jobs::open_settings),
    }
}

fn job(f: fn(&Ctx) -> Result<(), Problem>) -> Run {
    Run::Job(Arc::new(f))
}

fn launch(f: fn(&Ctx) -> Result<LaunchOutcome, Problem>) -> Run {
    Run::Launch(Arc::new(f))
}

/// Shows the search window in this mode, or hides it if it shows that already.
fn show(mode: Mode) -> Result<(), Problem> {
    Ok(spotlight::toggle_mode(mode)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::commands::{Does, How};

    /// Launches are run on a thread of their own, and only they.
    #[test]
    fn each_runs_as_it_is_described() {
        let r = Registry::default();
        register(&r);
        for c in r.all() {
            let Does::Global { how, run, .. } = &c.does else { panic!("{}", c.meta.id) };
            assert_eq!(matches!(run, Run::Launch(_)), *how == How::Launch, "{}", c.meta.id);
        }
    }
}
