//! Application, process and file type icons. Resolve on demand, off the UI thread.

use crate::model::{
    apps::{ProcessInfo, GENERIC_SERVICE_HOST},
    process_map::{ProcessId, ProcessMap},
    roles::split_args,
};
use std::collections::HashMap;

#[cfg(windows)]
use windows::{
    core::{Owned, PCWSTR},
    Win32::{
        Foundation::{HMODULE, HRSRC},
        System::LibraryLoader::{
            EnumResourceNamesW, FindResourceW, LoadLibraryExW, LoadResource, LockResource,
            SizeofResource, LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        },
        UI::WindowsAndMessaging::{
            CreateIconFromResourceEx, PrivateExtractIconsW, HICON, LR_DEFAULTCOLOR, RT_GROUP_ICON,
            RT_ICON,
        },
    },
};

/// Keep the file identity from the sample. Looking up a live PID when
/// painting a row could find a newer instance or lose an exited process.
pub type ProcessIcons = HashMap<ProcessId, ProcessIcon>;

#[derive(Clone, Debug, Default)]
pub struct ProcessIcon {
    dll: Option<IconSource>,
    exe: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IconSource {
    File(String),
    ServiceDll(String),
    FileType(String),
}

pub(crate) fn process_icons(map: &ProcessMap) -> ProcessIcons {
    map.identities()
        .map(|p| (ProcessId::of(p), ProcessIcon::from(p)))
        .collect()
}

impl From<&ProcessInfo> for ProcessIcon {
    fn from(p: &ProcessInfo) -> Self {
        Self {
            dll: hosted_dll(p),
            exe: p.path.clone(),
        }
    }
}

impl ProcessIcon {
    /// The executable from this instance's sample, without the hosted DLL
    /// or application fallback used when choosing an icon.
    pub fn executable_path(&self) -> Option<&str> {
        self.exe.as_deref().filter(|path| local_path(path))
    }

    /// Try an identified host DLL before its generic executable. The app
    /// often uses the same file as the process, so only request it once.
    pub fn sources(self, app: Option<String>) -> impl Iterator<Item = IconSource> {
        let fallback = app.filter(|path| {
            !self
                .exe
                .as_ref()
                .is_some_and(|exe| exe.eq_ignore_ascii_case(path))
        });
        self.dll
            .into_iter()
            .chain(self.exe.into_iter().chain(fallback).map(IconSource::File))
    }
}

fn hosted_dll(process: &ProcessInfo) -> Option<IconSource> {
    if process.name.eq_ignore_ascii_case(GENERIC_SERVICE_HOST) {
        // A shared host has no single DLL that represents all its services.
        if let [service] = process.hosted_services() {
            return Some(IconSource::ServiceDll(service.name.clone()));
        }
    }
    if process.name.eq_ignore_ascii_case("rundll32.exe") {
        let args = split_args(process.command_line.as_deref()?);
        let (path, _) = args.get(1)?.rsplit_once(',')?;
        if local_dll(path) {
            return Some(IconSource::File(path.to_owned()));
        }
    }
    None
}

fn local_dll(path: &str) -> bool {
    local_path(path)
        && path
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("dll"))
}

/// Only use absolute drive paths for file actions and icon lookups.
pub fn local_path(path: &str) -> bool {
    matches!(
        path.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
    ) && !path.contains('\0')
}

impl IconSource {
    /// Only executables get a per-path lookup. All other rows share an icon
    /// by extension, even when different processes refer to different files.
    pub fn for_file(path: &str) -> impl Iterator<Item = Self> {
        let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
        let extension = name
            .rsplit_once('.')
            .filter(|(stem, ext)| !stem.is_empty() && valid_extension(ext))
            .map(|(_, ext)| ext.to_ascii_lowercase());
        let executable = (extension.as_deref() == Some("exe") && local_path(path))
            .then(|| Self::File(path.to_owned()));
        executable.into_iter().chain(extension.map(Self::FileType))
    }

    /// Resolve services only on a cache miss on the background executor.
    pub fn bitmap(&self, pixels: u16) -> Option<Vec<u8>> {
        match self {
            Self::File(path) => application_bmp(path, pixels),
            #[cfg(windows)]
            Self::ServiceDll(name) => application_bmp(&service_dll(name)?, pixels),
            #[cfg(windows)]
            Self::FileType(ext) => file_type_bmp(ext, pixels),
            #[cfg(not(windows))]
            Self::ServiceDll(_) | Self::FileType(_) => None,
        }
    }
}

