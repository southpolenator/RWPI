//! Assets compiled into the binary (icons), served to GPUI by path; what is
//! not ours (gpui-component's icons) comes from `gpui_kit_assets`.

use std::borrow::Cow;

use gpui::{AssetSource, SharedString};

// Keep the GPUI path and the embedded file in sync.
macro_rules! icons {
    ($($name:ident => $path:literal,)+) => {
        $(pub const $name: &str = $path;)+
        const ASSETS: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../assets/", $path))),)+
        ];
    };
}

icons! {
    SHIELD_ICON => "icons/shield.svg",
    SETTINGS_ICON => "icons/settings.svg",
    OVERVIEW_ICON => "icons/overview.svg",
    MEMORY_ICON => "icons/memory.svg",
    CPU_ICON => "icons/cpu.svg",
    NETWORK_ICON => "icons/network.svg",
    DISK_ICON => "icons/disk.svg",
    GPU_ICON => "icons/gpu.svg",
    NPU_ICON => "icons/npu.svg",
    BLUETOOTH_ICON => "icons/bluetooth.svg",
    POWER_ICON => "icons/power.svg",
    PROCESSES_ICON => "icons/processes.svg",
    APPLICATIONS_ICON => "icons/applications.svg",
    // Kinds of process groups: application, service, Windows component, kernel.
    KIND_APP_ICON => "icons/kind-app.svg",
    KIND_SERVICE_ICON => "icons/kind-service.svg",
    KIND_WINDOWS_ICON => "icons/kind-windows.svg",
    KIND_KERNEL_ICON => "icons/kind-kernel.svg",
    // Expander of a collapsed / expanded table row.
    CHEVRON_RIGHT_ICON => "icons/chevron-right.svg",
    CHEVRONS_RIGHT_ICON => "icons/chevrons-right.svg",
    CHEVRON_DOWN_ICON => "icons/chevron-down.svg",
    REFRESH_ICON => "icons/refresh.svg",
    CLOSE_ICON => "icons/close.svg",
    COLUMNS_ICON => "icons/columns.svg",
    // Table column tooltips.
    USER_ICON => "icons/columns/user.svg",
    PID_ICON => "icons/columns/pid.svg",
    THREADS_ICON => "icons/columns/threads.svg",
    HANDLES_ICON => "icons/columns/handles.svg",
    SWITCHES_ICON => "icons/columns/switches.svg",
    FAULTS_ICON => "icons/columns/faults.svg",
    IO_ICON => "icons/columns/io.svg",
    STARTED_ICON => "icons/columns/started.svg",
    EXITED_ICON => "icons/columns/exited.svg",
    CACHE_MISSES_ICON => "icons/columns/cache-misses.svg",
    BARS_ICON => "icons/columns/bars.svg",
    DISPLAY_ICON => "icons/columns/display.svg",
    TAG_ICON => "icons/columns/tag.svg",
    LAYERS_ICON => "icons/columns/layers.svg",
    NON_PAGED_ICON => "icons/columns/non-paged.svg",
    PAGED_ICON => "icons/columns/paged.svg",
    RESIDENT_ICON => "icons/columns/resident.svg",
    ALLOCATIONS_ICON => "icons/columns/allocations.svg",
    DESCRIPTION_ICON => "icons/columns/description.svg",
    DRIVER_IMAGE_ICON => "icons/columns/driver-image.svg",
    SIZE_ICON => "icons/columns/size.svg",
    VERSION_ICON => "icons/columns/version.svg",
    ADDRESS_ICON => "icons/columns/address.svg",
    FOLDER_ICON => "icons/columns/folder.svg",
    COMPANY_ICON => "icons/columns/company.svg",
}

/// gpui-component's (Lucide) icons, served by `gpui_kit_assets`.
pub const SEARCH_ICON: &str = "icons/search.svg";
pub const FILE_ICON: &str = "icons/file.svg";
pub const CHEVRON_LEFT_ICON: &str = "icons/chevron-left.svg";
pub const CHEVRON_UP_ICON: &str = "icons/chevron-up.svg";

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn embedded_icons_render_visible_pixels() {
        let renderer = gpui::SvgRenderer::new(Arc::new(Assets));
        for &(path, _) in ASSETS {
            let bytes = Assets.load(path).unwrap().unwrap();
            let image = renderer
                .render_single_frame(&bytes, 1.)
                .unwrap_or_else(|err| {
                    panic!("{path}: {err}");
                });
            let pixels = image.as_bytes(0).unwrap();
            let (pixels, _) = pixels.as_chunks::<4>();
            assert!(pixels.iter().any(|p| p[3] > 0), "{path} is blank");
        }
    }
}
