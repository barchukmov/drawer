//! "Open with": the user's own list of programs that open what File Explorer
//! shows, and of links. Each [`Opener`] is a command like any other, with a
//! shortcut and a place in the search bar (`tray::actions::openers`).
//!
//! No program is special here. What Drawer knows of some ([`KNOWN`]) is only what
//! to fill in when one is added, and where to look for it; any other works the
//! same with its path.

use crate::base::refs::{ItemRef, ACTIONS};
use crate::bindings::Binding;
use crate::settings::{Choice, Hotkey};
use std::path::{Path, PathBuf};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL};

/// The drawer.ini key of one's line.
pub const KEY: &str = "open_with";
/// Written once the list is saved: an empty one is the user's too.
pub const SAVED_KEY: &str = "open_with_saved";

/// Where the path goes among the arguments.
pub const PATH: &str = "{path}";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Program,
    Link,
    /// A link to a Zoom meeting, or one that redirects to it: opened in the Zoom app.
    Zoom,
}

/// What a program gets of the File Explorer window in front.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gets {
    /// The selected files and folders, or the folder if none are.
    Selection,
    Folder,
}

impl Choice for Kind {
    const NAMES: &'static [(Self, &'static str)] = &[(Kind::Program, "program"), (Kind::Link, "link"), (Kind::Zoom, "zoom")];
}

impl Choice for Gets {
    const NAMES: &'static [(Self, &'static str)] = &[(Gets::Selection, "selection"), (Gets::Folder, "folder")];
}

#[derive(Clone, Debug, PartialEq)]
pub struct Opener {
    /// The command's whole id. Never changes: shortcuts and pins have it.
    pub id: String,
    /// The command's title, as the user has it. See [`Opener::title`].
    pub name: String,
    pub kind: Kind,
    /// The program's path, or its file name for one that's looked for; or the address.
    pub target: String,
    pub gets: Gets,
    /// With [`PATH`] in it. Without, the program only starts in the folder.
    pub arguments: String,
    /// What it opens where there's no File Explorer window in front.
    pub folder: String,
}

/// A program Drawer can fill in the settings of.
pub struct Known {
    pub name: &'static str,
    pub file: &'static str,
    /// Where it is: a folder an environment variable names, and what's below it.
    places: &'static [(&'static str, &'static str)],
    pub gets: Gets,
    pub arguments: &'static str,
    pub icon: &'static str,
    keywords: &'static str,
}

const EDITOR: Known = Known { name: "", file: "", places: &[], gets: Gets::Selection, arguments: PATH, icon: "code", keywords: "editor code here folder" };

pub static KNOWN: [Known; 6] = [
    Known {
        name: "Terminal",
        file: "wt.exe",
        places: &[("LOCALAPPDATA", r"Microsoft\WindowsApps\wt.exe")],
        gets: Gets::Folder,
        arguments: "-d {path}",
        icon: "square-terminal",
        keywords: "terminal windows shell console cmd powershell wt here folder",
    },
    Known { name: "VS Code", file: "Code.exe", places: &[("LOCALAPPDATA", r"Programs\Microsoft VS Code\Code.exe"), ("ProgramFiles", r"Microsoft VS Code\Code.exe")], ..EDITOR },
    // The zed.exe on PATH is its command line tool.
    Known { name: "Zed", file: "Zed.exe", places: &[("LOCALAPPDATA", r"Programs\Zed\Zed.exe"), ("ProgramFiles", r"Zed\Zed.exe")], ..EDITOR },
    Known { name: "Cursor", file: "Cursor.exe", places: &[("LOCALAPPDATA", r"Programs\cursor\Cursor.exe"), ("ProgramFiles", r"cursor\Cursor.exe")], ..EDITOR },
    Known { name: "Sublime Text", file: "sublime_text.exe", places: &[("ProgramFiles", r"Sublime Text\sublime_text.exe")], ..EDITOR },
    Known { name: "Notepad++", file: "notepad++.exe", places: &[("ProgramFiles", r"Notepad++\notepad++.exe"), ("ProgramFiles(x86)", r"Notepad++\notepad++.exe")], ..EDITOR },
];

impl Known {
    /// Where it's installed. An app's alias, which `wt.exe` is, is no file to
    /// whoever follows it.
    pub fn find(&self) -> Option<PathBuf> {
        self.places.iter().map(|(var, rest)| Path::new(&std::env::var_os(var).unwrap_or_default()).join(rest)).find(|p| p.is_absolute() && p.symlink_metadata().is_ok_and(|m| !m.is_dir()))
    }

    pub fn opener(&self, id: String) -> Opener {
        Opener { id, name: format!("Open in {}", self.name), kind: Kind::Program, target: self.file.into(), gets: self.gets, arguments: self.arguments.into(), folder: String::new() }
    }

    fn is(&self, file: &str) -> bool {
        self.file.eq_ignore_ascii_case(file)
    }
}

