//! The icons our GPUI windows can draw: the whole Lucide catalog, since a
//! nickname may have any of them as its icon.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::borrow::Cow;

/// How a nickname's icon (`bias::Nick::icon`) names a Lucide icon; anything
/// else is an image file's path.
pub const LUCIDE: &str = "lucide:";

/// gpui-kit's own icons plus every Lucide one.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        gpui_kit::assets::AllAssets.load(path).or_else(|_| gpui_kit::assets::Assets.load(path))
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(gpui_kit::assets::AllAssets.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// Every icon name, sorted, for the icon picker.
pub fn names() -> &'static [String] {
    static NAMES: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        let all = Assets.list("icons/").unwrap_or_default();
        all.iter().filter_map(|p| p.strip_prefix("icons/")?.strip_suffix(".svg").filter(|n| !n.contains('/')).map(str::to_string)).collect()
    });
    &NAMES
}

/// A Lucide icon by name, e.g. "search".
pub fn icon(name: &str) -> gpui_kit::component::Icon {
    gpui_kit::component::Icon::default().path(format!("icons/{name}.svg"))
}

/// A nickname's icon, `box_size` square: a Lucide icon in the accent colour,
/// or the image file it names.
pub fn nick_icon(value: &str, box_size: Pixels, cx: &App) -> AnyElement {
    let color = cx.theme().primary;
    let frame = div().size(box_size).flex_shrink_0().flex().items_center().justify_center();
    match value.strip_prefix(LUCIDE) {
        Some(name) => frame.child(icon(name).size(box_size * 0.8).text_color(color)).into_any_element(),
        None => {
            let path = std::path::PathBuf::from(value);
            let there = path.is_file();
            frame
                .when(there, |d| d.child(img(path).size(box_size).object_fit(ObjectFit::Contain)))
                .when(!there, |d| d.child(icon("image-off").size(box_size * 0.8).text_color(color)))
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{names, Assets};
    use gpui_kit::AssetSource as _;

    #[test]
    fn the_catalog_loads() {
        assert!(names().len() > 1000);
        for n in ["search", "keyboard", "image-off", "square-terminal"] {
            assert!(names().iter().any(|x| x == n), "{n}");
            assert!(matches!(Assets.load(&format!("icons/{n}.svg")), Ok(Some(_))), "{n}");
        }
    }
}