fn valid_extension(ext: &str) -> bool {
    (1..=24).contains(&ext.len())
        && ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[cfg(windows)]
fn file_type_bmp(ext: &str, pixels: u16) -> Option<Vec<u8>> {
    use windows::Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::Shell::{
            SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON,
            SHGFI_USEFILEATTRIBUTES,
        },
    };

    if !valid_extension(ext) {
        return None;
    }
    // The shell sees only a synthetic name, never the observed path.
    let name: Vec<u16> = format!("file.{ext}").encode_utf16().chain([0]).collect();
    let size = if pixels <= 16 {
        SHGFI_SMALLICON
    } else {
        SHGFI_LARGEICON
    };
    let mut info = SHFILEINFOW::default();
    // SAFETY: balance each successful initialization on this thread. A worker
    // already initialized in another apartment can keep using that apartment.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if init.is_err() && init != RPC_E_CHANGED_MODE {
        return None;
    }
    // SAFETY: name is NUL-terminated and info is a writable SHFILEINFOW.
    let result = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | size | SHGFI_USEFILEATTRIBUTES,
        )
    };
    if init.is_ok() {
        // SAFETY: balances CoInitializeEx, including S_FALSE.
        unsafe { CoUninitialize() };
    }
    let icon = info.hIcon;
    if result == 0 || icon.is_invalid() {
        return None;
    }
    // SAFETY: SHGFI_ICON returns a private icon for the caller to destroy.
    icon_bmp(unsafe { Owned::new(icon) }, i32::from(pixels.clamp(1, 256)))
}

#[cfg(windows)]
fn service_dll(name: &str) -> Option<String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

    if name.is_empty() || name.contains(['\\', '/', '\0']) {
        return None;
    }
    let key = HSTRING::from(format!(
        r"SYSTEM\CurrentControlSet\Services\{name}\Parameters"
    ));
    let mut buffer = [0u16; 260];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: both strings are terminated and bytes is the capacity of buffer
    // in bytes. RegGetValue expands environment variables in REG_EXPAND_SZ.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            w!("ServiceDll"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let end = buffer.iter().position(|&unit| unit == 0)?;
    let path = String::from_utf16(&buffer[..end]).ok()?;
    local_dll(&path).then_some(path)
}

#[cfg(not(windows))]
pub fn application_bmp(_: &str, _: u16) -> Option<Vec<u8>> {
    None
}

/// Read the packed GRPICONDIR header and its 14-byte entries. A zero
/// dimension represents 256 pixels. Prefer more color depth at equal sizes.
#[cfg(any(windows, test))]
fn choose_frame(group: &[u8], target: u16) -> Option<(u16, u16)> {
    let [0, 0, 1, 0, lo, hi, entries @ ..] = group else {
        return None;
    };
    let count = usize::from(u16::from_le_bytes([*lo, *hi]));
    let (frames, _) = entries.get(..count * 14)?.as_chunks::<14>();
    frames
        .iter()
        .filter(|frame| frame[0] == frame[1])
        .map(|frame| {
            let side = if frame[0] == 0 {
                256
            } else {
                u16::from(frame[0])
            };
            let depth = u16::from_le_bytes([frame[6], frame[7]]);
            let id = u16::from_le_bytes([frame[12], frame[13]]);
            (side, depth, id)
        })
        .filter(|&(_, _, id)| id != 0)
        .min_by_key(|&(side, depth, _)| {
            // Prefer the next size up. Beyond 2x, a smaller drawing usually
            // reads better than shrinking a detailed launcher icon.
            let rank = if side < target {
                1
            } else if side > target.saturating_mul(2) {
                2
            } else {
                0
            };
            (rank, side.abs_diff(target), std::cmp::Reverse(depth))
        })
        .map(|(side, _, id)| (side, id))
}

#[cfg(windows)]
fn resource(module: &Owned<HMODULE>, info: HRSRC) -> Option<&[u8]> {
    if info.is_invalid() {
        return None;
    }
    // SAFETY: info was found in this module. The resource remains mapped
    // and read-only for the lifetime of the borrowed module handle.
    unsafe {
        let size = SizeofResource(Some(**module), info) as usize;
        let data = LockResource(LoadResource(Some(**module), info).ok()?).cast::<u8>();
        if data.is_null() || size == 0 || size > isize::MAX as usize {
            return None;
        }
        Some(std::slice::from_raw_parts(data, size))
    }
}