pub fn known(file: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.is(file))
}

const TERMINAL: &str = "action:terminal";
const ZED: &str = "action:zed";
const ZOOM: &str = "action:zoom-room";

impl Opener {
    /// The program of a file the user chose.
    pub fn program(id: String, path: &str) -> Opener {
        let path = path.trim().trim_matches('"');
        let file = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if let Some(k) = known(&file(Path::new(path))) {
            return Opener { target: path.into(), ..k.opener(id) };
        }
        Opener { name: format!("Open in {}", stem(path)), target: path.into(), ..EDITOR.opener(id) }
    }

    pub fn link(id: String, kind: Kind) -> Opener {
        let name = if kind == Kind::Zoom { "Open Zoom meeting" } else { "Open link" };
        Opener { name: name.into(), kind, target: String::new(), arguments: String::new(), ..EDITOR.opener(id) }
    }

    /// An id no other has, nor had.
    pub fn new_id(others: &[Opener]) -> String {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        (now..).map(|n| format!("action:open-{n}")).find(|id| others.iter().all(|o| o.id != *id)).unwrap_or_default()
    }

    /// The target, without the quotes of Explorer's "Copy as path".
    pub fn target(&self) -> &str {
        self.target.trim().trim_matches('"').trim()
    }

    fn file(&self) -> String {
        Path::new(self.target()).file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    pub fn known(&self) -> Option<&'static Known> {
        known(&self.file()).filter(|_| self.kind == Kind::Program)
    }

    /// What it's called: by what it opens, while the user has no name for it.
    pub fn title(&self) -> String {
        match (self.name.trim(), self.target()) {
            ("", "") => "Open".into(),
            ("", target) if self.kind == Kind::Program => format!("Open in {}", stem(target)),
            ("", target) => format!("Open {target}"),
            (name, _) => name.into(),
        }
    }

    pub fn icon(&self) -> &'static str {
        match self.kind {
            Kind::Program => self.known().map_or("app-window", |k| k.icon),
            Kind::Link => "link",
            Kind::Zoom => "video",
        }
    }

    pub fn keywords(&self) -> String {
        match self.kind {
            Kind::Program => self.known().map_or_else(|| format!("{} here folder", stem(self.target())), |k| k.keywords.into()),
            Kind::Link => "link website address".into(),
            Kind::Zoom => "zoom meeting room video call meet".into(),
        }
    }

    /// Whether it asks the program for nothing but what [`KNOWN`] has. The
    /// administrator's helper opens no other (`elevate`).
    pub fn is_plain(&self, file: &str) -> bool {
        self.known().is_some_and(|k| k.is(file) && self.arguments.trim() == k.arguments)
    }

    /// The program to start. The error says what isn't there.
    pub fn find(&self) -> Result<PathBuf, String> {
        let target = Path::new(self.target());
        if self.target().is_empty() {
            return Err(format!("{}: no program", self.title()));
        }
        // Only a name: where it's known to be, else the shell finds it.
        if target.components().count() == 1 && !target.has_root() {
            // An alias is started by its name, as anywhere in Windows.
            let real = |p: &PathBuf| !p.components().any(|c| c.as_os_str() == "WindowsApps");
            return Ok(self.known().and_then(Known::find).filter(real).unwrap_or_else(|| target.into()));
        }
        if target.symlink_metadata().is_ok_and(|m| !m.is_dir()) { Ok(target.into()) } else { Err(format!("Not found\n{}", target.display())) }
    }

    /// The arguments with these paths in them. None at all without a path to
    /// go where one is asked for.
    pub fn arguments_for(&self, paths: &[String]) -> String {
        let arguments = self.arguments.trim();
        if arguments.contains(PATH) && paths.is_empty() {
            return String::new();
        }
        // A backslash at the end would escape the closing quote.
        let quoted: Vec<String> = paths.iter().map(|p| format!("\"{p}{}\"", if p.ends_with('\\') { "." } else { "" })).collect();
        arguments.replace(PATH, &quoted.join(" "))
    }

    /// An `open_with=` value: `<id>\t<name>\t<kind>\t<target>\t<gets>\t<arguments>\t<folder>`.
    pub fn parse(v: &str) -> Option<Opener> {
        let mut f = v.split('\t').map(str::trim);
        let (id, name, kind, target, gets) = (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
        // Empty ones at the end are lost with the line's own spaces.
        let (arguments, folder) = (f.next().unwrap_or(""), f.next().unwrap_or(""));
        // As the registry has it: one it refuses would be there without a command.
        if !id.starts_with("action:") || id.contains(',') {
            return None;
        }
        Some(Opener { id: id.into(), name: name.into(), kind: Kind::named(kind)?, target: target.into(), gets: Gets::named(gets)?, arguments: arguments.into(), folder: folder.into() })
    }

    pub fn format(&self) -> String {
        [&self.id, &self.name, self.kind.name(), &self.target, self.gets.name(), &self.arguments, &self.folder].map(|s| s.replace(['\t', '\n', '\r'], " ")).join("\t")
    }
}

