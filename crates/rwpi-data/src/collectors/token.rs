//! Token queries and privileges shared by the Windows collectors.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use anyhow::Context;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GetLastError, LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL, LUID};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LookupAccountSidW, LookupPrivilegeValueW,
    TokenElevation, TokenGroups, TokenUser, LUID_AND_ATTRIBUTES, PSID, SE_DEBUG_NAME,
    SE_PRIVILEGE_ENABLED, SID_NAME_USE, TOKEN_ADJUST_PRIVILEGES, TOKEN_ELEVATION, TOKEN_GROUPS,
    TOKEN_INFORMATION_CLASS, TOKEN_PRIVILEGES, TOKEN_USER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// Working-set scans use multiple threads, so they need the process token.
pub(super) fn enable_process_debug_privilege() -> bool {
    enable_process_privilege(SE_DEBUG_NAME)
}

pub(super) fn enable_profile_privilege() -> bool {
    enable_process_privilege(windows::Win32::Security::SE_SYSTEM_PROFILE_NAME)
}

fn enable_process_privilege(name: PCWSTR) -> bool {
    let mut handle = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo-handle and handle is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut handle) }
        .is_err()
    {
        return false;
    }
    // SAFETY: OpenProcessToken transferred ownership on success.
    enable_privilege(unsafe { OwnedHandle::from_raw_handle(handle.0) }, name)
}

pub(super) fn enable_debug_privilege(token: OwnedHandle) -> bool {
    enable_privilege(token, SE_DEBUG_NAME)
}

fn enable_privilege(token: OwnedHandle, name: PCWSTR) -> bool {
    let mut luid = LUID::default();
    // SAFETY: callers supply NUL-terminated privilege constants and luid is writable.
    if unsafe { LookupPrivilegeValueW(None, name, &mut luid) }.is_err() {
        return false;
    }
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: the token is open for adjustment and privileges holds one entry.
    let adjusted =
        unsafe { AdjustTokenPrivileges(raw(&token), false, Some(&privileges), 0, None, None) };
    // AdjustTokenPrivileges can succeed with ERROR_NOT_ALL_ASSIGNED.
    // SAFETY: GetLastError has no preconditions.
    adjusted.is_ok() && unsafe { GetLastError() } == ERROR_SUCCESS
}

/// `sid` as a string ("S-1-5-21-…").
fn sid_string(sid: PSID) -> anyhow::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: `sid` is a valid SID for the call; `text` receives a
    // LocalAlloc'ed string, freed below.
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.context("ConvertSidToStringSidW failed")?;
    // SAFETY: a NUL-terminated string from the call above.
    let string = unsafe { text.to_string() };
    // SAFETY: allocated by ConvertSidToStringSidW, not used after this.
    unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    Ok(string?)
}

/// Token information of class `class`, in a buffer aligned for it.
fn token_information(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
) -> anyhow::Result<Vec<u64>> {
    let mut len = 0u32;
    // SAFETY: asks only for the size; `len` is a valid out-pointer.
    let _ = unsafe { GetTokenInformation(raw(token), class, None, 0, &mut len) };
    let mut buffer = vec![0u64; (len as usize).div_ceil(size_of::<u64>()).max(1)];
    // SAFETY: the buffer is writable for the size passed.
    unsafe {
        GetTokenInformation(
            raw(token),
            class,
            Some(buffer.as_mut_ptr().cast()),
            (buffer.len() * size_of::<u64>()) as u32,
            &mut len,
        )
    }
    .context("GetTokenInformation failed")?;
    Ok(buffer)
}

/// The token's user, as a SID string.
pub(super) fn token_user(token: &OwnedHandle) -> anyhow::Result<String> {
    let buffer = token_information(token, TokenUser)?;
    // SAFETY: the aligned buffer contains TOKEN_USER and the SID it references.
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    sid_string(user.User.Sid)
}

/// Resolve each distinct SID in the UI worker, never under the service account.
pub(super) fn account_name(id: &str) -> Option<String> {
    let mut sid = PSID::default();
    // SAFETY: HSTRING is NUL-terminated and sid is a writable output.
    unsafe { ConvertStringSidToSidW(&HSTRING::from(id), &mut sid) }.ok()?;
    let result = lookup(sid, id);
    // SAFETY: the preceding conversion allocated sid with LocalAlloc.
    unsafe { LocalFree(Some(HLOCAL(sid.0))) };
    result
}

fn lookup(sid: PSID, id: &str) -> Option<String> {
    let mut name = [0u16; 257];
    let mut domain = [0u16; 257];
    let mut n = name.len() as u32;
    let mut d = domain.len() as u32;
    let mut kind = SID_NAME_USE::default();
    // SAFETY: sid is live until lookup returns. Both output lengths are in UTF-16 units.
    unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut n,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut d,
            &mut kind,
        )
    }
    .ok()?;
    let name = String::from_utf16_lossy(&name[..n as usize]);
    let domain = String::from_utf16_lossy(&domain[..d as usize]);
    Some(display_name(
        &domain,
        &name,
        id,
        super::system::account_domain().as_deref(),
    ))
}

fn display_name(domain: &str, name: &str, sid: &str, computer: Option<&str>) -> String {
    // Keep domain accounts distinct. The three built-in service identities
    // have localized names under NT AUTHORITY, independent of the computer.
    if domain.is_empty()
        || computer.is_some_and(|local| local.eq_ignore_ascii_case(domain))
        || matches!(sid, "S-1-5-18" | "S-1-5-19" | "S-1-5-20")
    {
        name.to_owned()
    } else {
        format!(r"{domain}\{name}")
    }
}

/// The token's groups, enabled or deny-only, as SID strings.
pub(super) fn token_groups(token: &OwnedHandle) -> anyhow::Result<Vec<String>> {
    let buffer = token_information(token, TokenGroups)?;
    // SAFETY: filled by GetTokenInformation with a TOKEN_GROUPS at its start,
    // aligned for it, followed by its `GroupCount` entries.
    let groups = unsafe {
        let groups = &*buffer.as_ptr().cast::<TOKEN_GROUPS>();
        std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize)
    };
    groups.iter().map(|group| sid_string(group.Sid)).collect()
}

/// Whether the token is elevated.
pub(super) fn token_elevated(token: &OwnedHandle) -> anyhow::Result<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut len = 0u32;
    // SAFETY: `elevation` is writable for the size passed, which must be
    // exactly its own (a larger buffer is refused for this class).
    unsafe {
        GetTokenInformation(
            raw(token),
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    }
    .context("GetTokenInformation(TokenElevation) failed")?;
    Ok(elevation.TokenIsElevated != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_service_names_are_short_but_domain_users_stay_qualified() {
        let name = |domain, sid| display_name(domain, "alex", sid, Some("PC"));
        assert_eq!(name("pc", "S-1-5-21-1"), "alex");
        assert_eq!(name("WORK", "S-1-5-21-2"), r"WORK\alex");
        assert_eq!(name("NT SERVICE", "S-1-5-80-1"), r"NT SERVICE\alex");
        for sid in ["S-1-5-18", "S-1-5-19", "S-1-5-20"] {
            let label = account_name(sid).expect("well-known account");
            assert!(!label.is_empty() && !label.contains('\\'), "{label}");
        }
    }
}
