use crate::error::{AppError, Result};
use encoding_rs::{GBK, UTF_16BE, UTF_16LE};
use memchr::{memchr, memmem};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

#[cfg(windows)]
mod save_diagnostics;
#[cfg(windows)]
mod windows_write;
#[cfg(windows)]
pub(crate) use save_diagnostics::{retry as retry_save, retry_sharing};
#[cfg(windows)]
pub(crate) use windows_write::is_wsl_path;

pub const LARGE_FILE: u64 = 20 * 1024 * 1024;
pub const MAX_FILE: u64 = 100 * 1024 * 1024;
/// Minimum file size for using `(len, modified)` stamp caching to skip redundant
/// full-file disk reads and SHA-256 re-hashing on save. Small files always verify
/// by reading content directly so rapid same-millisecond rewrites cannot collide.
const STAMP_CACHE_MIN_BYTES: u64 = 256 * 1024;
const MAX_REVISION_CACHE: usize = 512;

struct FileStamp {
    len: u64,
    modified: SystemTime,
    revision: String,
}

fn revision_cache() -> &'static Mutex<HashMap<PathBuf, FileStamp>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, FileStamp>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

fn remember_revision(path: &Path, len: u64, modified: SystemTime, revision: &str) {
    if len < STAMP_CACHE_MIN_BYTES {
        return;
    }
    let mut cache = revision_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cache.len() >= MAX_REVISION_CACHE {
        cache.clear();
    }
    cache.insert(
        cache_key(path),
        FileStamp {
            len,
            modified,
            revision: revision.to_owned(),
        },
    );
}

fn invalidate_revision(path: &Path) {
    let mut cache = revision_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    cache.remove(&cache_key(path));
}

fn matches_cached_revision(path: &Path, expected: &str) -> bool {
    let Some((len, modified)) = file_stamp(path) else {
        return false;
    };
    if len < STAMP_CACHE_MIN_BYTES {
        return false;
    }
    let cache = revision_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    cache
        .get(&cache_key(path))
        .is_some_and(|stamp| stamp.len == len && stamp.modified == modified && stamp.revision == expected)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskDocument {
    pub path: String,
    pub text: String,
    pub revision: String,
    pub encoding: String,
    pub eol: String,
}

pub fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn decode(bytes: &[u8], preferred: Option<&str>) -> Result<(String, String)> {
    let (text, encoding, errors) =
        if bytes.starts_with(&[0xff, 0xfe]) || preferred == Some("utf16le") {
            let data = bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(bytes);
            let (s, e) = UTF_16LE.decode_without_bom_handling(data);
            (s.into_owned(), "utf16le", e)
        } else if bytes.starts_with(&[0xfe, 0xff]) || preferred == Some("utf16be") {
            let data = bytes.strip_prefix(&[0xfe, 0xff]).unwrap_or(bytes);
            let (s, e) = UTF_16BE.decode_without_bom_handling(data);
            (s.into_owned(), "utf16be", e)
        } else if preferred == Some("gbk") {
            let (s, e) = GBK.decode_without_bom_handling(bytes);
            (s.into_owned(), "gbk", e)
        } else {
            let bom = bytes.starts_with(&[0xef, 0xbb, 0xbf]);
            let data = if bom { &bytes[3..] } else { bytes };
            let s = std::str::from_utf8(data).map_err(|_| {
                AppError::new(
                    "encoding",
                    "This file is not valid UTF-8. Reopen with GBK or UTF-16 encoding.",
                )
            })?;
            (s.to_string(), if bom { "utf8bom" } else { "utf8" }, false)
        };
    if errors {
        return Err(AppError::new(
            "encoding",
            "Invalid byte sequence for the selected encoding; file was not changed.",
        ));
    }
    if memchr(0, text.as_bytes()).is_some() {
        return Err(AppError::new(
            "binary",
            "Binary files cannot be opened as text.",
        ));
    }
    Ok((text, encoding.into()))
}

fn decode_owned(bytes: Vec<u8>, preferred: Option<&str>) -> Result<(String, String)> {
    // Fast zero-copy path for plain UTF-8 without BOM (the vast majority of text files).
    if preferred != Some("utf16le")
        && preferred != Some("utf16be")
        && preferred != Some("gbk")
        && !bytes.starts_with(&[0xff, 0xfe])
        && !bytes.starts_with(&[0xfe, 0xff])
        && !bytes.starts_with(&[0xef, 0xbb, 0xbf])
    {
        if memchr(0, &bytes).is_some() {
            return Err(AppError::new(
                "binary",
                "Binary files cannot be opened as text.",
            ));
        }
        let text = String::from_utf8(bytes).map_err(|_| {
            AppError::new(
                "encoding",
                "This file is not valid UTF-8. Reopen with GBK or UTF-16 encoding.",
            )
        })?;
        return Ok((text, "utf8".into()));
    }
    decode(&bytes, preferred)
}

fn encode_cow<'a>(text: &'a str, encoding: &str) -> Result<Cow<'a, [u8]>> {
    Ok(match encoding {
        "utf8" => Cow::Borrowed(text.as_bytes()),
        "utf8bom" => {
            let mut out = Vec::with_capacity(3 + text.len());
            out.extend_from_slice(&[0xef, 0xbb, 0xbf]);
            out.extend_from_slice(text.as_bytes());
            Cow::Owned(out)
        }
        "utf16le" => {
            let mut out = Vec::with_capacity(2 + text.len().saturating_mul(2));
            out.extend_from_slice(&[0xff, 0xfe]);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            Cow::Owned(out)
        }
        "utf16be" => {
            let mut out = Vec::with_capacity(2 + text.len().saturating_mul(2));
            out.extend_from_slice(&[0xfe, 0xff]);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            Cow::Owned(out)
        }
        "gbk" => {
            let (bytes, _, errors) = GBK.encode(text);
            if errors {
                return Err(AppError::new(
                    "encoding",
                    "This text contains characters that GBK cannot represent. Save as UTF-8.",
                ));
            }
            bytes
        }
        _ => return Err(AppError::new("encoding", "Unsupported encoding")),
    })
}

