//! Assets compiled into the binary (icons), served to GPUI by path; what is
//! not ours (gpui-component's icons) comes from `gpui_kit_assets`.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

pub const SHIELD_ICON: &str = "icons/shield.svg";
pub const SETTINGS_ICON: &str = "icons/settings.svg";
pub const OVERVIEW_ICON: &str = "icons/overview.svg";
pub const MEMORY_ICON: &str = "icons/memory.svg";
pub const CPU_ICON: &str = "icons/cpu.svg";
pub const NETWORK_ICON: &str = "icons/network.svg";
pub const DISK_ICON: &str = "icons/disk.svg";
pub const GPU_ICON: &str = "icons/gpu.svg";
pub const NPU_ICON: &str = "icons/npu.svg";
pub const BLUETOOTH_ICON: &str = "icons/bluetooth.svg";
pub const POWER_ICON: &str = "icons/power.svg";
pub const PROCESSES_ICON: &str = "icons/processes.svg";
pub const APPLICATIONS_ICON: &str = "icons/applications.svg";
/// Kinds of process groups: application, service, Windows component, kernel.
pub const KIND_APP_ICON: &str = "icons/kind-app.svg";
pub const KIND_SERVICE_ICON: &str = "icons/kind-service.svg";
pub const KIND_WINDOWS_ICON: &str = "icons/kind-windows.svg";
pub const KIND_KERNEL_ICON: &str = "icons/kind-kernel.svg";
/// Expander of a collapsed / expanded table row.
pub const CHEVRON_RIGHT_ICON: &str = "icons/chevron-right.svg";
pub const CHEVRONS_RIGHT_ICON: &str = "icons/chevrons-right.svg";
pub const CHEVRON_DOWN_ICON: &str = "icons/chevron-down.svg";
pub const REFRESH_ICON: &str = "icons/refresh.svg";
pub const CLOSE_ICON: &str = "icons/close.svg";
/// gpui-component's (Lucide) icons, served by `gpui_kit_assets`.
pub const SEARCH_ICON: &str = "icons/search.svg";
pub const CHEVRON_LEFT_ICON: &str = "icons/chevron-left.svg";
pub const CHEVRON_UP_ICON: &str = "icons/chevron-up.svg";

const ASSETS: &[(&str, &[u8])] = &[
    (
        PROCESSES_ICON,
        include_bytes!("../assets/icons/processes.svg"),
    ),
    (REFRESH_ICON, include_bytes!("../assets/icons/refresh.svg")),
    (CLOSE_ICON, include_bytes!("../assets/icons/close.svg")),
    (
        CHEVRON_RIGHT_ICON,
        include_bytes!("../assets/icons/chevron-right.svg"),
    ),
    (
        CHEVRONS_RIGHT_ICON,
        include_bytes!("../assets/icons/chevrons-right.svg"),
    ),
    (
        CHEVRON_DOWN_ICON,
        include_bytes!("../assets/icons/chevron-down.svg"),
    ),
    (
        KIND_APP_ICON,
        include_bytes!("../assets/icons/kind-app.svg"),
    ),
    (
        KIND_SERVICE_ICON,
        include_bytes!("../assets/icons/kind-service.svg"),
    ),
    (
        KIND_WINDOWS_ICON,
        include_bytes!("../assets/icons/kind-windows.svg"),
    ),
    (
        KIND_KERNEL_ICON,
        include_bytes!("../assets/icons/kind-kernel.svg"),
    ),
    (SHIELD_ICON, include_bytes!("../assets/icons/shield.svg")),
    (
        SETTINGS_ICON,
        include_bytes!("../assets/icons/settings.svg"),
    ),
    (
        OVERVIEW_ICON,
        include_bytes!("../assets/icons/overview.svg"),
    ),
    (MEMORY_ICON, include_bytes!("../assets/icons/memory.svg")),
    (CPU_ICON, include_bytes!("../assets/icons/cpu.svg")),
    (DISK_ICON, include_bytes!("../assets/icons/disk.svg")),
    (GPU_ICON, include_bytes!("../assets/icons/gpu.svg")),
    (NPU_ICON, include_bytes!("../assets/icons/npu.svg")),
    (
        BLUETOOTH_ICON,
        include_bytes!("../assets/icons/bluetooth.svg"),
    ),
    (NETWORK_ICON, include_bytes!("../assets/icons/network.svg")),
    (POWER_ICON, include_bytes!("../assets/icons/power.svg")),
    (
        APPLICATIONS_ICON,
        include_bytes!("../assets/icons/applications.svg"),
    ),
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        match ASSETS.iter().find(|(name, _)| *name == path) {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(*bytes))),
            // The icons gpui-component draws.
            None => gpui_kit_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut names: Vec<SharedString> = ASSETS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect();
        names.extend(gpui_kit_assets::Assets.list(path)?);
        Ok(names)
    }
}
