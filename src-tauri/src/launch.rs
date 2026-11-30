use crate::{
    commands,
    error::{AppError, Result},
    state::AppState,
    sync::MutexExt,
};
use litecode_cli::args::{FileTarget, LaunchRequest, WindowMode};
use serde::Serialize;
use std::path::PathBuf;
use tauri::{Emitter, Manager};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenFileTarget {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchOpen {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    pub files: Vec<OpenFileTarget>,
    pub reuse_existing: bool,
}

impl LaunchOpen {
    pub fn canonical_paths(&self) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::with_capacity(self.files.len() + usize::from(self.folder.is_some()));
        if let Some(folder) = &self.folder {
            paths.push(std::fs::canonicalize(folder)?);
        }
        for file in &self.files {
            paths.push(std::fs::canonicalize(&file.path)?);
        }
        Ok(paths)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct InspectedTarget {
    canonical: PathBuf,
    visible: String,
    directory: bool,
    line: Option<u32>,
    column: Option<u32>,
}

fn inspect_target(target: &FileTarget) -> Result<InspectedTarget> {
    let canonical = std::fs::canonicalize(&target.path)?;
    if canonical.to_str().is_none() {
        return Err(AppError::new(
            "path",
            "The selected path is not valid Unicode",
        ));
    }
    let metadata = std::fs::metadata(&canonical)?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(AppError::new("path", "Select a regular file or directory"));
    }
    if metadata.is_dir() && target.line.is_some() {
        return Err(AppError::new(
            "path",
            "Cannot open a directory at a line number",
        ));
    }
    let visible = crate::tools::process_path(&canonical)
        .into_os_string()
        .into_string()
        .map_err(|_| AppError::new("path", "The selected path is not valid Unicode"))?;
    Ok(InspectedTarget {
        canonical,
        visible,
        directory: metadata.is_dir(),
        line: target.line,
        column: target.column,
    })
}

#[cfg(test)]
fn inspect_path(path: &std::path::Path) -> Result<InspectedTarget> {
    inspect_target(&FileTarget {
        path: path.to_path_buf(),
        line: None,
        column: None,
    })
}

fn focus_window(app: &tauri::AppHandle, label: &str) -> bool {
    let Some(window) = app.get_webview_window(label) else {
        return false;
    };
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
    }
    let _ = window.show();
    let _ = window.set_focus();
    true
}

fn dispatch_to_window(
    app: &tauri::AppHandle,
    state: &AppState,
    label: &str,
    batch: LaunchOpen,
) -> Result<()> {
    let grants = batch.canonical_paths()?;
    let emit_now = {
        let mut windows = state.windows.lock_recover();
        let window = windows
            .get_mut(label)
            .ok_or_else(|| AppError::new("window", "Window is not initialized"))?;
        window.grants.extend(grants);
        if window.launch_ready {
            true
        } else {
            window.pending_opens.push(batch.clone());
            false
        }
    };
    if emit_now {
        app.emit_to(label, "launch-open", batch)
            .map_err(|error| AppError::new("window", error.to_string()))?;
    }
    let _ = focus_window(app, label);
    Ok(())
}

pub fn execute(app: &tauri::AppHandle, request: LaunchRequest) -> Result<()> {
    let state = app.state::<AppState>();

    if request.targets.is_empty() {
        if request.window_mode == WindowMode::ReuseWindow
            && let Some(label) = state.preferred_window(app, None)
            && focus_window(app, &label)
        {
            return Ok(());
        }
        commands::create_empty_window(app, &state, None)?;
        return Ok(());
    }

    let mut folders = Vec::new();
    let mut files = Vec::new();
    for target in &request.targets {
        let inspected = inspect_target(target)?;
        if inspected.directory {
            if !folders
                .iter()
                .any(|existing: &InspectedTarget| existing.canonical == inspected.canonical)
            {
                folders.push(inspected);
            }
        } else {
            files.push(inspected);
        }
    }

    if folders.is_empty() {
        let open_files: Vec<OpenFileTarget> = files
            .iter()
            .map(|file| OpenFileTarget {
                path: file.visible.clone(),
                line: file.line,
                column: file.column,
            })
            .collect();
        let batch = LaunchOpen {
            folder: None,
            files: open_files,
            reuse_existing: false,
        };
        if request.window_mode != WindowMode::NewWindow {
            let match_path = if request.window_mode == WindowMode::Auto {
                files.first().map(|file| file.canonical.as_path())
            } else {
                None
            };
            if let Some(label) = state.preferred_window(app, match_path) {
                return dispatch_to_window(app, &state, &label, batch);
            }
        }
        commands::create_empty_window(app, &state, Some(batch))?;
        return Ok(());
    }

    // Group any co-passed files with the folder that contains them, defaulting to the first folder.
    let mut grouped_files: Vec<Vec<OpenFileTarget>> = vec![Vec::new(); folders.len()];
    for file in files {
        let folder_index = folders
            .iter()
            .position(|folder| file.canonical.starts_with(&folder.canonical))
            .unwrap_or(0);
        grouped_files[folder_index].push(OpenFileTarget {
            path: file.visible,
            line: file.line,
            column: file.column,
        });
    }

    for (index, (folder, folder_files)) in folders.into_iter().zip(grouped_files).enumerate() {
        if request.window_mode != WindowMode::NewWindow
            && let Some(existing_label) = state.window_for_root(app, &folder.canonical)
        {
            if folder_files.is_empty() {
                let _ = focus_window(app, &existing_label);
            } else {
                dispatch_to_window(
                    app,
                    &state,
                    &existing_label,
                    LaunchOpen {
                        folder: None,
                        files: folder_files,
                        reuse_existing: false,
                    },
                )?;
            }
            continue;
        }

        let batch = LaunchOpen {
            folder: Some(folder.visible),
            files: folder_files,
            reuse_existing: false,
        };

        if request.window_mode == WindowMode::ReuseWindow
            && index == 0
            && let Some(label) = state.preferred_window(app, None)
        {
            dispatch_to_window(app, &state, &label, batch)?;
            continue;
        }

        commands::create_empty_window(app, &state, Some(batch))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn inspects_files_directories_roots_and_missing_paths() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tmp");
        std::fs::create_dir_all(&root).unwrap();
        let directory = tempfile::tempdir_in(root).unwrap();
        let file = directory.path().join("中文 file.txt");
        std::fs::write(&file, "hello").unwrap();
        assert!(!inspect_path(&file).unwrap().directory);
        let folder = inspect_path(&directory.path().join(".")).unwrap();
        assert!(folder.directory);
        assert_eq!(
            Path::new(&folder.visible).canonicalize().unwrap(),
            directory.path().canonicalize().unwrap()
        );
        assert!(inspect_path(&directory.path().join("missing")).is_err());
        assert!(
            inspect_target(&FileTarget {
                path: directory.path().to_path_buf(),
                line: Some(5),
                column: None,
            })
            .is_err()
        );
        #[cfg(windows)]
        assert!(inspect_path(Path::new(r"C:\.")).unwrap().directory);
    }
}
