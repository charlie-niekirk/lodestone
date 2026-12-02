//! Icon assets: GPUI Kit's default component icons plus the extra Lucide icons
//! Lodestone uses. Add an icon name here before using it with `IconName::X`.

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{AssetSource, SharedString};
use std::borrow::Cow;

icon_assets!(ExtraIcons, [Boxes, Compass, Download, Library]);

/// The application's asset source.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
