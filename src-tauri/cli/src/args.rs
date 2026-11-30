use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub const MAX_TARGETS: usize = 64;
pub const MAX_PATH_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// Smart CLI default: open files in matching/active window, focus already-open folder, or open a new window.
    Auto,
    /// Force opening in a new window (`-n` / `--new-window`, or Explorer `--open-path`).
    NewWindow,
    /// Force opening in the last active window (`-r` / `--reuse-window`).
    ReuseWindow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTarget {
    pub path: PathBuf,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    pub window_mode: WindowMode,
    pub targets: Vec<FileTarget>,
}

impl LaunchRequest {
    pub fn empty(window_mode: WindowMode) -> Self {
        Self {
            window_mode,
            targets: Vec::new(),
        }
    }

    /// True when the user passed explicit paths or window-targeting flags that should
    /// bypass cold-start session restoration (e.g. `litecode .` or `litecode file.txt`).
    pub fn has_explicit_targets(&self) -> bool {
        !self.targets.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Help,
    Version,
    #[cfg(windows)]
    RegisterPath(PathBuf),
    #[cfg(windows)]
    UnregisterPath(PathBuf),
    Launch(LaunchRequest),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

/// Parses CLI arguments using VS Code-compatible flags.
///
/// `default_mode` lets the CLI binary (`bin/litecode.exe`) default to `WindowMode::Auto`,
/// while direct GUI invocations (`LiteCode.exe`) keep `WindowMode::NewWindow` for Explorer
/// "Open With" and drag-and-drop compatibility unless `--cli`, `-r`, or `-n` is specified.
pub fn parse_args(
    args: impl IntoIterator<Item = OsString>,
    default_mode: WindowMode,
) -> Result<Action, ParseError> {
    parse_args_with_cwd(args, default_mode, None)
}

pub fn parse_args_with_cwd(
    args: impl IntoIterator<Item = OsString>,
    default_mode: WindowMode,
    cwd: Option<&Path>,
) -> Result<Action, ParseError> {
    let items: Vec<OsString> = args.into_iter().collect();

    // Handle internal NSIS registration helpers first.
    #[cfg(windows)]
    if let Some(first) = items.first().and_then(|value| value.to_str()) {
        if first == "--internal-register-path" || first == "--internal-unregister-path" {
            if items.len() != 2 || items[1].is_empty() {
                return Err(ParseError(format!("{first} requires a single directory path")));
            }
            let dir = PathBuf::from(&items[1]);
            return Ok(if first == "--internal-register-path" {
                Action::RegisterPath(dir)
            } else {
                Action::UnregisterPath(dir)
            });
        }
    }

    // Legacy Explorer context menu format: `--open-path <path>` (always opens a new window).
    if items.first().and_then(|value| value.to_str()) == Some("--open-path") {
        if items.len() != 2 || items[1].is_empty() {
            return Err(ParseError(if items.len() > 2 {
                "Expected one file or directory path".into()
            } else {
                "Expected a file or directory path".into()
            }));
        }
        let path = resolve_path(&items[1], cwd)?;
        validate_path_length(&path)?;
        return Ok(Action::Launch(LaunchRequest {
            window_mode: WindowMode::NewWindow,
            targets: vec![FileTarget {
                path,
                line: None,
                column: None,
            }],
        }));
    }

    let mut window_mode = default_mode;
    let mut goto_mode = false;
    let mut end_of_options = false;
    let mut raw_paths: Vec<(OsString, bool)> = Vec::new();

    let mut index = 0;
    while index < items.len() {
        let item = &items[index];
        index += 1;

        if end_of_options {
            raw_paths.push((item.clone(), goto_mode));
            continue;
        }

        if let Some(text) = item.to_str() {
            if text == "--" {
                end_of_options = true;
                continue;
            }
            if text == "--cli" {
                window_mode = WindowMode::Auto;
                continue;
            }
            if text == "-h" || text == "--help" {
                return Ok(Action::Help);
            }
            if text == "-v" || text == "--version" {
                return Ok(Action::Version);
            }
            if text == "-n" || text == "--new-window" {
                window_mode = WindowMode::NewWindow;
                continue;
            }
            if text == "-r" || text == "--reuse-window" {
                window_mode = WindowMode::ReuseWindow;
                continue;
            }
            if text == "-g" || text == "--goto" {
                goto_mode = true;
                continue;
            }
            if let Some(value) = text.strip_prefix("--goto=") {
                if value.is_empty() {
                    return Err(ParseError(
                        "Option '--goto' requires a file path.".into(),
                    ));
                }
                raw_paths.push((OsString::from(value), true));
                continue;
            }
            // Combined short flags such as `-ng`, `-rg`, `-nr`.
            if text.starts_with('-') && !text.starts_with("--") && text.len() > 2 {
                let mut valid_group = true;
                let mut next_mode = window_mode;
                let mut next_goto = goto_mode;
                let mut help = false;
                let mut version = false;
                for ch in text[1..].chars() {
                    match ch {
                        'n' => next_mode = WindowMode::NewWindow,
                        'r' => next_mode = WindowMode::ReuseWindow,
                        'g' => next_goto = true,
                        'h' => help = true,
                        'v' => version = true,
                        _ => {
                            valid_group = false;
                            break;
                        }
                    }
                }
                if valid_group {
                    if help {
                        return Ok(Action::Help);
                    }
                    if version {
                        return Ok(Action::Version);
                    }
                    window_mode = next_mode;
                    goto_mode = next_goto;
                    continue;
                }
            }
            if text.starts_with('-') && text != "-" {
                return Err(ParseError(format!(
                    "Unknown option: {text}\nRun 'litecode --help' for usage."
                )));
            }
        }

        raw_paths.push((item.clone(), goto_mode));
    }

    if goto_mode && raw_paths.is_empty() {
        return Err(ParseError(
            "Option '--goto' requires at least one file path.".into(),
        ));
    }

    if raw_paths.len() > MAX_TARGETS {
        return Err(ParseError(format!(
            "Too many paths specified (maximum {MAX_TARGETS})."
        )));
    }

    let mut targets = Vec::with_capacity(raw_paths.len());
    for (raw, use_goto) in raw_paths {
        if raw.is_empty() {
            return Err(ParseError("Expected a file or directory path".into()));
        }
        let target = if use_goto {
            parse_goto_target(&raw, cwd)?
        } else {
            let path = resolve_path(&raw, cwd)?;
            validate_path_length(&path)?;
            FileTarget {
                path,
                line: None,
                column: None,
            }
        };
        targets.push(target);
    }

    Ok(Action::Launch(LaunchRequest {
        window_mode,
        targets,
    }))
}

fn parse_goto_target(raw: &OsStr, cwd: Option<&Path>) -> Result<FileTarget, ParseError> {
    // If the literal path exists on disk (e.g. a filename containing `:`), prefer it as-is.
    let direct = resolve_path(raw, cwd)?;
    if direct.exists() {
        validate_path_length(&direct)?;
        return Ok(FileTarget {
            path: direct,
            line: None,
            column: None,
        });
    }

    if let Some(text) = raw.to_str() {
        let (path_str, line, column) = split_goto_spec(text);
        if line.is_some() {
            if path_str.is_empty() {
                return Err(ParseError(format!("Invalid goto target: {text}")));
            }
            let path = resolve_path(OsStr::new(path_str), cwd)?;
            validate_path_length(&path)?;
            return Ok(FileTarget { path, line, column });
        }
    }

    validate_path_length(&direct)?;
    Ok(FileTarget {
        path: direct,
        line: None,
        column: None,
    })
}

/// Splits `<path>:<line>[:<column>]`, carefully preserving Windows drive letters like `C:\foo`.
pub fn split_goto_spec(input: &str) -> (&str, Option<u32>, Option<u32>) {
    let Some((prefix, last)) = input.rsplit_once(':') else {
        return (input, None, None);
    };
    if is_windows_drive_prefix(prefix) {
        return (input, None, None);
    }
    let Ok(last_num) = last.parse::<u32>() else {
        return (input, None, None);
    };
    let last_pos = last_num.max(1);

    if let Some((path_part, mid)) = prefix.rsplit_once(':') {
        if !is_windows_drive_prefix(path_part)
            && !path_part.is_empty()
            && let Ok(line_num) = mid.parse::<u32>()
        {
            return (path_part, Some(line_num.max(1)), Some(last_pos));
        }
    }

    if prefix.is_empty() {
        return (input, None, None);
    }
    (prefix, Some(last_pos), None)
}

fn is_windows_drive_prefix(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    bytes.len() == 1 && bytes[0].is_ascii_alphabetic()
}

fn resolve_path(raw: &OsStr, cwd: Option<&Path>) -> Result<PathBuf, ParseError> {
    let path = PathBuf::from(raw);
    let resolved = if let Some(base) = cwd {
        if path.is_absolute() {
            std::path::absolute(&path)
        } else {
            std::path::absolute(base.join(&path))
        }
    } else {
        std::path::absolute(&path)
    };
    resolved.map_err(|error| ParseError(format!("Invalid path '{}': {error}", path.display())))
}

pub fn validate_path_length(path: &Path) -> Result<(), ParseError> {
    #[cfg(windows)]
    let byte_len = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().count() * 2
    };
    #[cfg(not(windows))]
    let byte_len = path.as_os_str().as_encoded_bytes().len();

    if byte_len == 0 || byte_len > MAX_PATH_BYTES {
        return Err(ParseError("The requested path is too long".into()));
    }
    Ok(())
}

/// Converts a parsed `LaunchRequest` back into command-line arguments suitable for spawning
/// the GUI executable during a cold start.
pub fn to_forward_args(request: &LaunchRequest) -> Vec<OsString> {
    let mut out = Vec::new();
    match request.window_mode {
        WindowMode::Auto => out.push(OsString::from("--cli")),
        WindowMode::NewWindow => out.push(OsString::from("--new-window")),
        WindowMode::ReuseWindow => out.push(OsString::from("--reuse-window")),
    }
    let has_goto = request.targets.iter().any(|t| t.line.is_some());
    if has_goto {
        out.push(OsString::from("--goto"));
    }
    if !request.targets.is_empty() {
        out.push(OsString::from("--"));
        for target in &request.targets {
            if let Some(line) = target.line {
                let mut value = target.path.as_os_str().to_os_string();
                value.push(format!(":{line}"));
                if let Some(column) = target.column {
                    value.push(format!(":{column}"));
                }
                out.push(value);
            } else {
                out.push(target.path.as_os_str().to_os_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_help_version_and_window_modes() {
        assert_eq!(parse_args(["-h".into()], WindowMode::Auto).unwrap(), Action::Help);
        assert_eq!(parse_args(["--help".into()], WindowMode::Auto).unwrap(), Action::Help);
        assert_eq!(parse_args(["-v".into()], WindowMode::Auto).unwrap(), Action::Version);
        assert_eq!(
            parse_args(["--version".into()], WindowMode::Auto).unwrap(),
            Action::Version
        );
        assert_eq!(
            parse_args([], WindowMode::Auto).unwrap(),
            Action::Launch(LaunchRequest::empty(WindowMode::Auto))
        );
        assert_eq!(
            parse_args(["-n".into()], WindowMode::Auto).unwrap(),
            Action::Launch(LaunchRequest::empty(WindowMode::NewWindow))
        );
        assert_eq!(
            parse_args(["-r".into()], WindowMode::Auto).unwrap(),
            Action::Launch(LaunchRequest::empty(WindowMode::ReuseWindow))
        );
        assert_eq!(
            parse_args(["-n".into(), "-r".into()], WindowMode::Auto).unwrap(),
            Action::Launch(LaunchRequest::empty(WindowMode::ReuseWindow))
        );
    }

    #[test]
    fn parses_goto_line_and_column_including_windows_drive_letters() {
        assert_eq!(split_goto_spec("src/App.tsx:42"), ("src/App.tsx", Some(42), None));
        assert_eq!(
            split_goto_spec("src/App.tsx:42:10"),
            ("src/App.tsx", Some(42), Some(10))
        );
        assert_eq!(
            split_goto_spec(r"C:\project\App.tsx:42:10"),
            (r"C:\project\App.tsx", Some(42), Some(10))
        );
        assert_eq!(
            split_goto_spec(r"C:\project\App.tsx:42"),
            (r"C:\project\App.tsx", Some(42), None)
        );
        assert_eq!(
            split_goto_spec(r"C:\project\App.tsx"),
            (r"C:\project\App.tsx", None, None)
        );
        assert_eq!(split_goto_spec("C:42"), ("C:42", None, None));
        assert_eq!(split_goto_spec("src/App.tsx:0:0"), ("src/App.tsx", Some(1), Some(1)));

        let cwd = Path::new(if cfg!(windows) { r"C:\workspace" } else { "/workspace" });
        let action = parse_args_with_cwd(
            ["-g".into(), "src/main.rs:15:3".into()],
            WindowMode::Auto,
            Some(cwd),
        )
        .unwrap();
        assert_eq!(
            action,
            Action::Launch(LaunchRequest {
                window_mode: WindowMode::Auto,
                targets: vec![FileTarget {
                    path: std::path::absolute(cwd.join("src/main.rs")).unwrap(),
                    line: Some(15),
                    column: Some(3),
                }],
            })
        );

        let eq_action = parse_args_with_cwd(
            ["--goto=src/main.rs:9".into()],
            WindowMode::Auto,
            Some(cwd),
        )
        .unwrap();
        assert_eq!(
            eq_action,
            Action::Launch(LaunchRequest {
                window_mode: WindowMode::Auto,
                targets: vec![FileTarget {
                    path: std::path::absolute(cwd.join("src/main.rs")).unwrap(),
                    line: Some(9),
                    column: None,
                }],
            })
        );
    }

    #[test]
    fn preserves_explorer_open_path_and_end_of_options_dash_paths() {
        let cwd = Path::new(if cfg!(windows) { r"C:\workspace" } else { "/workspace" });
        let explorer = parse_args_with_cwd(
            ["--open-path".into(), "folder".into()],
            WindowMode::Auto,
            Some(cwd),
        )
        .unwrap();
        assert_eq!(
            explorer,
            Action::Launch(LaunchRequest {
                window_mode: WindowMode::NewWindow,
                targets: vec![FileTarget {
                    path: std::path::absolute(cwd.join("folder")).unwrap(),
                    line: None,
                    column: None,
                }],
            })
        );

        let dash_file = parse_args_with_cwd(
            ["--".into(), "-odd-file.txt".into()],
            WindowMode::Auto,
            Some(cwd),
        )
        .unwrap();
        assert_eq!(
            dash_file,
            Action::Launch(LaunchRequest {
                window_mode: WindowMode::Auto,
                targets: vec![FileTarget {
                    path: std::path::absolute(cwd.join("-odd-file.txt")).unwrap(),
                    line: None,
                    column: None,
                }],
            })
        );
    }

    #[test]
    fn rejects_unknown_options_missing_goto_targets_and_invalid_open_path() {
        assert!(parse_args(["--unknown".into()], WindowMode::Auto).is_err());
        assert!(parse_args(["-z".into()], WindowMode::Auto).is_err());
        assert!(parse_args(["-g".into()], WindowMode::Auto).is_err());
        assert!(parse_args(["--goto=".into()], WindowMode::Auto).is_err());
        assert!(parse_args(["".into()], WindowMode::Auto).is_err());
        assert!(parse_args(["--open-path".into()], WindowMode::NewWindow).is_err());
        assert!(parse_args(["--open-path".into(), "".into()], WindowMode::NewWindow).is_err());
        assert!(
            parse_args(
                ["--open-path".into(), "one".into(), "two".into()],
                WindowMode::NewWindow
            )
            .is_err()
        );
    }

    #[test]
    fn forward_args_round_trip_through_parser() {
        let cwd = Path::new(if cfg!(windows) { r"C:\workspace" } else { "/workspace" });
        let original = LaunchRequest {
            window_mode: WindowMode::Auto,
            targets: vec![
                FileTarget {
                    path: std::path::absolute(cwd.join("a.rs")).unwrap(),
                    line: Some(12),
                    column: Some(4),
                },
                FileTarget {
                    path: std::path::absolute(cwd.join("b.rs")).unwrap(),
                    line: None,
                    column: None,
                },
            ],
        };
        let forwarded = to_forward_args(&original);
        let parsed = parse_args_with_cwd(forwarded, WindowMode::NewWindow, Some(cwd)).unwrap();
        assert_eq!(parsed, Action::Launch(original));
    }
}
