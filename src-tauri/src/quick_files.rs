use crate::sync::MutexExt;
use crate::error::{AppError, Result};
use ignore::{WalkBuilder, WalkState, overrides::OverrideBuilder};
use serde::Serialize;
use serde_json::Value;
use std::{
    path::Path,
    sync::Mutex,
};
use tauri::WebviewWindow;

#[derive(Serialize)]
pub struct QuickFilePaths {
    root: Option<String>,
    paths: Vec<String>,
    excludes: serde_json::Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WalkOptions {
    pub use_ignore_files: bool,
    pub use_global_ignore_files: bool,
    pub use_parent_ignore_files: bool,
    pub follow_symlinks: bool,
    pub exclude_globs: Vec<String>,
}

pub(crate) fn exclusion_rules(settings: &Value) -> serde_json::Map<String, Value> {
    let mut excludes = serde_json::Map::new();
    for key in ["files.exclude", "search.exclude"] {
        if let Some(rules) = settings[key].as_object() {
            excludes.extend(rules.clone());
        }
    }
    excludes
}

pub(crate) fn walk_options(settings: &Value) -> WalkOptions {
    let use_ignore_files = settings["search.useIgnoreFiles"].as_bool() != Some(false);
    let use_global_ignore_files =
        use_ignore_files && settings["search.useGlobalIgnoreFiles"].as_bool() == Some(true);
    let use_parent_ignore_files =
        use_ignore_files && settings["search.useParentIgnoreFiles"].as_bool() == Some(true);
    let follow_symlinks = settings["search.followSymlinks"].as_bool() != Some(false);
    let mut exclude_globs = vec![];
    for (pattern, value) in exclusion_rules(settings) {
        if value == true && !pattern.is_empty() {
            let pattern = pattern.replace('\\', "/");
            // Absolute rules are evaluated by the Worker's VS Code glob matcher
            // and `PathFilter`; `ignore` overrides are relative to the walk root.
            if pattern.starts_with('/') || pattern.as_bytes().get(1) == Some(&b':') {
                continue;
            }
            // Anchor relative globs to the workspace, as VS Code does.
            let pattern = pattern.trim_end_matches('/');
            exclude_globs.push(format!("!/{pattern}"));
        }
    }
    WalkOptions {
        use_ignore_files,
        use_global_ignore_files,
        use_parent_ignore_files,
        follow_symlinks,
        exclude_globs,
    }
}

pub(crate) fn walk_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(1, 6)
}

pub(crate) fn build_walker(root: &Path, settings: &Value) -> Result<WalkBuilder> {
    let meta = std::fs::metadata(root)
        .map_err(|e| AppError::new("quickFiles", format!("Cannot access workspace folder: {e}")))?;
    if !meta.is_dir() {
        return Err(AppError::new(
            "quickFiles",
            "Workspace path is not a directory.",
        ));
    }
    let options = walk_options(settings);
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .require_git(false)
        .ignore(options.use_ignore_files)
        .git_ignore(options.use_ignore_files)
        .git_exclude(options.use_ignore_files)
        .git_global(options.use_global_ignore_files)
        .parents(options.use_parent_ignore_files)
        .follow_links(options.follow_symlinks)
        .threads(walk_threads());
    // Match VS Code's ignore-file casing on Windows without changing glob casing.
    #[cfg(windows)]
    builder.ignore_case_insensitive(true);
    if !options.exclude_globs.is_empty() {
        let mut overrides = OverrideBuilder::new(root);
        let _ = overrides.case_insensitive(false);
        for glob in &options.exclude_globs {
            overrides.add(glob).map_err(|e| {
                AppError::new("searchGlob", format!("Invalid exclude pattern {glob}: {e}"))
            })?;
        }
        builder.overrides(
            overrides
                .build()
                .map_err(|e| AppError::new("searchGlob", e.to_string()))?,
        );
    }
    Ok(builder)
}

struct LocalPaths<'a> {
    shared: &'a Mutex<Vec<String>>,
    local: Vec<String>,
}

impl Drop for LocalPaths<'_> {
    fn drop(&mut self) {
        if !self.local.is_empty() {
            self.shared
                .lock_recover()
                .extend(self.local.drain(..));
        }
    }
}

pub(crate) fn enumerate(root: &Path, settings: &Value) -> Result<Vec<String>> {
    let builder = build_walker(root, settings)?;
    let shared = Mutex::new(Vec::new());
    builder.build_parallel().run(|| {
        let mut collector = LocalPaths {
            shared: &shared,
            local: Vec::new(),
        };
        Box::new(move |entry| {
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            if entry.depth() == 0 || !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return WalkState::Continue;
            }
            if let Ok(relative) = entry.path().strip_prefix(root) {
                let mut path = relative.to_string_lossy().into_owned();
                if cfg!(windows) && path.contains('\\') {
                    path = path.replace('\\', "/");
                }
                if !path.is_empty() {
                    collector.local.push(path);
                }
            }
            WalkState::Continue
        })
    });
    Ok(shared.into_inner().unwrap_or_else(|e| e.into_inner()))
}

