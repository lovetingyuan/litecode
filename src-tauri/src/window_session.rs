use crate::{error::Result, files};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, path::Path};

const MANIFEST_VERSION: u32 = 1;
const MANIFEST_FILE: &str = "windows.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRestart {
    pub from_version: String,
    pub target_version: String,
    #[serde(default)]
    pub launch_args: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowManifest {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    windows: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    update_restart: Option<UpdateRestart>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct StartupPlan {
    /// True when the process restarted from an in-app update and any replayed
    /// command-line arguments from the previous process must be ignored.
    pub ignore_initial_request: bool,
    /// Ordered window labels to restore (oldest-focused first, most-recently-focused last).
    pub windows: Vec<String>,
}

pub fn valid_window_label(label: &str) -> bool {
    (label == "main" || label.starts_with("editor-"))
        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn current_launch_args() -> Vec<String> {
    std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn sanitize_windows(labels: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    labels
        .into_iter()
        .filter(|label| valid_window_label(label) && seen.insert(label.clone()))
        .collect()
}

fn write_manifest(data_dir: &Path, manifest: &WindowManifest) -> Result<()> {
    files::atomic_write(
        &data_dir.join(MANIFEST_FILE),
        &serde_json::to_vec(manifest)?,
    )
}

pub fn save_open_windows(data_dir: &Path, windows: Vec<String>) -> Result<()> {
    let windows = sanitize_windows(windows);
    if windows.is_empty() {
        return Ok(());
    }
    write_manifest(
        data_dir,
        &WindowManifest {
            version: MANIFEST_VERSION,
            windows,
            update_restart: None,
        },
    )
}

pub fn save_update_restart(
    data_dir: &Path,
    windows: Vec<String>,
    restart: UpdateRestart,
) -> Result<()> {
    let windows = sanitize_windows(windows);
    write_manifest(
        data_dir,
        &WindowManifest {
            version: MANIFEST_VERSION,
            windows,
            update_restart: Some(restart),
        },
    )
}

pub fn clear_update_restart(data_dir: &Path, windows: Vec<String>) -> Result<()> {
    let windows = sanitize_windows(windows);
    if windows.is_empty() {
        let path = data_dir.join(MANIFEST_FILE);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    } else {
        save_open_windows(data_dir, windows)
    }
}

pub fn load_startup_plan(
    data_dir: &Path,
    current_version: &str,
    launch_args: &[String],
    has_initial_request: bool,
    warnings: &mut Vec<String>,
) -> StartupPlan {
    let path = data_dir.join(MANIFEST_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return StartupPlan {
                ignore_initial_request: false,
                windows: vec![],
            };
        }
        Err(error) => {
            warnings.push(format!("Cannot read {}: {error}", path.display()));
            return StartupPlan {
                ignore_initial_request: false,
                windows: vec![],
            };
        }
    };
    let manifest: WindowManifest = match serde_json::from_slice(&bytes) {
        Ok(manifest) => manifest,
        Err(error) => {
            warnings.push(format!("Cannot parse {}: {error}", path.display()));
            return StartupPlan {
                ignore_initial_request: false,
                windows: vec![],
            };
        }
    };
    let windows = sanitize_windows(manifest.windows);
    let Some(restart) = manifest.update_restart else {
        return StartupPlan {
            ignore_initial_request: false,
            windows,
        };
    };
    if let Err(error) = clear_update_restart(data_dir, windows.clone()) {
        crate::logging::warning("window_session_clear_failed", None, &error.message);
    }
    let version_changed = current_version != restart.from_version;
    let args_match = launch_args == restart.launch_args.as_slice();
    let ignore_initial_request = has_initial_request && (version_changed || args_match);
    StartupPlan {
        ignore_initial_request,
        windows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tmp");
        fs::create_dir_all(&root).unwrap();
        tempfile::tempdir_in(root).unwrap()
    }

    #[test]
    fn saves_and_restores_multiple_windows_preserving_order_and_rejecting_invalid_labels() {
        let dir = temp_dir();
        save_open_windows(
            dir.path(),
            vec![
                "editor-aaa111".into(),
                "../escape".into(),
                "main".into(),
                "editor-aaa111".into(),
                "editor-empty-123-0".into(),
                "other".into(),
            ],
        )
        .unwrap();
        // Empty saves must never wipe the last persisted window set.
        save_open_windows(dir.path(), vec![]).unwrap();

        let mut warnings = vec![];
        let plan = load_startup_plan(dir.path(), "0.3.2", &[], false, &mut warnings);
        assert!(warnings.is_empty());
        assert!(!plan.ignore_initial_request);
        assert_eq!(
            plan.windows,
            vec!["editor-aaa111", "main", "editor-empty-123-0"]
        );
    }

    #[test]
    fn update_restart_ignores_replayed_args_once_and_restores_all_windows() {
        let dir = temp_dir();
        let replayed = vec!["--open-path".into(), r"D:\project-a".into()];
        save_update_restart(
            dir.path(),
            vec!["editor-empty-1-0".into(), "editor-bbb222".into()],
            UpdateRestart {
                from_version: "0.3.1".into(),
                target_version: "0.3.2".into(),
                launch_args: replayed.clone(),
            },
        )
        .unwrap();

        let mut warnings = vec![];
        let plan = load_startup_plan(dir.path(), "0.3.2", &replayed, true, &mut warnings);
        assert!(warnings.is_empty());
        assert!(plan.ignore_initial_request);
        assert_eq!(plan.windows, vec!["editor-empty-1-0", "editor-bbb222"]);

        // Subsequent explicit CLI launches are honored normally because updateRestart was consumed.
        let next = load_startup_plan(
            dir.path(),
            "0.3.2",
            &[r"D:\other".into()],
            true,
            &mut warnings,
        );
        assert!(!next.ignore_initial_request);
        assert_eq!(next.windows, vec!["editor-empty-1-0", "editor-bbb222"]);
    }

    #[test]
    fn cancelled_update_does_not_swallow_new_explicit_open_requests() {
        let dir = temp_dir();
        save_update_restart(
            dir.path(),
            vec!["main".into(), "editor-bbb222".into()],
            UpdateRestart {
                from_version: "0.3.1".into(),
                target_version: "0.3.2".into(),
                launch_args: vec!["--open-path".into(), r"D:\project-a".into()],
            },
        )
        .unwrap();

        let mut warnings = vec![];
        let plan = load_startup_plan(
            dir.path(),
            "0.3.1",
            &["--open-path".into(), r"D:\different".into()],
            true,
            &mut warnings,
        );
        assert!(!plan.ignore_initial_request);
        assert_eq!(plan.windows, vec!["main", "editor-bbb222"]);
    }

    #[test]
    fn missing_or_corrupt_manifest_falls_back_safely() {
        let dir = temp_dir();
        let mut warnings = vec![];
        assert_eq!(
            load_startup_plan(dir.path(), "0.3.2", &[], false, &mut warnings),
            StartupPlan {
                ignore_initial_request: false,
                windows: vec![],
            }
        );
        assert!(warnings.is_empty());

        fs::write(dir.path().join(MANIFEST_FILE), b"{not-json").unwrap();
        let plan = load_startup_plan(dir.path(), "0.3.2", &[], false, &mut warnings);
        assert!(!plan.ignore_initial_request);
        assert!(plan.windows.is_empty());
        assert_eq!(warnings.len(), 1);
    }
}