pub fn encode(text: &str, encoding: &str) -> Result<Vec<u8>> {
    Ok(encode_cow(text, encoding)?.into_owned())
}

pub fn read(path: &Path, force: bool, encoding: Option<&str>) -> Result<DiskDocument> {
    let meta = fs::metadata(path)?;
    let size = meta.len();
    if size > MAX_FILE {
        return Err(AppError::new(
            "fileTooLarge",
            "Files over 100 MiB require an external large-file editor.",
        ));
    }
    if size > LARGE_FILE && !force {
        return Err(AppError::new(
            "largeFile",
            format!(
                "This file is {:.1} MiB. Continue with language features and minimap disabled?",
                size as f64 / 1048576.0
            ),
        ));
    }
    #[cfg(windows)]
    let bytes = windows_write::read_bytes(path, false)?;
    #[cfg(not(windows))]
    let bytes = fs::read(path)?;
    let revision = hash(&bytes);
    if let Ok(modified) = meta.modified()
        && bytes.len() as u64 == size
    {
        remember_revision(path, size, modified, &revision);
    }
    let (text, encoding) = decode_owned(bytes, encoding)?;
    let eol = if memmem::find(text.as_bytes(), b"\r\n").is_some() {
        "CRLF"
    } else {
        "LF"
    }
    .into();
    Ok(DiskDocument {
        path: path.to_string_lossy().into(),
        text,
        revision,
        encoding,
        eol,
    })
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_with_original(path, bytes, None)
}