#[tauri::command]
pub async fn quick_file_paths(window: WebviewWindow) -> Result<QuickFilePaths> {
    crate::state::blocking(window, |window, state| {
        let root = state
            .windows
            .lock_recover()
            .get(window.label())
            .and_then(|w| w.root.clone());
        let Some(root) = root else {
            return Ok(QuickFilePaths {
                root: None,
                paths: vec![],
                excludes: serde_json::Map::new(),
            });
        };
        let settings = state.settings_cache.load(
            &state.data_dir.join("settings.json"),
            Some(&root),
            &mut vec![],
        );
        let paths = enumerate(&root, &settings)?;
        Ok(QuickFilePaths {
            root: Some(
                crate::tools::process_path(&root)
                    .to_string_lossy()
                    .into_owned(),
            ),
            paths,
            excludes: exclusion_rules(&settings),
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = directory.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        directory
    }

    fn scan(root: &Path, settings: &Value) -> Vec<String> {
        let mut paths = enumerate(root, settings).unwrap();
        paths.sort();
        paths
    }

    #[test]
    fn defaults_prune_dependency_and_metadata_directories_in_plain_folders() {
        let directory = fixture(&[
            ("node_modules/a/index.js", "dependency"),
            ("packages/app/node_modules/b/index.js", "dependency"),
            ("bower_components/a/index.js", "dependency"),
            ("nested/results.code-search", "results"),
            (".git/config", "metadata"),
            (".env", "hidden source"),
            ("dist/main.js", "output"),
            ("build/main.js", "output"),
            ("src/App.ts", "source"),
        ]);
        assert_eq!(
            scan(directory.path(), &crate::configuration::defaults()),
            [".env", "build/main.js", "dist/main.js", "src/App.ts"]
        );
    }

    #[test]
    fn ignore_files_nested_negations_and_setting_changes_apply_to_each_scan() {
        let directory = fixture(&[
            (".gitignore", "*.log\n!keep.log\n"),
            ("drop.log", "ignored"),
            ("keep.log", "included"),
            ("src/.gitignore", "!nested.log\n"),
            ("src/drop.log", "ignored"),
            ("src/nested.log", "included"),
            (".ignore", "cache/\n"),
            ("cache/a.ts", "ignored"),
            ("node_modules/a.ts", "dependency"),
        ]);
        let mut settings = crate::configuration::defaults();
        let paths = scan(directory.path(), &settings);
        assert!(paths.contains(&"keep.log".into()));
        assert!(paths.contains(&"src/nested.log".into()));
        assert!(!paths.contains(&"drop.log".into()));
        assert!(!paths.contains(&"src/drop.log".into()));
        assert!(!paths.contains(&"cache/a.ts".into()));
        settings["search.useIgnoreFiles"] = false.into();
        settings["search.exclude"]["**/node_modules"] = false.into();
        let paths = scan(directory.path(), &settings);
        for path in [
            "drop.log",
            "src/drop.log",
            "cache/a.ts",
            "node_modules/a.ts",
        ] {
            assert!(paths.contains(&path.into()), "missing {path}");
        }
        settings["search.useIgnoreFiles"] = true.into();
        fs::write(directory.path().join(".gitignore"), "").unwrap();
        assert!(scan(directory.path(), &settings).contains(&"drop.log".into()));
    }

    #[test]
    fn excludes_are_anchored_merged_and_parent_ignores_are_opt_in() {
        let directory = fixture(&[
            (".ignore", "*.log\n"),
            ("project/root-only/a.ts", "excluded"),
            ("project/src/root-only/a.ts", "included"),
            ("project/src/cache/a.ts", "excluded"),
            ("project/a.log", "included by default"),
        ]);
        let root = directory.path().join("project");
        let mut settings = crate::configuration::defaults();
        settings["files.exclude"]["root-only"] = true.into();
        settings["files.exclude"]["**/cache"] = true.into();
        assert_eq!(scan(&root, &settings), ["a.log", "src/root-only/a.ts"]);
        settings["search.exclude"]["**/cache"] = false.into();
        settings["search.useParentIgnoreFiles"] = true.into();
        assert_eq!(
            scan(&root, &settings),
            ["src/cache/a.ts", "src/root-only/a.ts"]
        );
        let options = walk_options(&settings);
        assert!(!options.use_global_ignore_files);
        assert!(options.use_parent_ignore_files);
        assert!(options.follow_symlinks);
        settings["search.followSymlinks"] = false.into();
        settings["search.useGlobalIgnoreFiles"] = true.into();
        let options = walk_options(&settings);
        assert!(!options.follow_symlinks);
        assert!(options.use_global_ignore_files);
    }

    #[test]
    fn empty_workspaces_succeed_and_scan_failures_are_errors() {
        let directory = tempfile::tempdir().unwrap();
        let settings = crate::configuration::defaults();
        assert!(scan(directory.path(), &settings).is_empty());
        assert!(enumerate(&directory.path().join("missing"), &settings).is_err());
    }
}