#[cfg(windows)]
fn embedded_icon(file: &[u16; 260], target: u16) -> Option<(Owned<HICON>, i32)> {
    // Resources can have string names as well as integer IDs. Resolve the
    // first name while it is valid, then stop enumeration.
    unsafe extern "system" fn first(
        module: HMODULE,
        kind: PCWSTR,
        name: PCWSTR,
        output: isize,
    ) -> windows::core::BOOL {
        // SAFETY: Windows supplies the module and resource identifiers.
        // output points to the caller's HRSRC for this synchronous call.
        unsafe {
            *(output as *mut HRSRC) = FindResourceW(Some(module), name, kind);
        }
        false.into()
    }

    let mut group = HRSRC::default();
    // SAFETY: the path is terminated and the module is mapped only as
    // resources, without running its code. Owned releases the mapping.
    let module = unsafe {
        let module = Owned::new(
            LoadLibraryExW(
                PCWSTR(file.as_ptr()),
                None,
                LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            )
            .ok()?,
        );
        let _ = EnumResourceNamesW(
            Some(*module),
            RT_GROUP_ICON,
            Some(first),
            std::ptr::addr_of_mut!(group) as isize,
        );
        module
    };
    let (side, id) = choose_frame(resource(&module, group)?, target)?;
    // SAFETY: the 16-bit resource ID is a MAKEINTRESOURCE identifier.
    let info = unsafe { FindResourceW(Some(*module), PCWSTR(id as usize as _), RT_ICON) };
    let data = resource(&module, info)?;
    if !data.as_ptr().cast::<u32>().is_aligned() {
        return None;
    }
    // If only oversized artwork exists, let Windows shrink it before caching.
    let size = i32::from(if side > target * 2 { target } else { side });
    // SAFETY: data is a DWORD-aligned RT_ICON resource borrowed from the
    // live mapping. The returned private icon is independent of the mapping.
    let icon = unsafe {
        Owned::new(
            CreateIconFromResourceEx(data, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR).ok()?,
        )
    };
    Some((icon, size))
}

#[cfg(windows)]
fn fallback_icon(file: &[u16; 260], target: u16) -> Option<(Owned<HICON>, i32)> {
    // Keep Windows' extractor for files without a readable icon directory.
    let size = i32::from(target);
    let mut icon = [HICON::default()];
    // SAFETY: file is terminated and the output holds one private icon.
    unsafe {
        if PrivateExtractIconsW(file, 0, size, size, Some(&mut icon), None, 0) != 1
            || icon[0].is_invalid()
        {
            return None;
        }
        Some((Owned::new(icon[0]), size))
    }
}

/// Extract a bitmap near the requested physical size for the current display.
#[cfg(windows)]
pub fn application_bmp(path: &str, target: u16) -> Option<Vec<u8>> {
    if !local_path(path) {
        return None;
    }
    let mut file = [0u16; 260];
    for (i, unit) in path.encode_utf16().chain([0]).enumerate() {
        *file.get_mut(i)? = unit;
    }

    let target = target.clamp(1, 256);
    let (icon, side) = embedded_icon(&file, target).or_else(|| fallback_icon(&file, target))?;
    icon_bmp(icon, side)
}

