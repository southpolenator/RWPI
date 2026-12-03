//! Assets compiled into the binary (icons), served to GPUI by path.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

pub const SHIELD_ICON: &str = "icons/shield.svg";
pub const OVERVIEW_ICON: &str = "icons/overview.svg";
pub const MEMORY_ICON: &str = "icons/memory.svg";

const ASSETS: &[(&str, &[u8])] = &[
    (SHIELD_ICON, include_bytes!("../assets/icons/shield.svg")),
    (
        OVERVIEW_ICON,
        include_bytes!("../assets/icons/overview.svg"),
    ),
    (MEMORY_ICON, include_bytes!("../assets/icons/memory.svg")),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}