fn atomic_write_with_original(path: &Path, bytes: &[u8], original: Option<&[u8]>) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::new("path", "Path has no parent"))?;
    if !parent.is_dir() {
        fs::create_dir_all(parent).map_err(AppError::io_at("create_parent_directory"))?;
    }
    #[cfg(windows)]
    {
        let exists = match fs::metadata(path) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(AppError::io_at("inspect_destination")(error)),
        };
        // WSL files lose Linux permissions and ownership across Windows rename/replace.
        if exists && windows_write::is_wsl_path(path) {
            return windows_write::write_in_place(path, bytes, original, false);
        }
        let atomic_result = (|| -> Result<()> {
            let (mut temp, replacing) = windows_write::prepare(path, parent)?;
            temp.write_all(bytes)
                .map_err(AppError::io_at("write_temporary_file"))?;
            temp.as_file()
                .sync_all()
                .map_err(AppError::io_at("sync_temporary_file"))?;
            if replacing {
                let temp = temp.into_temp_path();
                windows_write::replace(path, &temp)?;
                return Ok(());
            }
            temp.persist_noclobber(path)
                .map_err(|e| AppError::io_at("commit_new_file")(e.error))?;
            Ok(())
        })();
        match atomic_result {
            Ok(()) => Ok(()),
            Err(error) if exists && windows_write::should_fallback_in_place(&error) => {
                windows_write::write_in_place(path, bytes, original, false)
            }
            Err(error) => Err(error),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = original;
        let mut temp = {
            let temp = tempfile::NamedTempFile::new_in(parent)?;
            match fs::metadata(path) {
                Ok(meta) => temp.as_file().set_permissions(meta.permissions())?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
            temp
        };
        temp.write_all(bytes)
            .map_err(AppError::io_at("write_temporary_file"))?;
        temp.as_file()
            .sync_all()
            .map_err(AppError::io_at("sync_temporary_file"))?;
        temp.persist(path).map_err(|e| AppError::from(e.error))?;
        Ok(())
    }
}

fn check_disk_revision(
    path: &Path,
    expected: Option<&str>,
    allow_backup_privilege: bool,
) -> Result<Option<Vec<u8>>> {
    if let Some(expected_revision) = expected
        && !allow_backup_privilege
        && matches_cached_revision(path, expected_revision)
    {
        return Ok(None);
    }
    #[cfg(windows)]
    let current = windows_write::read_bytes(path, allow_backup_privilege);
    #[cfg(not(windows))]
    let current = {
        let _ = allow_backup_privilege;
        fs::read(path)
    };
    match (current, expected) {
        (Ok(bytes), Some(revision)) if hash(&bytes) == revision => Ok(Some(bytes)),
        (Err(e), None) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        (Err(e), _) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(AppError::io_at("read_original")(e))
        }
        _ => Err(AppError::new(
            "conflict",
            "The file changed on disk. Compare or reload it before saving.",
        )),
    }
}

pub fn save(path: &Path, text: &str, encoding: &str, expected: Option<&str>) -> Result<String> {
    let original = check_disk_revision(path, expected, false)?;
    let bytes = encode_cow(text, encoding)?;
    invalidate_revision(path);
    atomic_write_with_original(path, &bytes, original.as_deref())?;
    let next = hash(&bytes);
    if let Some((len, modified)) = file_stamp(path) {
        remember_revision(path, len, modified, &next);
    }
    Ok(next)
}

