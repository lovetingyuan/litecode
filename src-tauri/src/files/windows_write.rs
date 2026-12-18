use crate::error::{AppError, Result, windows_io};
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    mem::size_of,
    os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}},
    path::Path,
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_INVALID_OWNER,
            ERROR_NOT_ALL_ASSIGNED, ERROR_NOT_SUPPORTED, ERROR_PRIVILEGE_NOT_HELD,
            ERROR_UNABLE_TO_MOVE_REPLACEMENT, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
            ERROR_UNABLE_TO_REMOVE_REPLACED, GetLastError, HANDLE, LUID,
        },
        Security::{
            AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, GetFileSecurityW,
            LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, PSECURITY_DESCRIPTOR,
            SE_BACKUP_NAME, SE_DACL_PROTECTED, SE_PRIVILEGE_ENABLED, SE_RESTORE_NAME,
            SECURITY_ATTRIBUTES, SetSecurityDescriptorControl, TOKEN_ADJUST_PRIVILEGES,
            TOKEN_PRIVILEGES, TOKEN_PRIVILEGES_ATTRIBUTES, TOKEN_QUERY,
        },
        Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
            FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES,
            FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_DATA, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
            FileBasicInfo, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
            REPLACE_FILE_FLAGS, ReplaceFileW, SetFileAttributesW, SetFileInformationByHandle,
            SYNCHRONIZE,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    core::PCWSTR,
};

const SHARE_ALL: windows::Win32::Storage::FileSystem::FILE_SHARE_MODE =
    windows::Win32::Storage::FileSystem::FILE_SHARE_MODE(
        FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0,
    );

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn without_readonly(attrs: u32) -> u32 {
    let cleared = attrs & !FILE_ATTRIBUTE_READONLY.0;
    if cleared == 0 {
        FILE_ATTRIBUTE_NORMAL.0
    } else {
        cleared
    }
}

