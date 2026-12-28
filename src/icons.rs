//! The icons our GPUI windows can draw. gpui-kit's `Assets` embeds only the
//! ~100 icons its own components use; any other Lucide name loads nothing
//! and draws blank. So every icon we use outside that set is listed here.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::SystemTime;

gpui_kit::assets::icon_assets!(
    Extra,
    [
        // spotlight
        AppWindow,
        Code,
        FolderSearch,
        Keyboard,
        Languages,
        TextSearch,
        WandSparkles,
        FileArchive,
        FileCode,
        FileImage,
        FileMusic,
        FileSpreadsheet,
        FileVideoCamera,
        FolderHeart,
        Pin,
        RotateCcw,
        Shield,
        ListOrdered,
        Tag,
        // clipboard history
        Bookmark,
        ClipboardList,
        Link,
        // dictation and screen capture
        Mic,
        Play,
        Pause,
        RefreshCw,

        Camera,
        // Zoom room
        Video,
        // patterns
        Download,
        // settings
        Ban,
        FolderPlus,
        GripVertical,
        PinOff,
        ScanText,
        Sparkles,
        SquareTerminal,
        X,
    ]
);

/// gpui-kit's default icons plus [`Extra`].
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = Extra.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(Extra.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// `name`, or one that stands in if it isn't in [`Assets`]: whoever registers a
/// command may name any.
pub fn bundled(name: &str) -> &str {
    match Assets.load(&format!("icons/{name}.svg")) {
        Ok(Some(_)) => name,
        _ => "app-window",
    }
}

/// A Lucide icon by name, e.g. "search"; it must be in [`Assets`].
pub fn icon(name: &str) -> gpui_kit::component::Icon {
    gpui_kit::component::Icon::default().path(format!("icons/{name}.svg"))
}

/// Icons loaded so far by shell parsing name: the Windows icon of a file,
/// or the picture of an image. Failures are kept too, so nothing is tried
/// twice.
enum Slot {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

static LOADED: Mutex<Option<HashMap<String, Slot>>> = Mutex::new(None);

/// Device pixels the icons are read at: enough for 24 px at 200%. Pictures
/// are scaled down by the renderer.
const PX: u32 = 48;

/// A nickname's icon (`bias::Nick::icon`), `box_size` square: the Windows
/// icon of the file or app that `value`, a shell parsing name (a path or
/// `shell:AppsFolder\...`), names; an image file gives its picture. Read on
/// a background thread, once per name; until then (and if it fails) a muted
/// app window stands in. Windows redraw when it arrives.
pub fn nick_icon(value: &str, box_size: Pixels, cx: &App) -> AnyElement {
    let frame = div().size(box_size).flex_shrink_0().flex().items_center().justify_center();
    let slot = {
        let mut g = LOADED.lock().unwrap_or_else(|p| p.into_inner());
        match g.get_or_insert_with(HashMap::new).get(value) {
            Some(Slot::Ready(image)) => Some(Some(image.clone())),
            Some(_) => Some(None),
            None => None,
        }
    };
    match slot {
        Some(Some(image)) => return frame.child(img(image).size(box_size).object_fit(ObjectFit::Contain)).into_any_element(),
        Some(None) => {}
        None => load(value, cx),
    }
    frame.child(icon("app-window").size(box_size * 0.75).text_color(cx.theme().muted_foreground)).into_any_element()
}

/// Starts reading `value`'s icon, unless that already happened.
fn load(value: &str, cx: &App) {
    {
        let mut g = LOADED.lock().unwrap_or_else(|p| p.into_inner());
        let map = g.get_or_insert_with(HashMap::new);
        if map.contains_key(value) {
            return;
        }
        map.insert(value.to_string(), Slot::Loading);
    }
    let name = value.to_string();
    let read = cx.background_spawn({
        let name = name.clone();
        async move { read_png(&name) }
    });
    cx.spawn(async move |cx| {
        let png = read.await;
        let slot = png.map_or(Slot::Failed, |p| Slot::Ready(Arc::new(Image::from_bytes(ImageFormat::Png, p))));
        LOADED.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_with(HashMap::new).insert(name, slot);
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// The icon as PNG bytes, on a thread of its own COM apartment.
fn read_png(name: &str) -> Option<Vec<u8>> {
    let _com = crate::platform::com::ComApartment::enter();
    crate::platform::images::icon_png(name, PX)
}

/// Thumbnails of image files, by path and time, so a changed file is read
/// again. `None`: being read, or there is none.
type Thumbs = HashMap<(PathBuf, Option<SystemTime>), Option<Arc<RenderImage>>>;
static THUMBS: Mutex<Option<Thumbs>> = Mutex::new(None);
/// They're all let go at this many, about 10 MB of them.
const MAX_THUMBS: usize = 300;
/// Device pixels: 32 px at 200%, with some to spare for cropping.
const THUMB_PX: u32 = 96;

/// The picture in an image file, if it's read already. If not, starts that;
/// windows redraw when it arrives.
pub fn thumbnail(path: &Path, modified: Option<SystemTime>, cx: &App) -> Option<Arc<RenderImage>> {
    let key = (path.to_path_buf(), modified);
    {
        let mut g = THUMBS.lock().unwrap_or_else(|p| p.into_inner());
        let map = g.get_or_insert_with(HashMap::new);
        if let Some(t) = map.get(&key) {
            return t.clone();
        }
        map.insert(key.clone(), None);
    }
    let (tx, rx) = futures::channel::oneshot::channel();
    let _ = thumb_reader().send((key.0.clone(), tx));
    let svg = cx.svg_renderer();
    cx.spawn(async move |cx| {
        let Ok(Some(png)) = rx.await else { return };
        let Ok(image) = Image::from_bytes(ImageFormat::Png, png).to_image_data(svg) else { return };
        cx.update(|cx| {
            let old = {
                let mut g = THUMBS.lock().unwrap_or_else(|p| p.into_inner());
                let map = g.get_or_insert_with(HashMap::new);
                let old = if map.len() >= MAX_THUMBS { std::mem::take(map) } else { HashMap::new() };
                map.insert(key, Some(image));
                old
            };
            for image in old.into_values().flatten() {
                cx.drop_image(image, None);
            }
            cx.refresh_windows();
        });
    })
    .detach();
    None
}

type ThumbJob = (PathBuf, futures::channel::oneshot::Sender<Option<Vec<u8>>>);

/// A thread of its own: a slow disk, or another program's thumbnail maker,
/// holds up nothing but thumbnails.
fn thumb_reader() -> &'static mpsc::Sender<ThumbJob> {
    static READER: OnceLock<mpsc::Sender<ThumbJob>> = OnceLock::new();
    READER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<ThumbJob>();
        let run = move || {
            let _com = crate::platform::com::ComApartment::enter();
            let mut waiting = Vec::new();
            loop {
                // Newest first: those are the rows on screen now.
                waiting.extend(rx.try_iter());
                let Some((path, done)) = waiting.pop().or_else(|| rx.recv().ok()) else { return };
                let _ = done.send(crate::platform::images::thumbnail_png(&path.to_string_lossy(), THUMB_PX));
            }
        };
        let _ = std::thread::Builder::new().name("thumbnails".into()).spawn(run);
        tx
    })
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{bundled, Assets};
    use gpui_kit::AssetSource as _;

    #[test]
    fn an_unknown_icon_has_a_stand_in() {
        assert_eq!((bundled("code"), bundled("no-such-icon"), bundled("")), ("code", "app-window", "app-window"));
        assert!(matches!(Assets.load("icons/app-window.svg"), Ok(Some(_))));
    }

    /// Every string literal in the UI sources that names a Lucide icon must
    /// load from our assets, not just from the full catalog.
    #[test]
    fn every_icon_used_is_bundled() {
        let sources = [
            include_str!("ui/history/copies.rs"),
            include_str!("ui/history/pane.rs"),
            include_str!("ui/history/said.rs"),
            include_str!("settings_ui/fields.rs"),
            include_str!("settings_ui/mod.rs"),
            include_str!("settings_ui/picker.rs"),
            include_str!("settings_ui/rows.rs"),
            include_str!("settings_ui/search.rs"),
            include_str!("settings_ui/shortcuts.rs"),
            include_str!("settings_ui/texts.rs"),
            include_str!("settings_ui/title_bar.rs"),
            include_str!("settings_ui/tools.rs"),
            include_str!("spotlight/bar.rs"),
            include_str!("spotlight/chrome.rs"),
            include_str!("spotlight/views/mod.rs"),
            include_str!("spotlight/sources/apps.rs"),
            include_str!("features/saved/search.rs"),
            include_str!("spotlight/views/file.rs"),
            include_str!("spotlight/views/plain.rs"),
            include_str!("spotlight/views/action.rs"),
        ];
        // Literals that happen to be icon names but aren't used as icons.
        let not_icons = ["clipboard", "cloud", "expand", "files", "grip", "image", "lock", "mail", "space", "terminal"];
        let mut missing = Vec::new();
        for src in sources {
            for lit in src.split('"').skip(1).step_by(2) {
                if lit.is_empty() || not_icons.contains(&lit) || !lit.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
                    continue;
                }
                let path = format!("icons/{lit}.svg");
                let in_catalog = matches!(gpui_kit::assets::AllAssets.load(&path), Ok(Some(_)));
                if in_catalog && !matches!(Assets.load(&path), Ok(Some(_))) {
                    missing.push(lit.to_string());
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "icons used but not bundled: {missing:?}");
    }
}
