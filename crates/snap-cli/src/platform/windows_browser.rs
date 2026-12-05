//! Native support for browser discovery and private profile directories.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
    ERROR_SUCCESS, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
    RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub(crate) fn browser_app_paths(name: &str) -> Vec<PathBuf> {
    let subkey: Vec<u16> = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{name}")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut paths = Vec::new();
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY] {
            let flags = RRF_RT_REG_SZ | view;
            let mut size = 0;
            // SAFETY: the subkey is NUL-terminated. Null value selects the
            // default value and null data requests its required size.
            let status = unsafe {
                RegGetValueW(
                    hive,
                    subkey.as_ptr(),
                    null(),
                    flags,
                    null_mut(),
                    null_mut(),
                    &mut size,
                )
            };
            if status != ERROR_SUCCESS || !(2..=65536).contains(&size) || size % 2 != 0 {
                continue;
            }
            let mut data = vec![0_u16; size as usize / 2];
            // SAFETY: data owns a buffer of size bytes. The API checks the
            // capacity if the value changes between the two reads.
            let status = unsafe {
                RegGetValueW(
                    hive,
                    subkey.as_ptr(),
                    null(),
                    flags,
                    null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if status == ERROR_SUCCESS {
                if let Some(path) = registry_executable(&data) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

fn registry_executable(data: &[u16]) -> Option<PathBuf> {
    let end = data.iter().position(|unit| *unit == 0)?;
    let value = &data[..end];
    let quote = u16::from(b'"');
    let unquoted = value
        .strip_prefix(&[quote])
        .and_then(|s| s.strip_suffix(&[quote]))
        .unwrap_or(value);
    let path = PathBuf::from(OsString::from_wide(unquoted));
    path.is_absolute().then_some(path)
}

/// Read PE version metadata without launching the executable.
pub(crate) fn browser_product_name(path: &Path) -> Option<String> {
    let mut path: Vec<u16> = path.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return None;
    }
    path.push(0);
    // SAFETY: the path is NUL-terminated; the unused out pointer is optional.
    let bytes = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), null_mut()) };
    if !(1..=1_048_576).contains(&bytes) {
        return None;
    }
    let mut data = vec![0_u16; (bytes as usize).div_ceil(size_of::<u16>())];
    // SAFETY: data is writable for at least the advertised byte count.
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, bytes, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }

    version_words(&data, r"\VarFileInfo\Translation", size_of::<u16>())?
        .chunks_exact(2)
        .find_map(|pair| {
            let key = format!(
                r"\StringFileInfo\{:04x}{:04x}\ProductName",
                pair[0], pair[1]
            );
            let product = version_words(&data, &key, 1)?;
            let end = product
                .iter()
                .position(|&word| word == 0)
                .unwrap_or(product.len());
            String::from_utf16(&product[..end]).ok()
        })
}

fn version_words<'a>(
    data: &'a [u16],
    key: &str,
    length_units_per_word: usize,
) -> Option<&'a [u16]> {
    let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let mut value = null_mut();
    let mut len = 0;
    // SAFETY: data contains a version block populated by GetFileVersionInfoW.
    // The output pointer is range-checked before indexing the original slice.
    if unsafe { VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut value, &mut len) } == 0 {
        return None;
    }
    let offset = (value as usize).checked_sub(data.as_ptr() as usize)?;
    if offset % size_of::<u16>() != 0 {
        return None;
    }
    data.get(offset / size_of::<u16>()..)?
        .get(..len as usize / length_units_per_word)
}

pub(crate) fn profile_nonce() -> io::Result<u128> {
    let mut bytes = [0_u8; 16];
    // SAFETY: the system RNG takes a null algorithm handle with this flag
    // and writes exactly the specified size into the live output buffer.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other("Windows system RNG failed"));
    }
    Ok(u128::from_ne_bytes(bytes))
}

pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut path: Vec<u16> = path.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "browser profile path contains a NUL",
        ));
    }
    path.push(0);
    // Protect the DACL from parent inheritance and give the Windows user
    // full access. Child files and directories inherit that user's ACE.
    let sid = current_user_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;OICI;FA;;;{sid})")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor = null_mut();
    // SAFETY: SDDL is NUL-terminated and descriptor is an out pointer. On
    // success the allocated descriptor stays live through CreateDirectoryW.
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = check(CreateDirectoryW(path.as_ptr(), &attrs));
        LocalFree(descriptor);
        result
    }
}

fn current_user_sid() -> io::Result<String> {
    let mut token = null_mut();
    // TOKEN_USER contains a pointer to the SID written into the same buffer.
    // A usize array provides pointer alignment for TOKEN_USER and its SID.
    let mut storage = [0_usize;
        (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
    let mut used = 0;
    let mut string = null_mut();
    // SAFETY: the pseudo-process handle is valid. On success the token
    // is owned, storage contains an initialized TOKEN_USER and live SID,
    // and ConvertSidToStringSidW returns an owned NUL-terminated buffer.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            size_of_val(&storage) as u32,
            &mut used,
        ))?;
        let user = &*storage.as_ptr().cast::<TOKEN_USER>();
        check(ConvertSidToStringSidW(user.User.Sid, &mut string))?;
        let len = (0..)
            .position(|index| *string.add(index) == 0)
            .expect("Win32 SID string is NUL-terminated");
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(string, len));
        LocalFree(string.cast());
        Ok(sid)
    }
}

pub(crate) fn transient_profile_lock(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(|code| code as u32),
        Some(
            ERROR_ACCESS_DENIED
                | ERROR_SHARING_VIOLATION
                | ERROR_LOCK_VIOLATION
                | ERROR_DIR_NOT_EMPTY
        )
    )
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_product_name_from_a_native_pe_version_resource() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let kernel = windows.join(r"System32\kernel32.dll");
        assert!(browser_product_name(&kernel).is_some_and(|name| !name.is_empty()));
    }

    #[test]
    fn app_paths_default_value_accepts_absolute_paths_and_optional_quotes() {
        let encode = |value: &str| value.encode_utf16().chain([0]).collect::<Vec<_>>();
        let expected = PathBuf::from(r"C:\Program Files\Browser\browser.exe");
        assert_eq!(
            registry_executable(&encode(r"C:\Program Files\Browser\browser.exe")),
            Some(expected.clone())
        );
        assert_eq!(
            registry_executable(&encode(r#""C:\Program Files\Browser\browser.exe""#)),
            Some(expected)
        );
        assert!(registry_executable(&encode(r"Browser\browser.exe")).is_none());
        assert!(registry_executable(&[65]).is_none());
    }

    #[test]
    fn windows_cleanup_retries_locks_and_not_unrelated_errors() {
        for code in [
            ERROR_ACCESS_DENIED,
            ERROR_SHARING_VIOLATION,
            ERROR_LOCK_VIOLATION,
            ERROR_DIR_NOT_EMPTY,
        ] {
            assert!(transient_profile_lock(&io::Error::from_raw_os_error(
                code as i32
            )));
        }
        assert!(!transient_profile_lock(&io::Error::from_raw_os_error(3)));
    }
}