pub(crate) fn is_wsl_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let lower = text.to_ascii_lowercase();
    lower.starts_with(r"\\wsl$\")
        || lower.starts_with(r"\\wsl.localhost\")
        || lower.starts_with(r"\\?\unc\wsl$\")
        || lower.starts_with(r"\\?\unc\wsl.localhost\")
}

/// Prepare a temporary file in `parent` carrying the destination's protected DACL.
///
/// Only `DACL_SECURITY_INFORMATION` is copied (never `OWNER` / `GROUP`) so files owned
/// by `Administrators`, `SYSTEM`, or another account do not fail with `ERROR_INVALID_OWNER`.
pub(crate) fn prepare(path: &Path, parent: &Path) -> Result<(tempfile::NamedTempFile, bool)> {
    let create_temp_error = AppError::io_at("create_temporary_file");
    match fs::metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let temp = tempfile::NamedTempFile::new_in(parent).map_err(create_temp_error)?;
            return Ok((temp, false));
        }
        Err(error) => return Err(AppError::io_at("inspect_destination")(error)),
        Ok(_) => (),
    }
    let name = wide(path);
    let info = DACL_SECURITY_INFORMATION;
    let mut needed = 0;
    let _ = unsafe { GetFileSecurityW(PCWSTR(name.as_ptr()), info.0, None, 0, &mut needed) };
    if needed == 0 {
        return Err(AppError::io_at("read_destination_security")(
            io::Error::last_os_error(),
        ));
    }
    let mut storage = vec![0u32; (needed as usize).div_ceil(4)];
    let descriptor = PSECURITY_DESCRIPTOR(storage.as_mut_ptr().cast());
    unsafe {
        GetFileSecurityW(
            PCWSTR(name.as_ptr()),
            info.0,
            Some(descriptor),
            needed,
            &mut needed,
        )
        .ok()
        .map_err(|error| AppError::io_at("read_destination_security")(windows_io(error)))?;
        // Do not inherit extra access from the temporary file's parent directory.
        SetSecurityDescriptorControl(descriptor, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
            .map_err(|error| AppError::io_at("protect_temporary_file")(windows_io(error)))?;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    let temp = tempfile::Builder::new()
        .make_in(parent, |temp_path| {
            let name = wide(temp_path);
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    0xC000_0000,
                    SHARE_ALL,
                    Some(&attributes),
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            }
            .map_err(windows_io)?;
            Ok(unsafe { File::from_raw_handle(handle.0) })
        })
        .map_err(create_temp_error)?;
    Ok((temp, true))
}

pub(crate) fn replace(path: &Path, temp: &Path) -> Result<()> {
    let backup_dir = tempfile::Builder::new()
        .prefix(".litecode-save-")
        .tempdir_in(path.parent().unwrap())
        .map_err(AppError::io_at("create_backup_directory"))?;
    let backup_path = backup_dir.path().join("original");
    let backup = wide(&backup_path);
    let destination = wide(path);
    let temp = wide(temp);
    // ReplaceFile preserves the original DACL and other file metadata; fail closed on ACL errors.
    let result = unsafe {
        ReplaceFileW(
            PCWSTR(destination.as_ptr()),
            PCWSTR(temp.as_ptr()),
            PCWSTR(backup.as_ptr()),
            REPLACE_FILE_FLAGS(0),
            None,
            None,
        )
    }
    .map_err(windows_io);
    if let Err(error) = result {
        let error = AppError::io_at("replace_file")(error);
        // Some ReplaceFile failures leave the original under the backup name.
        if backup_path.try_exists().unwrap_or(true) {
            if !path.try_exists().unwrap_or(true)
                && crate::file_moves::rename_no_replace(&backup_path, path).is_ok()
            {
                return Err(error);
            }
            let preserved = backup_dir.keep().join("original");
            let mut preserved_error = AppError::new(
                "io",
                format!(
                    "{}; original preserved in {}",
                    error.message,
                    preserved.display()
                ),
            );
            preserved_error.io_stage = Some("preserve_original_after_replace");
            return Err(preserved_error);
        }
        return Err(error);
    }
    Ok(())
}

/// Errors where temp-file + `ReplaceFileW` failed due to permission/owner/attribute/FS limitations
/// rather than a sharing violation or a broken replace that left a backup behind.
pub(crate) fn should_fallback_in_place(error: &AppError) -> bool {
    if error.io_stage == Some("preserve_original_after_replace") {
        return false;
    }
    matches!(
        error.os_error,
        Some(code)
            if code == ERROR_ACCESS_DENIED.0 as i32
                || code == ERROR_INVALID_FUNCTION.0 as i32
                || code == ERROR_NOT_SUPPORTED.0 as i32
                || code == ERROR_INVALID_OWNER.0 as i32
                || code == ERROR_PRIVILEGE_NOT_HELD.0 as i32
                || code == ERROR_UNABLE_TO_MOVE_REPLACEMENT.0 as i32
                || code == ERROR_UNABLE_TO_MOVE_REPLACEMENT_2.0 as i32
                || code == ERROR_UNABLE_TO_REMOVE_REPLACED.0 as i32
    )
}

/// RAII guard that temporarily enables a single Win32 privilege on the current process token
/// and restores its previous state on drop.
struct PrivilegeGuard {
    token: OwnedHandle,
    luid: LUID,
}

impl PrivilegeGuard {
    fn enable(name: PCWSTR) -> Option<Self> {
        let mut raw_token = HANDLE::default();
        unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut raw_token,
            )
            .ok()?;
        }
        let token = unsafe { OwnedHandle::from_raw_handle(raw_token.0) };
        let mut luid = LUID::default();
        unsafe { LookupPrivilegeValueW(None, name, &mut luid).ok()? };
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        unsafe {
            AdjustTokenPrivileges(
                HANDLE(token.as_raw_handle()),
                false,
                Some(&privileges),
                0,
                None,
                None,
            )
            .ok()?;
            if GetLastError() == ERROR_NOT_ALL_ASSIGNED {
                return None;
            }
        }
        Some(Self { token, luid })
    }
}

impl Drop for PrivilegeGuard {
    fn drop(&mut self) {
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: self.luid,
                Attributes: TOKEN_PRIVILEGES_ATTRIBUTES(0),
            }],
        };
        let _ = unsafe {
            AdjustTokenPrivileges(
                HANDLE(self.token.as_raw_handle()),
                false,
                Some(&privileges),
                0,
                None,
                None,
            )
        };
    }
}

