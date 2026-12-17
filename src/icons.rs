//! The icons our GPUI windows can draw. gpui-kit's `Assets` embeds only the
//! ~100 icons its own components use; any other Lucide name loads nothing
//! and draws blank. So every icon we use outside that set is listed here.

use gpui_kit::{AssetSource, SharedString};
use std::borrow::Cow;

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
        Tag,
        // settings
        FolderPlus,
        PinOff,
        ScanText,
        Sparkles,
        Timer,
        Wrench,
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

/// A Lucide icon by name, e.g. "search"; it must be in [`Assets`].
pub fn icon(name: &str) -> gpui_kit::component::Icon {
    gpui_kit::component::Icon::default().path(format!("icons/{name}.svg"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every string literal in the UI sources that names a Lucide icon must
    /// load from our assets, not just from the full catalog.
    #[test]
    fn every_icon_used_is_bundled() {
        let sources = [
            include_str!("settings_ui.rs"),
            include_str!("spotlight/bar.rs"),
            include_str!("spotlight/views/mod.rs"),
            include_str!("spotlight/views/app.rs"),
            include_str!("spotlight/views/file.rs"),
            include_str!("spotlight/views/plain.rs"),
            include_str!("spotlight/views/action.rs"),
        ];
        // Literals that happen to be icon names but aren't used as icons.
        let not_icons = ["cloud", "expand", "space"];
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
