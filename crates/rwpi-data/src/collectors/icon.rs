//! Small application icons for the UI. Only read icons on demand, off the UI thread.

#[cfg(not(windows))]
pub fn application_bmp(_: &str) -> Option<Vec<u8>> {
    None
}

#[cfg(windows)]
pub fn application_bmp(path: &str) -> Option<Vec<u8>> {
    use windows::core::Owned;
    use windows::Win32::{
        Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, DeleteDC, GdiFlush, SelectObject, BITMAPINFO,
            BITMAPINFOHEADER, DIB_RGB_COLORS,
        },
        UI::WindowsAndMessaging::{DrawIconEx, PrivateExtractIconsW, DI_NORMAL, HICON},
    };

    // Only absolute drive paths. Don't search for a bare image name or open UNC paths.
    if !matches!(
        path.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
    ) || path.contains('\0')
    {
        return None;
    }
    let mut file = [0u16; 260];
    for (i, unit) in path.encode_utf16().chain([0]).enumerate() {
        *file.get_mut(i)? = unit;
    }

    const SIDE: i32 = 32;
    const LEN: usize = (SIDE * SIDE * 4) as usize;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIDE,
            biHeight: SIDE,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = std::ptr::null_mut();
    let mut icon = [HICON::default()];
    // SAFETY: file is terminated and the output has space for one private icon.
    // We own both handles and drop them after the memory DC is destroyed.
    let (icon, bitmap) = unsafe {
        if PrivateExtractIconsW(&file, 0, SIDE, SIDE, Some(&mut icon), None, 0) != 1
            || icon[0].is_invalid()
        {
            return None;
        }
        let icon = Owned::new(icon[0]);
        let bitmap =
            Owned::new(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut pixels, None, 0).ok()?);
        (icon, bitmap)
    };
    let mut black = [0u8; LEN];
    let mut white = [0u8; LEN];
    // SAFETY: the 32-bit DIB has SIDE rows of SIDE * 4 bytes, without padding.
    // Only this thread uses the DC. Flush GDI before reading its pixels and
    // release the DC before the selected bitmap is dropped, even on failure.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let draw = |background: u8, dest: &mut [u8; LEN]| {
            pixels.write_bytes(background, LEN);
            if DrawIconEx(dc, 0, 0, *icon, SIDE, SIDE, 0, None, DI_NORMAL).is_err()
                || !GdiFlush().as_bool()
            {
                return false;
            }
            std::ptr::copy_nonoverlapping(pixels.cast::<u8>(), dest.as_mut_ptr(), LEN);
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
    let mut bmp = Vec::with_capacity(122 + LEN);
    bmp.extend_from_slice(b"BM");
    for word in [
        122 + LEN as u32,
        0,
        122,
        108,
        SIDE as u32,
        SIDE as u32,
        (32 << 16) | 1,
        3,
        LEN as u32,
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn extracts_an_icon_and_rejects_missing_or_ambiguous_paths() {
        assert!(application_bmp("explorer.exe").is_none());
        assert!(application_bmp(r"\\server\share\test.exe").is_none());
        assert!(application_bmp(r"C:\missing\no-such-rwpi-file.exe").is_none());
        let path = format!(r"{}\explorer.exe", std::env::var("WINDIR").unwrap());
        let bmp = application_bmp(&path).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(bmp.len(), 122 + 32 * 32 * 4);
        assert!(bmp[122..].as_chunks::<4>().0.iter().any(|p| p[3] == 255));
    }
}