fn open_existing_for_write(path: &Path, backup_semantics: bool) -> io::Result<File> {
    let name = wide(path);
    let flags = if backup_semantics {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    // Request only FILE_WRITE_DATA | SYNCHRONIZE so files whose DACL omits
    // READ_CONTROL / FILE_WRITE_ATTRIBUTES / FILE_WRITE_EA can still be saved.
    // OPEN_EXISTING works on HIDDEN and SYSTEM files (unlike CREATE_ALWAYS) and
    // preserves Owner, DACL, SACL, attributes, hard links, and Alternate Data Streams.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_WRITE_DATA.0 | SYNCHRONIZE.0,
            SHARE_ALL,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(windows_io)?;
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

fn create_new_with_restore_privilege(path: &Path) -> io::Result<File> {
    let _guard = PrivilegeGuard::enable(SE_RESTORE_NAME)
        .ok_or_else(|| io::Error::from_raw_os_error(ERROR_ACCESS_DENIED.0 as i32))?;
    let name = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_GENERIC_WRITE.0,
            SHARE_ALL,
            None,
            CREATE_NEW,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(windows_io)?;
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

fn read_attributes(path: &Path) -> Option<u32> {
    let name = wide(path);
    let attrs = unsafe { GetFileAttributesW(PCWSTR(name.as_ptr())) };
    (attrs != INVALID_FILE_ATTRIBUTES).then_some(attrs)
}

fn set_attributes_direct(path: &Path, attrs: u32) -> io::Result<()> {
    let name = wide(path);
    unsafe { SetFileAttributesW(PCWSTR(name.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }
        .map_err(windows_io)
}

fn set_attributes_with_backup_semantics(path: &Path, attrs: u32) -> io::Result<()> {
    let name = wide(path);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            SHARE_ALL,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(windows_io)?;
    let file = unsafe { File::from_raw_handle(handle.0) };
    // Zero timestamps tell Windows to leave all file timestamps unchanged.
    let info = FILE_BASIC_INFO {
        FileAttributes: attrs,
        ..Default::default()
    };
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            (&info as *const FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    }
    .map_err(windows_io)
}

fn restore_attributes(path: &Path, attrs: u32, use_restore_privilege: bool) {
    if set_attributes_direct(path, attrs).is_ok() {
        return;
    }
    if use_restore_privilege && let Some(_guard) = PrivilegeGuard::enable(SE_RESTORE_NAME) {
        let _ = set_attributes_with_backup_semantics(path, attrs);
    }
}

fn rewrite_handle(file: &mut File, bytes: &[u8], original: Option<&[u8]>) -> Result<()> {
    let mut write_all = |data: &[u8]| -> io::Result<()> {
        file.rewind()?;
        file.set_len(0)?;
        file.write_all(data)?;
        file.sync_all()
    };
    if let Err(error) = write_all(bytes) {
        if let Some(original) = original {
            let _ = write_all(original);
        }
        return Err(AppError::io_at("write_in_place")(error));
    }
    Ok(())
}

/// Write `bytes` into an existing file in place, preserving its owner, DACL, SACL,
/// hard links, Alternate Data Streams, and `HIDDEN` / `SYSTEM` attributes.
///
/// Escalation order:
/// 1. Direct `OPEN_EXISTING` in-place write.
/// 2. If `ERROR_ACCESS_DENIED` and `FILE_ATTRIBUTE_READONLY` is set, clear `READONLY`
///    (restoring it if the subsequent write fails) and retry.
/// 3. When `allow_restore_privilege` is true (elevated process only) and access is still
///    denied (e.g. owned by `TrustedInstaller` or DACL restricts `Administrators`),
///    temporarily enable `SeRestorePrivilege` and open with `FILE_FLAG_BACKUP_SEMANTICS`
///    without altering the file's owner or DACL.
pub(crate) fn write_in_place(
    path: &Path,
    bytes: &[u8],
    original: Option<&[u8]>,
    allow_restore_privilege: bool,
) -> Result<()> {
    let owned_original;
    let original = match original {
        Some(data) => Some(data),
        None => {
            owned_original = read_bytes(path, allow_restore_privilege).ok();
            owned_original.as_deref()
        }
    };

    let first_error = match open_existing_for_write(path, false) {
        Ok(mut file) => return rewrite_handle(&mut file, bytes, original),
        Err(error) => error,
    };

    if first_error.raw_os_error() != Some(ERROR_ACCESS_DENIED.0 as i32) {
        return Err(AppError::io_at("open_in_place")(first_error));
    }

    let original_attrs = read_attributes(path);
    let is_readonly = original_attrs.is_some_and(|a| (a & FILE_ATTRIBUTE_READONLY.0) != 0);
    let mut cleared_readonly = false;

    if is_readonly
        && let Some(attrs) = original_attrs
        && set_attributes_direct(path, without_readonly(attrs)).is_ok()
    {
        cleared_readonly = true;
        match open_existing_for_write(path, false) {
            Ok(mut file) => {
                let result = rewrite_handle(&mut file, bytes, original);
                if result.is_err() {
                    restore_attributes(path, attrs, allow_restore_privilege);
                }
                return result;
            }
            Err(error) if error.raw_os_error() != Some(ERROR_ACCESS_DENIED.0 as i32) => {
                restore_attributes(path, attrs, allow_restore_privilege);
                return Err(AppError::io_at("open_in_place")(error));
            }
            Err(_) => (),
        }
    }

    if allow_restore_privilege && let Some(guard) = PrivilegeGuard::enable(SE_RESTORE_NAME) {
        if is_readonly
            && !cleared_readonly
            && let Some(attrs) = original_attrs
            && set_attributes_with_backup_semantics(path, without_readonly(attrs)).is_ok()
        {
            cleared_readonly = true;
        }
        let opened = open_existing_for_write(path, true);
        // Drop SeRestorePrivilege as soon as the handle is obtained.
        drop(guard);
        match opened {
            Ok(mut file) => {
                let result = rewrite_handle(&mut file, bytes, original);
                if result.is_err() && cleared_readonly && let Some(attrs) = original_attrs {
                    restore_attributes(path, attrs, true);
                }
                return result;
            }
            Err(error) => {
                if cleared_readonly && let Some(attrs) = original_attrs {
                    restore_attributes(path, attrs, true);
                }
                return Err(AppError::io_at("open_in_place_privileged")(error));
            }
        }
    }

    if cleared_readonly && let Some(attrs) = original_attrs {
        restore_attributes(path, attrs, allow_restore_privilege);
    }
    Err(AppError::io_at("open_in_place")(first_error))
}

/// Read file bytes with minimal access fallback (`FILE_READ_DATA | SYNCHRONIZE`),
/// and optionally `SeBackupPrivilege` + `FILE_FLAG_BACKUP_SEMANTICS` when running elevated
/// on a file whose DACL restricts read access.
pub(crate) fn read_bytes(path: &Path, allow_backup_privilege: bool) -> io::Result<Vec<u8>> {
    let read_handle = |access: u32, flags: FILE_FLAGS_AND_ATTRIBUTES| -> io::Result<Vec<u8>> {
        let name = wide(path);
        let handle = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                access,
                SHARE_ALL,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        }
        .map_err(windows_io)?;
        let mut file = unsafe { File::from_raw_handle(handle.0) };
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut file, &mut bytes)?;
        Ok(bytes)
    };
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) => {
            if let Ok(bytes) = read_handle(FILE_READ_DATA.0 | SYNCHRONIZE.0, FILE_ATTRIBUTE_NORMAL)
            {
                return Ok(bytes);
            }
            if allow_backup_privilege
                && let Some(guard) = PrivilegeGuard::enable(SE_BACKUP_NAME)
            {
                let result = read_handle(FILE_GENERIC_READ.0, FILE_FLAG_BACKUP_SEMANTICS);
                drop(guard);
                return result;
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

/// Save a file from an elevated process:
/// - Existing files are written in place (preserving Owner, DACL, SACL, attributes, hard links).
/// - New files are created atomically, falling back to `SeRestorePrivilege` creation if the
///   parent directory DACL restricts `Administrators`.
pub(crate) fn write_elevated(path: &Path, bytes: &[u8], original: Option<&[u8]>) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::new("path", "Path has no parent"))?;
    let exists = match fs::metadata(path) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) => {
            read_attributes(path).is_some()
        }
        Err(error) => return Err(AppError::io_at("inspect_destination")(error)),
    };
    if exists {
        return write_in_place(path, bytes, original, true);
    }
    if !parent.is_dir() {
        fs::create_dir_all(parent).map_err(AppError::io_at("create_parent_directory"))?;
    }
    let temp = tempfile::NamedTempFile::new_in(parent);
    match temp {
        Ok(mut temp) => {
            temp.write_all(bytes)
                .map_err(AppError::io_at("write_temporary_file"))?;
            temp.as_file()
                .sync_all()
                .map_err(AppError::io_at("sync_temporary_file"))?;
            temp.persist_noclobber(path)
                .map_err(|e| AppError::io_at("commit_new_file")(e.error))?;
            Ok(())
        }
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED.0 as i32) => {
            let mut file = create_new_with_restore_privilege(path)
                .map_err(AppError::io_at("create_new_privileged"))?;
            if let Err(write_error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                drop(file);
                let _ = fs::remove_file(path);
                return Err(AppError::io_at("write_new_privileged")(write_error));
            }
            Ok(())
        }
        Err(error) => Err(AppError::io_at("create_temporary_file")(error)),
    }
}