#[cfg(windows)]
pub fn save_elevated(
    path: &Path,
    text: &str,
    encoding: &str,
    expected: Option<&str>,
) -> Result<String> {
    let original = check_disk_revision(path, expected, true)?;
    let bytes = encode_cow(text, encoding)?;
    invalidate_revision(path);
    windows_write::write_elevated(path, &bytes, original.as_deref())?;
    let next = hash(&bytes);
    if let Some((len, modified)) = file_stamp(path) {
        remember_revision(path, len, modified, &next);
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn atomic_save_preserves_acl_and_protects_temporary_content() {
        use std::os::windows::{fs::OpenOptionsExt, process::CommandExt};
        fn acl(path: &Path, setup: &str) -> String {
            let script = format!(
                "$ErrorActionPreference = 'Stop'; $p = $env:LITECODE_ACL_TEST_PATH; {setup}; [System.IO.File]::GetAccessControl($p).Sddl"
            );
            let result = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .env("LITECODE_ACL_TEST_PATH", path)
                .creation_flags(0x08000000)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stdout).unwrap().trim().to_string()
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("restricted.txt");
        fs::write(&path, "original").unwrap();
        let original = acl(
            &path,
            "$a = [System.IO.File]::GetAccessControl($p); $a.SetAccessRuleProtection($true, $false); $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User; $rule = [System.Security.AccessControl.FileSystemAccessRule]::new($sid, 'FullControl', 'Allow'); $a.AddAccessRule($rule); [System.IO.File]::SetAccessControl($p, $a)",
        );
        let (temp, replacing) = windows_write::prepare(&path, dir.path()).unwrap();
        assert!(replacing);
        assert_eq!(temp.as_file().metadata().unwrap().len(), 0);
        assert_eq!(
            acl(temp.path(), "").replace("D:PAI", "D:P"),
            original.replace("D:PAI", "D:P")
        );
        drop(temp);
        atomic_write(&path, b"secret").unwrap();
        assert_eq!(acl(&path, ""), original);
        assert_eq!(fs::read(&path).unwrap(), b"secret");

        let inherited = acl(
            &path,
            "$a = [System.IO.File]::GetAccessControl($p); $a.SetAccessRuleProtection($false, $true); [System.IO.File]::SetAccessControl($p, $a)",
        );
        atomic_write(&path, b"updated").unwrap();
        assert_eq!(acl(&path, ""), inherited);
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        assert!(atomic_write(&path, b"must not replace").is_err());
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), b"updated");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn saves_readonly_hidden_files_and_falls_back_on_restricted_parent_or_file_acl() {
        use std::os::windows::{ffi::OsStrExt, process::CommandExt};
        use windows::{
            Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_FLAGS_AND_ATTRIBUTES,
                GetFileAttributesW, SetFileAttributesW,
            },
            core::PCWSTR,
        };

        fn run_ps(path: &Path, script: &str) {
            let full = format!("$ErrorActionPreference = 'Stop'; $p = $env:LITECODE_PERM_TEST_PATH; {script}");
            let result = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &full])
                .env("LITECODE_PERM_TEST_PATH", path)
                .creation_flags(0x0800_0000)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }

        struct ResetAcl<'a>(&'a Path);
        impl Drop for ResetAcl<'_> {
            fn drop(&mut self) {
                let _ = std::process::Command::new("icacls.exe")
                    .arg(self.0)
                    .args(["/reset", "/T", "/C", "/Q"])
                    .creation_flags(0x0800_0000)
                    .output();
            }
        }

        // 1. Read-only + Hidden file: saves without elevation and preserves HIDDEN attribute.
        let dir = tempfile::tempdir().unwrap();
        let ro_path = dir.path().join("readonly-hidden.txt");
        let rev = save(&ro_path, "initial", "utf8", None).unwrap();
        let wide: Vec<u16> = ro_path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            SetFileAttributesW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0),
            )
            .unwrap();
        }
        let rev2 = save(&ro_path, "updated", "utf8", Some(&rev)).unwrap();
        assert_eq!(rev2, hash(b"updated"));
        assert_eq!(fs::read_to_string(&ro_path).unwrap(), "updated");
        let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
        assert_eq!(attrs & FILE_ATTRIBUTE_READONLY.0, 0);
        assert_ne!(attrs & FILE_ATTRIBUTE_HIDDEN.0, 0);

        // 2. Parent directory denies creating temp files, while the target file is writable.
        let ro_dir = dir.path().join("locked-parent");
        fs::create_dir(&ro_dir).unwrap();
        let _reset_dir = ResetAcl(&ro_dir);
        let child = ro_dir.join("editable.txt");
        let child_rev = save(&child, "before", "utf8", None).unwrap();
        let link = dir.path().join("editable-hardlink.txt");
        fs::hard_link(&child, &link).unwrap();
        run_ps(
            &child,
            "$a = Get-Acl -LiteralPath $p; $a.SetAccessRuleProtection($true, $false); $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User; $a.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($sid, 'Modify', 'Allow')); Set-Acl -LiteralPath $p -AclObject $a",
        );
        run_ps(
            &ro_dir,
            "$a = Get-Acl -LiteralPath $p; $a.SetAccessRuleProtection($true, $false); $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User; $a.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($sid, 'ReadAndExecute', 'None', 'None', 'Allow')); Set-Acl -LiteralPath $p -AclObject $a",
        );
        let child_rev2 = save(&child, "after-in-place", "utf8", Some(&child_rev)).unwrap();
        assert_eq!(child_rev2, hash(b"after-in-place"));
        // Hard link sees the new content, proving the fallback wrote in place.
        assert_eq!(fs::read_to_string(&link).unwrap(), "after-in-place");

        // 3. File grants only ReadData + WriteData (no ReadPermissions / ChangePermissions / Delete).
        let minimal = dir.path().join("write-data-only.txt");
        let _reset_minimal = ResetAcl(&minimal);
        let min_rev = save(&minimal, "v1", "utf8", None).unwrap();
        run_ps(
            &minimal,
            "$a = Get-Acl -LiteralPath $p; $a.SetAccessRuleProtection($true, $false); $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User; $rights = [System.Security.AccessControl.FileSystemRights]::ReadData -bor [System.Security.AccessControl.FileSystemRights]::WriteData -bor [System.Security.AccessControl.FileSystemRights]::Synchronize; $a.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($sid, $rights, 'Allow')); Set-Acl -LiteralPath $p -AclObject $a",
        );
        let min_rev2 = save(&minimal, "v2", "utf8", Some(&min_rev)).unwrap();
        assert_eq!(min_rev2, hash(b"v2"));
        assert_eq!(windows_write::read_bytes(&minimal, false).unwrap(), b"v2");

        // 4. WSL path detection.
        assert!(is_wsl_path(Path::new(r"\\wsl$\Ubuntu\etc\hosts")));
        assert!(is_wsl_path(Path::new(r"\\wsl.localhost\Ubuntu\etc\hosts")));
        assert!(is_wsl_path(Path::new(
            r"\\?\UNC\wsl.localhost\Ubuntu\home\user\app.rs"
        )));
        assert!(!is_wsl_path(Path::new(
            r"C:\Windows\System32\drivers\etc\hosts"
        )));
        assert!(!is_wsl_path(Path::new(r"\\fileserver\share\notes.txt")));
    }
    #[test]
    fn encoding_roundtrip_and_rejection() {
        for encoding in ["utf8", "utf8bom", "utf16le", "utf16be"] {
            let s = "中文🙂\r\nsecond line\n";
            assert_eq!(
                decode(&encode(s, encoding).unwrap(), Some(encoding))
                    .unwrap()
                    .0,
                s
            );
        }
        let s = "中文\r\n";
        assert_eq!(
            decode(&encode(s, "gbk").unwrap(), Some("gbk")).unwrap().0,
            s
        );
        assert!(encode("🙂", "gbk").is_err());
        assert!(decode(&[0xff], None).is_err());
    }
    #[test]
    fn writes_reject_conflicts_and_preserve_disk() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("测试.txt");
        let r = save(&p, "original", "utf8", None).unwrap();
        fs::write(&p, "external").unwrap();
        assert_eq!(
            save(&p, "unsaved", "utf8", Some(&r)).unwrap_err().code,
            "conflict"
        );
        assert_eq!(fs::read_to_string(&p).unwrap(), "external");
        assert!(save(&p, "oops", "utf8", None).is_err());
    }

    #[test]
    fn large_file_revision_cache_saves_and_detects_external_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.txt");
        let initial = "a".repeat(300 * 1024);
        fs::write(&path, &initial).unwrap();

        let doc = read(&path, false, None).unwrap();
        assert_eq!(doc.encoding, "utf8");
        assert_eq!(doc.text.len(), initial.len());

        let updated = format!("{initial}\nappended");
        let next_rev = save(&path, &updated, "utf8", Some(&doc.revision)).unwrap();
        assert_eq!(next_rev, hash(updated.as_bytes()));

        // External write changes file length; saving with the cached revision must fail.
        fs::write(&path, format!("{updated}!")).unwrap();
        assert_eq!(
            save(&path, "stale", "utf8", Some(&next_rev))
                .unwrap_err()
                .code,
            "conflict"
        );
    }
}
