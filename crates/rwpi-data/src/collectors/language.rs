//! Display languages in the user's Windows preference order.

#[cfg(windows)]
pub fn preferred() -> anyhow::Result<Vec<String>> {
    use windows::core::PWSTR;
    use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

    let mut count = 0;
    let mut length = 0;
    // SAFETY: A null buffer with zero length asks for the size in UTF-16 units.
    unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut length)? };
    let mut buffer = vec![0u16; length as usize];
    // SAFETY: The buffer has room for exactly the length passed to Windows.
    unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
        )?;
    }
    Ok(buffer
        .split(|unit| *unit == 0)
        .take_while(|tag| !tag.is_empty())
        .map(String::from_utf16_lossy)
        .collect())
}

#[cfg(not(windows))]
pub fn preferred() -> anyhow::Result<Vec<String>> {
    Ok(Vec::new())
}