/// "Blender" of `C:\...\blender.exe`.
fn stem(path: &str) -> String {
    let stem = Path::new(path).file_stem().unwrap_or_default().to_string_lossy();
    let mut rest = stem.chars();
    rest.next().map_or(String::new(), |c| c.to_uppercase().chain(rest).collect())
}

/// What there is until the user's own list is saved.
pub fn first() -> Vec<Opener> {
    vec![KNOWN[0].opener(TERMINAL.into())]
}

/// The keys of those there were always.
pub fn first_keys(list: &[Opener]) -> Vec<Binding> {
    let key = |o: &Opener| Some(Hotkey { mods: MOD_CONTROL | MOD_ALT, vk: [(TERMINAL, 'T'), (ZED, 'Z')].iter().find(|(id, _)| *id == o.id)?.1 as u32 });
    list.iter().filter_map(|o| Some(Binding { hotkey: key(o)?, item: item(o) })).collect()
}

pub fn item(o: &Opener) -> ItemRef {
    ItemRef { source: ACTIONS.into(), id: o.id.clone(), title: o.title() }
}

/// What a file from before the list said: Terminal, Zed and a Zoom room were
/// commands of their own, with a setting each.
#[derive(Default)]
pub struct Older {
    pub terminal_folder: String,
    pub zed_exe: String,
    pub zoom_room: String,
}

impl Older {
    /// The same commands, under the same ids.
    pub fn list(self) -> Vec<Opener> {
        let mut list = first();
        list[0].folder = self.terminal_folder;
        let mut zed = known("Zed.exe").expect("Zed is known").opener(ZED.into());
        if !self.zed_exe.is_empty() {
            zed.target = self.zed_exe;
        }
        list.push(zed);
        if !self.zoom_room.is_empty() {
            list.push(Opener { name: "Open my Zoom room".into(), target: self.zoom_room, ..Opener::link(ZOOM.into(), Kind::Zoom) });
        }
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_comes_back_as_it_was() {
        let zed = known("zed.EXE").unwrap().opener("action:zed".into());
        let own = Opener { name: "Look at it".into(), arguments: "--new {path} -x".into(), folder: r"D:\pictures".into(), gets: Gets::Folder, ..Opener::program("action:open-1".into(), r#""C:\Program Files\Viewer\viewer.exe""#) };
        for o in [zed, own, Opener { target: "https://a.b/?c=d".into(), ..Opener::link("action:open-2".into(), Kind::Link) }, Opener::link("action:open-3".into(), Kind::Zoom)] {
            assert_eq!(Opener::parse(&o.format()), Some(o));
        }
        for bad in ["", "action:x", "zed\tZed\tprogram\tZed.exe\tselection\t{path}\t", "action:a,b\tZed\tprogram\tZed.exe\tselection\t{path}\t", "action:x\tZed\tgame\tZed.exe\tselection\t{path}\t"] {
            assert_eq!(Opener::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_paths_go_where_the_arguments_say() {
        let paths = |p: &[&str]| p.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        let with = |arguments: &str| Opener { arguments: arguments.into(), ..KNOWN[0].opener("action:x".into()) };
        assert_eq!(with("-d {path}").arguments_for(&paths(&[r"C:\"])), r#"-d "C:\.""#);
        assert_eq!(with("{path}").arguments_for(&paths(&[r"C:\a b", r"C:\c.txt"])), r#""C:\a b" "C:\c.txt""#);
        assert_eq!(with("-d {path}").arguments_for(&[]), "");
        assert_eq!(with("--here").arguments_for(&paths(&[r"C:\a"])), "--here");
    }

    #[test]
    fn a_program_has_a_name_whatever_it_is() {
        let of = |path: &str| Opener::program("action:x".into(), path);
        assert_eq!(of(r"C:\x\blender.exe").title(), "Open in Blender");
        let code = of(r"D:\portable\code.exe");
        assert_eq!((code.title().as_str(), code.target.as_str(), code.icon()), ("Open in VS Code", r"D:\portable\code.exe", "code"));
        assert_eq!(Opener { name: " ".into(), ..of(r"C:\x\blender.exe") }.title(), "Open in Blender");
        assert!(of(r"C:\gone\x.exe").find().unwrap_err().contains(r"C:\gone\x.exe"));
        // Only as it's known does the administrator's helper open it.
        assert!(KNOWN[0].opener("x".into()).is_plain("wt.exe"));
        assert!(!Opener { arguments: "-d {path} cmd".into(), ..KNOWN[0].opener("x".into()) }.is_plain("wt.exe"));
    }

    #[test]
    fn a_new_id_is_nobodys() {
        let one = Opener::link(Opener::new_id(&[]), Kind::Link);
        assert_ne!(Opener::new_id(std::slice::from_ref(&one)), one.id);
    }
}
