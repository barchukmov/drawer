//! What Drawer can do, each of which the user can turn off (Settings → Features).
//!
//! One that's off keeps its settings, shortcuts and saved things for when it's on
//! again. Until then its commands are nowhere (`core::registry` leaves them out),
//! other programs get its keys, and it has no page in Settings. A new one is an
//! entry here, a page, and its commands in [`has`].

use crate::base::messages::Page;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    Search,
    History,
    Saved,
    Dictation,
    Language,
    Cleanup,
    Ocr,
    Screenshots,
    OpenWith,
    Zip,
    Downloads,
    Convert,
}

use Feature::*;

impl Feature {
    /// In the order Settings lists them. Those of its pages.
    pub const ALL: [Feature; 12] = [Search, History, Saved, Dictation, Language, Cleanup, Ocr, Screenshots, OpenWith, Zip, Downloads, Convert];

    /// In drawer.ini: don't change one.
    pub fn name(self) -> &'static str {
        match self {
            Search => "search",
            History => "history",
            Saved => "saved",
            Dictation => "dictation",
            Language => "language",
            Cleanup => "cleanup",
            Ocr => "ocr",
            Screenshots => "screenshots",
            OpenWith => "open-with",
            Zip => "zip",
            Downloads => "downloads",
            Convert => "convert",
        }
    }

    pub fn page(self) -> Page {
        match self {
            Search => Page::Search,
            History => Page::History,
            Saved => Page::Saved,
            Dictation => Page::Dictation,
            Language => Page::Language,
            Cleanup => Page::Refinement,
            Ocr => Page::Ocr,
            Screenshots => Page::Screenshots,
            OpenWith => Page::OpenWith,
            Zip => Page::Zip,
            Downloads => Page::Downloads,
            Convert => Page::Convert,
        }
    }

    /// None for a page that's always there.
    pub fn of_page(page: Page) -> Option<Feature> {
        Self::ALL.into_iter().find(|f| f.page() == page)
    }
}

/// The names of those that are off, as the file has them.
pub fn print(off: &[Feature]) -> String {
    off.iter().map(|f| f.name()).collect::<Vec<_>>().join(",")
}

/// One that this version doesn't have is left out.
pub fn read(off: &str) -> Vec<Feature> {
    let named = |f: &Feature| off.split(',').any(|n| n.trim().eq_ignore_ascii_case(f.name()));
    Feature::ALL.into_iter().filter(named).collect()
}

/// Whether there is what has this id (a command, a saved item) with only these
/// features on. `listed`: it's of the user's own list of what to open with.
pub fn has(id: &str, listed: bool, on: impl Fn(Feature) -> bool) -> bool {
    if listed {
        return on(OpenWith);
    }
    match id {
        "action:search-bar" => on(Search),
        "action:clipboard" => on(History),
        "action:dictate" | "action:dictations" => on(Dictation),
        "action:layout-swap" | "action:caps-swap" => on(Language),
        "action:clean-selection" => on(Cleanup),
        "action:ocr" => on(Ocr),
        "action:ocr-clean" => on(Ocr) && on(Cleanup),
        "action:screenshot" => on(Screenshots),
        "action:7zip" => on(Zip),
        "action:convert" => on(Convert),
        "search:convert" => on(Search) && on(Convert),
        "search:copy-cleaned" => on(Search) && on(Cleanup),
        "clipboard:copy-cleaned" => on(History) && on(Cleanup),
        "clipboard:read-image" => on(History) && on(Ocr),
        "clipboard:save" => on(History) && on(Saved),
        // Of the window, which shows dictations too.
        "clipboard:next-type" => on(History) || on(Dictation),
        _ => match id.split(':').next() {
            Some("search") => on(Search),
            Some("clipboard") => on(History),
            Some("dictation") => on(Dictation),
            Some("saved") => on(Saved),
            Some("pattern") => on(Downloads),
            _ => true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_has_their_names() {
        assert_eq!(read(&print(&Feature::ALL)), Feature::ALL);
        assert_eq!((read(""), print(&[])), (vec![], String::new()));
        assert_eq!(read("zip, Teleport,HISTORY"), [History, Zip]);
    }

    #[test]
    fn each_has_a_page_of_its_own_in_the_same_order() {
        let pages: Vec<_> = Page::ALL.into_iter().filter_map(Feature::of_page).collect();
        assert_eq!(pages, Feature::ALL);
    }
}