#[cfg(windows)]
fn icon_bmp(icon: Owned<HICON>, side: i32) -> Option<Vec<u8>> {
    use windows::Win32::{
        Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, GdiFlush, SelectObject, BITMAPINFO,
            BITMAPINFOHEADER, DIB_RGB_COLORS,
        },
        UI::WindowsAndMessaging::{DrawIconEx, DI_NORMAL},
    };

    let len = (side * side * 4) as usize;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: side,
            biHeight: side,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = std::ptr::null_mut();
    // SAFETY: the bitmap header describes a bounded 32-bit square DIB.
    // The memory DC is destroyed before this bitmap is dropped.
    let bitmap = unsafe {
        Owned::new(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?)
    };
    let mut black = vec![0u8; len];
    let mut white = vec![0u8; len];
    // SAFETY: the 32-bit DIB has side rows of side * 4 bytes, without padding.
    // Only this thread uses the DC. Flush GDI before reading its pixels and
    // release the DC before the selected bitmap is dropped, even on failure.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let draw = |background: u8, dest: &mut [u8]| {
            pixels.write_bytes(background, len);
            if DrawIconEx(dc, 0, 0, *icon, side, side, 0, None, DI_NORMAL).is_err()
                || !GdiFlush().as_bool()
            {
                return false;
            }
            std::ptr::copy_nonoverlapping(pixels.cast::<u8>(), dest.as_mut_ptr(), len);
            true
        };
        let ok = !SelectObject(dc, (*bitmap).into()).is_invalid()
            && draw(0, &mut black)
            && draw(255, &mut white);
        let _ = DeleteDC(dc);
        if !ok {
            return None;
        }
    }

    // A BMP V4 header with explicit BGRA masks preserves transparency in GPUI.
    let mut bmp = Vec::with_capacity(122 + len);
    bmp.extend_from_slice(b"BM");
    for word in [
        122 + len as u32,
        0,
        122,
        108,
        side as u32,
        side as u32,
        (32 << 16) | 1,
        3,
        len as u32,
        0,
        0,
        0,
        0,
        0xff0000,
        0xff00,
        0xff,
        0xff000000,
        0x73524742,
    ] {
        bmp.extend_from_slice(&word.to_le_bytes());
    }
    bmp.resize(122, 0);
    // Compositing on two backgrounds works for both alpha and legacy mask icons.
    for (dark, light) in black
        .as_chunks::<4>()
        .0
        .iter()
        .zip(white.as_chunks::<4>().0)
    {
        let alpha = 255 - light[0].saturating_sub(dark[0]);
        for &c in &dark[..3] {
            bmp.push(((c as u16 * 255) / u16::from(alpha.max(1))).min(255) as u8);
        }
        bmp.push(alpha);
    }
    Some(bmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_icons_share_types_and_only_extract_local_executables() {
        let sources = |path: &str| IconSource::for_file(path).collect::<Vec<_>>();
        assert_eq!(sources(r"C:\a\first.TXT"), sources(r"\\host\share\b.txt"));
        assert_eq!(sources("a.tar.GZ"), [IconSource::FileType("gz".into())]);
        let exe = r"C:\Apps\Tool.ExE";
        assert_eq!(
            sources(exe),
            [
                IconSource::File(exe.into()),
                IconSource::FileType("exe".into())
            ]
        );
        assert_eq!(
            sources(r"\\host\share\a.exe"),
            [IconSource::FileType("exe".into())]
        );
        assert_eq!(sources(r"C:\a.dll"), [IconSource::FileType("dll".into())]);
        for name in [
            "",
            "name.",
            ".gitignore",
            r"C:\a.b\file",
            "a.txt:stream",
            "a.b\0c",
        ] {
            assert!(sources(name).is_empty(), "{name:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn shell_file_type_icon_has_visible_pixels_at_the_requested_size() {
        let bmp = IconSource::FileType("txt".into()).bitmap(32).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(bmp.len(), 122 + 32 * 32 * 4);
        assert!(bmp[122..].as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    }

    #[test]
    fn process_icons_preserve_distinct_instances_and_fall_back_to_the_app() {
        let process = |create_time, path: &str| ProcessInfo {
            pid: 512,
            create_time,
            name: "helper.exe".into(),
            path: Some(path.into()),
            ..Default::default()
        };
        let a = process(1, r"C:\one\helper.exe");
        let b = process(2, r"C:\two\helper.exe");
        let mut map = ProcessMap::new();
        map.update(std::slice::from_ref(&a), 1);
        map.update(std::slice::from_ref(&b), 2);
        let icons = process_icons(&map);
        for instance in [a, b] {
            let app = r"C:\Main.exe".to_string();
            let icon = icons[&ProcessId::of(&instance)].clone();
            assert_eq!(
                icon.clone().sources(Some(app.clone())).collect::<Vec<_>>(),
                [
                    IconSource::File(instance.path.clone().unwrap()),
                    IconSource::File(app)
                ]
            );
            assert_eq!(
                icon.sources(instance.path.map(|p| p.to_uppercase()))
                    .count(),
                1
            );
        }
        let app = r"C:\App.exe".to_string();
        assert_eq!(
            ProcessIcon::default().sources(Some(app.clone())).next(),
            Some(IconSource::File(app))
        );
    }

    #[test]
    fn executable_actions_never_target_a_hosted_dll_or_bare_name() {
        let mut host = ProcessInfo {
            name: "rundll32.exe".into(),
            command_line: Some(r"rundll32.exe C:\Tools\Widget.dll,Show".into()),
            path: Some(r"C:\Windows\System32\rundll32.exe".into()),
            ..Default::default()
        };
        assert_eq!(
            ProcessIcon::from(&host).executable_path(),
            host.path.as_deref()
        );
        host.path = Some(host.name.clone());
        assert_eq!(ProcessIcon::from(&host).executable_path(), None);
        host.path = None;
        assert_eq!(ProcessIcon::from(&host).executable_path(), None);
    }

    #[test]
    fn dll_hosts_need_an_unambiguous_local_module() {
        let dll = |line: &str| {
            hosted_dll(&ProcessInfo {
                name: "RunDll32.EXE".into(),
                command_line: Some(line.into()),
                ..Default::default()
            })
        };
        assert_eq!(
            dll(r#"rundll32.exe "C:\Program Files\Widget.dll",Show"#),
            Some(IconSource::File(r"C:\Program Files\Widget.dll".into()))
        );
        assert_eq!(dll(r"rundll32.exe widget.dll,Show"), None);
        assert_eq!(dll(r"rundll32.exe \\server\share\widget.dll,Show"), None);
        assert_eq!(dll(r"rundll32.exe C:\foo.exe,Show C:\unrelated.dll"), None);
        let mut host = ProcessInfo {
            name: "svchost.exe".into(),
            ..Default::default()
        };
        assert_eq!(hosted_dll(&host), None);
        host.services = Some(vec![crate::model::apps::Service {
            name: "example".into(),
            ..Default::default()
        }]);
        assert_eq!(
            hosted_dll(&host),
            Some(IconSource::ServiceDll("example".into()))
        );
        host.services.as_mut().unwrap().push(Default::default());
        assert_eq!(hosted_dll(&host), None);
    }

    #[cfg(windows)]
    #[test]
    fn dll_icons_load_and_missing_images_use_the_owning_executable() {
        let root = std::env::var("WINDIR").unwrap();
        let dll = IconSource::File(format!(r"{root}\System32\shell32.dll"));
        assert!(dll.bitmap(39).is_some());
        let app = format!(r"{root}\explorer.exe");
        let missing = ProcessIcon {
            dll: None,
            exe: Some(r"C:\missing\no-such-rwpi-helper.exe".into()),
        };
        let fallback = missing
            .sources(Some(app.clone()))
            .find_map(|source| source.bitmap(39));
        assert!(fallback.is_some());
        assert_eq!(fallback, application_bmp(&app, 39));
    }

    #[cfg(windows)]
    #[test]
    fn service_dll_expands_system_paths() {
        let path = service_dll("RpcSs").expect("RPC service DLL");
        assert!(local_dll(&path));
        assert!(std::path::Path::new(&path).is_file());
        assert!(service_dll(r"foo\bar").is_none());
    }

    fn directory(sizes: &[(u8, u16)]) -> Vec<u8> {
        let mut data = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        for (i, &(side, depth)) in sizes.iter().enumerate() {
            let mut frame = [0; 14];
            frame[0] = side;
            frame[1] = side;
            frame[6..8].copy_from_slice(&depth.to_le_bytes());
            frame[12..].copy_from_slice(&(i as u16 + 1).to_le_bytes());
            data.extend(frame);
        }
        data
    }

    #[test]
    fn picks_nearby_artwork_for_table_and_detail_at_175_percent() {
        let group = directory(&[(0, 32), (48, 8), (32, 32), (48, 32), (128, 32)]);
        assert_eq!(choose_frame(&group, 32), Some((32, 3)));
        assert_eq!(choose_frame(&group, 39), Some((48, 4)));
        assert_eq!(choose_frame(&group, 84), Some((128, 5)));
        let sparse = directory(&[(32, 32), (0, 32), (48, 32)]);
        assert_eq!(choose_frame(&sparse, 84), Some((48, 3)));
        assert_eq!(choose_frame(&sparse, 22), Some((32, 1)));
        assert_eq!(choose_frame(&directory(&[(0, 32)]), 39), Some((256, 1)));
    }

    #[test]
    fn rejects_incomplete_or_invalid_directories() {
        let mut group = directory(&[(32, 32)]);
        assert_eq!(choose_frame(&group[..19], 32), None);
        group[7] = 16;
        assert_eq!(choose_frame(&group, 32), None);
        assert_eq!(choose_frame(&[0, 0, 1, 0, 255, 255], 32), None);
        assert_eq!(choose_frame(&[], 32), None);
    }

    #[cfg(windows)]
    #[test]
    fn extracts_an_icon_and_rejects_missing_or_ambiguous_paths() {
        assert!(application_bmp("explorer.exe", 39).is_none());
        assert!(application_bmp(r"\\server\share\test.exe", 39).is_none());
        assert!(application_bmp(r"C:\missing\no-such-rwpi-file.exe", 39).is_none());
        let path = format!(r"{}\explorer.exe", std::env::var("WINDIR").unwrap());
        for target in [22, 39, 84] {
            let bmp = application_bmp(&path, target).unwrap();
            assert_eq!(&bmp[..2], b"BM");
            let side = u32::from_le_bytes(bmp[18..22].try_into().unwrap()) as usize;
            assert_eq!(bmp[18..22], bmp[22..26]);
            assert!((1..=2 * target as usize).contains(&side));
            assert_eq!(bmp.len(), 122 + side * side * 4);
            assert!(bmp[122..].as_chunks::<4>().0.iter().any(|p| p[3] == 255));
        }
    }
}
