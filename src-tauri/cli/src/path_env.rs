/// Normalizes a Windows PATH entry for case-insensitive comparison only.
/// Original entries in the user's PATH are never altered.
fn normalize_entry(entry: &str) -> String {
    let trimmed = entry.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(trimmed)
        .trim();
    let mut normalized = unquoted.replace('/', "\\");
    // Preserve drive roots such as `C:\`, while stripping trailing backslashes from normal dirs.
    while normalized.ends_with('\\') && normalized.len() > 3 {
        normalized.pop();
    }
    normalized.to_lowercase()
}

/// Returns `Some(updated)` if `dir` should be appended to `existing`, or `None` if already present.
pub fn add_path_entry(existing: &str, dir: &str) -> Option<String> {
    let target = dir.trim();
    let target_key = normalize_entry(target);
    if target_key.is_empty() {
        return None;
    }

    let entries: Vec<&str> = existing
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();

    if entries
        .iter()
        .any(|entry| normalize_entry(entry) == target_key)
    {
        return None;
    }

    if entries.is_empty() {
        Some(target.to_string())
    } else {
        let mut updated = entries.join(";");
        updated.push(';');
        updated.push_str(target);
        Some(updated)
    }
}

/// Returns `Some(updated)` if `dir` was found and removed from `existing`, or `None` if absent.
pub fn remove_path_entry(existing: &str, dir: &str) -> Option<String> {
    let target_key = normalize_entry(dir);
    if target_key.is_empty() {
        return None;
    }

    let mut removed = false;
    let mut kept = Vec::new();
    for entry in existing.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        if normalize_entry(entry) == target_key {
            removed = true;
        } else {
            kept.push(entry);
        }
    }

    if !removed {
        return None;
    }
    Some(kept.join(";"))
}

#[cfg(windows)]
mod win {
    use super::{add_path_entry, remove_path_entry};
    use std::io;
    use std::path::Path;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, WPARAM};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
        REG_VALUE_TYPE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    };
    use windows::core::PCWSTR;

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn wide_null(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_environment_key() -> io::Result<RegKeyGuard> {
        let subkey = wide_null("Environment");
        let mut handle = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut handle,
            )
        };
        if status.is_err() {
            return Err(io::Error::from_raw_os_error(status.0 as i32));
        }
        Ok(RegKeyGuard(handle))
    }

    fn read_user_path(key: HKEY) -> io::Result<(String, REG_VALUE_TYPE)> {
        let name = wide_null("Path");
        let mut value_type = REG_VALUE_TYPE::default();
        let mut byte_len = 0u32;

        let status = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut value_type),
                None,
                Some(&mut byte_len),
            )
        };

        if status == ERROR_FILE_NOT_FOUND {
            return Ok((String::new(), REG_EXPAND_SZ));
        }
        if status.is_err() {
            return Err(io::Error::from_raw_os_error(status.0 as i32));
        }
        if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
            return Err(io::Error::other(
                "HKCU\\Environment\\Path has an unsupported registry value type",
            ));
        }
        if byte_len == 0 {
            return Ok((String::new(), value_type));
        }

        let mut buffer = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
        let mut actual_len = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut value_type),
                Some(buffer.as_mut_ptr() as *mut u8),
                Some(&mut actual_len),
            )
        };
        if status.is_err() {
            return Err(io::Error::from_raw_os_error(status.0 as i32));
        }

        let u16_len = (actual_len as usize) / 2;
        let slice = &buffer[..u16_len.min(buffer.len())];
        let trimmed_len = slice
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(slice.len());
        Ok((String::from_utf16_lossy(&slice[..trimmed_len]), value_type))
    }

    fn write_user_path(key: HKEY, value: &str, original_type: REG_VALUE_TYPE) -> io::Result<()> {
        let name = wide_null("Path");
        if value.is_empty() {
            let status = unsafe { RegDeleteValueW(key, PCWSTR(name.as_ptr())) };
            if status.is_err() && status != ERROR_FILE_NOT_FOUND {
                return Err(io::Error::from_raw_os_error(status.0 as i32));
            }
            return Ok(());
        }

        let write_type = if original_type == REG_EXPAND_SZ || value.contains('%') {
            REG_EXPAND_SZ
        } else {
            REG_SZ
        };
        let wide = wide_null(value);
        let bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        let status =
            unsafe { RegSetValueExW(key, PCWSTR(name.as_ptr()), Some(0), write_type, Some(bytes)) };
        if status.is_err() {
            return Err(io::Error::from_raw_os_error(status.0 as i32));
        }
        Ok(())
    }

    fn broadcast_environment_change() {
        let env = wide_null("Environment");
        unsafe {
            let _ = SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(env.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                5000,
                None,
            );
            // Suppress unused import warning on HWND if signature uses HWND_BROADCAST directly.
            let _ = HWND::default();
        }
    }

    pub fn register_user_path(dir: &Path) -> io::Result<()> {
        let dir_str = dir
            .to_str()
            .ok_or_else(|| io::Error::other("Installation directory is not valid Unicode"))?;
        let key = open_environment_key()?;
        let (existing, value_type) = read_user_path(key.0)?;
        if let Some(updated) = add_path_entry(&existing, dir_str) {
            write_user_path(key.0, &updated, value_type)?;
            broadcast_environment_change();
        }
        Ok(())
    }

    pub fn unregister_user_path(dir: &Path) -> io::Result<()> {
        let dir_str = dir
            .to_str()
            .ok_or_else(|| io::Error::other("Installation directory is not valid Unicode"))?;
        let key = open_environment_key()?;
        let (existing, value_type) = read_user_path(key.0)?;
        if let Some(updated) = remove_path_entry(&existing, dir_str) {
            write_user_path(key.0, &updated, value_type)?;
            broadcast_environment_change();
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use win::{register_user_path, unregister_user_path};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_entry_once_and_preserves_existing_variables() {
        let base = r"%USERPROFILE%\.cargo\bin;C:\Tools\Git\cmd";
        let bin = r"C:\Users\Alice\AppData\Local\LiteCode\bin";
        let added = add_path_entry(base, bin).unwrap();
        assert_eq!(added, format!("{base};{bin}"));

        // Idempotent across casing, slashes, trailing backslash, and quotes.
        assert_eq!(add_path_entry(&added, bin), None);
        assert_eq!(
            add_path_entry(&added, r"c:/users/alice/appdata/local/litecode/bin\"),
            None
        );
        assert_eq!(
            add_path_entry(&format!(r#""{bin}";C:\Other"#), bin),
            None
        );
        assert_eq!(add_path_entry("", bin).unwrap(), bin);
    }

    #[test]
    fn removes_only_matching_entries_and_handles_very_long_paths() {
        let mut long_entries: Vec<String> = (0..300)
            .map(|i| format!(r"C:\LongPathSegmentDirectoryNumber{i:04}\bin"))
            .collect();
        let target = r"C:\Users\Alice\AppData\Local\LiteCode\bin";
        long_entries.push(target.to_string());
        let joined = long_entries.join(";");
        assert!(joined.len() > 10_000);

        let removed = remove_path_entry(&joined, &format!("{target}\\")).unwrap();
        assert_eq!(removed, long_entries[..300].join(";"));
        assert_eq!(remove_path_entry(&removed, target), None);
        assert_eq!(remove_path_entry(target, target).unwrap(), "");
    }
}
