use crate::args::{FileTarget, LaunchRequest, MAX_PATH_BYTES, MAX_TARGETS, WindowMode};
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Path, PathBuf};

pub const MAGIC_NEW_WINDOW: &[u8; 4] = b"LCA1";
pub const MAGIC_OPEN_V1: &[u8; 4] = b"LCO1";
pub const MAGIC_V2: &[u8; 4] = b"LCC2";
pub const ACK: &[u8; 4] = b"ACK1";

/// Upper bound for a complete v2 request payload (header excluded).
pub const MAX_FRAME_BYTES: usize = MAX_TARGETS * (MAX_PATH_BYTES + 16) + 16;

pub fn pipe_name(directory: &Path) -> io::Result<String> {
    let canonical = std::fs::canonicalize(directory)?
        .to_string_lossy()
        .to_lowercase();
    let digest = Sha256::digest(canonical.as_bytes());
    Ok(format!(r"\\.\pipe\LiteCode-{digest:x}"))
}

pub fn encode_request(request: &LaunchRequest) -> io::Result<Vec<u8>> {
    if request.targets.len() > MAX_TARGETS {
        return Err(io::Error::other("Too many targets in launch request"));
    }

    let mut payload = Vec::new();
    payload.push(encode_window_mode(request.window_mode));
    payload.extend_from_slice(&(request.targets.len() as u32).to_le_bytes());

    for target in &request.targets {
        let path_bytes = encode_path(&target.path)?;
        payload.extend_from_slice(&target.line.unwrap_or(0).to_le_bytes());
        payload.extend_from_slice(&target.column.unwrap_or(0).to_le_bytes());
        payload.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
        payload.extend_from_slice(&path_bytes);
    }

    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::other("Launch request exceeds maximum frame size"));
    }

    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(MAGIC_V2);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

pub fn decode_v2_payload(payload: &[u8]) -> io::Result<LaunchRequest> {
    let mut cursor = 0;

    let mode_byte = *payload
        .get(cursor)
        .ok_or_else(|| io::Error::other("Truncated launch request mode"))?;
    cursor += 1;
    let window_mode = decode_window_mode(mode_byte)?;

    let count = read_u32(payload, &mut cursor)? as usize;
    if count > MAX_TARGETS {
        return Err(io::Error::other("Too many targets in launch request"));
    }

    let mut targets = Vec::with_capacity(count);
    for _ in 0..count {
        let line = match read_u32(payload, &mut cursor)? {
            0 => None,
            value => Some(value),
        };
        let column = match read_u32(payload, &mut cursor)? {
            0 => None,
            value => Some(value),
        };
        let path_len = read_u32(payload, &mut cursor)? as usize;
        if path_len == 0 || path_len > MAX_PATH_BYTES {
            return Err(io::Error::other("Invalid target path length"));
        }
        let end = cursor
            .checked_add(path_len)
            .filter(|&end| end <= payload.len())
            .ok_or_else(|| io::Error::other("Truncated target path"))?;
        let path = decode_path(&payload[cursor..end])?;
        cursor = end;
        targets.push(FileTarget { path, line, column });
    }

    if cursor != payload.len() {
        return Err(io::Error::other("Trailing bytes in launch request"));
    }

    Ok(LaunchRequest {
        window_mode,
        targets,
    })
}

pub fn decode_path(bytes: &[u8]) -> io::Result<PathBuf> {
    if bytes.is_empty() || bytes.len() > MAX_PATH_BYTES {
        return Err(io::Error::other("Invalid open request length"));
    }
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        if !bytes.len().is_multiple_of(2) {
            return Err(io::Error::other("Invalid UTF-16 path length"));
        }
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        let path = PathBuf::from(OsString::from_wide(&units));
        if units.contains(&0) || !path.is_absolute() {
            return Err(io::Error::other(
                "The requested path must be absolute without null characters",
            ));
        }
        Ok(path)
    }
    #[cfg(not(windows))]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        if bytes.contains(&0) {
            return Err(io::Error::other(
                "The requested path must not contain null characters",
            ));
        }
        let path = PathBuf::from(OsString::from_vec(bytes.to_vec()));
        if !path.is_absolute() {
            return Err(io::Error::other("The requested path must be absolute"));
        }
        Ok(path)
    }
}

fn encode_path(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let bytes: Vec<u8> = path
            .as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect();
        if bytes.is_empty() || bytes.len() > MAX_PATH_BYTES {
            return Err(io::Error::other("Invalid open request length"));
        }
        Ok(bytes)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes().to_vec();
        if bytes.is_empty() || bytes.len() > MAX_PATH_BYTES {
            return Err(io::Error::other("Invalid open request length"));
        }
        Ok(bytes)
    }
}

fn encode_window_mode(mode: WindowMode) -> u8 {
    match mode {
        WindowMode::Auto => 0,
        WindowMode::NewWindow => 1,
        WindowMode::ReuseWindow => 2,
    }
}

fn decode_window_mode(byte: u8) -> io::Result<WindowMode> {
    match byte {
        0 => Ok(WindowMode::Auto),
        1 => Ok(WindowMode::NewWindow),
        2 => Ok(WindowMode::ReuseWindow),
        _ => Err(io::Error::other("Invalid window mode")),
    }
}

fn read_u32(bytes: &[u8], cursor: &mut usize) -> io::Result<u32> {
    let end = cursor
        .checked_add(4)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| io::Error::other("Truncated launch request integer"))?;
    let value = u32::from_le_bytes(bytes[*cursor..end].try_into().unwrap());
    *cursor = end;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_v2_requests_with_goto_and_unicode_paths() {
        let sample_paths = if cfg!(windows) {
            vec![
                PathBuf::from(r"C:\项目 with spaces\a🙂.txt"),
                PathBuf::from(r"\\server\share\项目"),
            ]
        } else {
            vec![
                PathBuf::from("/tmp/项目 with spaces/a🙂.txt"),
                PathBuf::from("/tmp/other"),
            ]
        };
        let request = LaunchRequest {
            window_mode: WindowMode::ReuseWindow,
            targets: vec![
                FileTarget {
                    path: sample_paths[0].clone(),
                    line: Some(42),
                    column: Some(9),
                },
                FileTarget {
                    path: sample_paths[1].clone(),
                    line: None,
                    column: None,
                },
            ],
        };
        let encoded = encode_request(&request).unwrap();
        assert_eq!(&encoded[..4], MAGIC_V2);
        let len = u32::from_le_bytes(encoded[4..8].try_into().unwrap()) as usize;
        assert_eq!(len, encoded.len() - 8);
        let decoded = decode_v2_payload(&encoded[8..]).unwrap();
        assert_eq!(decoded, request);
    }

    #[test]
    fn rejects_invalid_v2_payloads() {
        assert!(decode_v2_payload(&[]).is_err());
        assert!(decode_v2_payload(&[9, 0, 0, 0, 0]).is_err());
        // Excess target count
        let mut too_many = vec![0u8];
        too_many.extend_from_slice(&((MAX_TARGETS as u32) + 1).to_le_bytes());
        assert!(decode_v2_payload(&too_many).is_err());

        // Relative path rejected on decode
        let relative = LaunchRequest {
            window_mode: WindowMode::Auto,
            targets: vec![FileTarget {
                path: PathBuf::from("relative.txt"),
                line: None,
                column: None,
            }],
        };
        let encoded = encode_request(&relative).unwrap();
        assert!(decode_v2_payload(&encoded[8..]).is_err());
    }
}
