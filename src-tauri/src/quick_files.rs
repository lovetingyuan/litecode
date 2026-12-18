use crate::error::{AppError, Result};
use crate::sync::MutexExt;
use ignore::{WalkBuilder, WalkState, overrides::OverrideBuilder};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tauri::WebviewWindow;

/// Upper bound on indexed files per workspace so accidentally opening a huge
/// directory tree cannot exhaust memory or stall Quick Open.
pub(crate) const MAX_FILES: usize = 200_000;
/// Maximum queued dirty paths before falling back to a full rescan.
const MAX_DIRTY_PATHS: usize = 256;

/// Compact contiguous storage for relative workspace paths (single backing
/// `String` + byte offset spans) to avoid hundreds of thousands of small heap
/// allocations while the index stays resident in memory.
#[derive(Default)]
struct PackedPaths {
    text: String,
    spans: Vec<(u32, u32)>,
}

impl PackedPaths {
    fn push(&mut self, path: &str) {
        let Ok(start) = u32::try_from(self.text.len()) else {
            return;
        };
        let Ok(end) = u32::try_from(self.text.len() + path.len()) else {
            return;
        };
        self.text.push_str(path);
        self.spans.push((start, end));
    }

    fn extend_from(&mut self, other: &PackedPaths) {
        if other.spans.is_empty() {
            return;
        }
        let Ok(base) = u32::try_from(self.text.len()) else {
            return;
        };
        if u32::try_from(self.text.len() + other.text.len()).is_err() {
            return;
        }
        self.text.push_str(&other.text);
        self.spans.reserve(other.spans.len());
        for &(start, end) in &other.spans {
            self.spans.push((base + start, base + end));
        }
    }

    fn iter(&self) -> impl Iterator<Item = &str> {
        self.spans
            .iter()
            .map(|&(start, end)| &self.text[start as usize..end as usize])
    }

    fn to_vec(&self) -> Vec<String> {
        self.iter().map(str::to_owned).collect()
    }

    fn len(&self) -> usize {
        self.spans.len()
    }
}

#[derive(Default)]
enum CacheState {
    #[default]
    Empty,
    Ready {
        root: PathBuf,
        options: WalkOptions,
        paths: PackedPaths,
        dirty: HashSet<String>,
    },
}

/// Resident per-window workspace file index maintained incrementally from
/// filesystem watcher and internal file mutation notifications.
#[derive(Default)]
pub struct QuickFileCache {
    state: Mutex<CacheState>,
}

impl QuickFileCache {
    pub fn invalidate(&self) {
        *self.state.lock_recover() = CacheState::Empty;
    }

    pub fn mark_dirty_relative(&self, relative: &str) {
        let normalized = normalize_relative(relative);
        if normalized.is_empty() || is_ignore_config_path(&normalized) {
            self.invalidate();
            return;
        }
        let mut guard = self.state.lock_recover();
        let CacheState::Ready { dirty, .. } = &mut *guard else {
            return;
        };
        dirty.insert(normalized);
        if dirty.len() > MAX_DIRTY_PATHS {
            *guard = CacheState::Empty;
        }
    }

    pub fn mark_dirty_path(&self, root: &Path, path: &Path) {
        if let Ok(relative) = path.strip_prefix(root) {
            let relative = relative.to_string_lossy();
            self.mark_dirty_relative(&relative);
        } else {
            self.invalidate();
        }
    }

    pub(crate) fn load(
        &self,
        root: &Path,
        settings: &Value,
        force: bool,
    ) -> Result<Vec<String>> {
        let options = walk_options(settings);
        let pending_patch = {
            let mut guard = self.state.lock_recover();
            if force {
                *guard = CacheState::Empty;
                None
            } else {
                match &mut *guard {
                    CacheState::Ready {
                        root: cached_root,
                        options: cached_options,
                        paths,
                        dirty,
                    } if cached_root == root && *cached_options == options => {
                        if dirty.is_empty() {
                            return Ok(paths.to_vec());
                        }
                        let dirty_paths: Vec<String> = dirty.drain().collect();
                        Some(dirty_paths)
                    }
                    _ => None,
                }
            }
        };

        if let Some(dirty_paths) = pending_patch {
            let added = enumerate_dirty(root, settings, &dirty_paths)?;
            let mut guard = self.state.lock_recover();
            if let CacheState::Ready {
                root: cached_root,
                options: cached_options,
                paths,
                dirty,
            } = &mut *guard
                && cached_root == root
                && *cached_options == options
                && dirty.is_empty()
            {
                let patched = apply_patch(paths, &dirty_paths, &added);
                let out = patched.to_vec();
                *paths = patched;
                return Ok(out);
            }
        }

        let packed = enumerate_packed(root, settings)?;
        let out = packed.to_vec();
        let mut guard = self.state.lock_recover();
        *guard = CacheState::Ready {
            root: root.to_path_buf(),
            options,
            paths: packed,
            dirty: HashSet::new(),
        };
        Ok(out)
    }
}

fn normalize_relative(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    normalized.trim_matches('/').to_owned()
}

pub(crate) fn is_ignore_config_path(relative: &str) -> bool {
    let file_name = relative.rsplit('/').next().unwrap_or(relative);
    matches!(file_name, ".gitignore" | ".ignore" | ".rgignore")
        || relative.ends_with("/.git/info/exclude")
        || relative == ".git/info/exclude"
        || relative.ends_with("/.git/config")
        || relative == ".git/config"
}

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
    shared: &'a Mutex<PackedPaths>,
    local: PackedPaths,
}

impl Drop for LocalPaths<'_> {
    fn drop(&mut self) {
        if self.local.len() > 0 {
            self.shared.lock_recover().extend_from(&self.local);
        }
    }
}

fn enumerate_packed(root: &Path, settings: &Value) -> Result<PackedPaths> {
    let builder = build_walker(root, settings)?;
    let shared = Mutex::new(PackedPaths::default());
    let total = AtomicUsize::new(0);
    builder.build_parallel().run(|| {
        let mut collector = LocalPaths {
            shared: &shared,
            local: PackedPaths::default(),
        };
        let total = &total;
        Box::new(move |entry| {
            if total.load(Ordering::Relaxed) >= MAX_FILES {
                return WalkState::Quit;
            }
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
                    if total.fetch_add(1, Ordering::Relaxed) >= MAX_FILES {
                        return WalkState::Quit;
                    }
                    collector.local.push(&path);
                }
            }
            WalkState::Continue
        })
    });
    Ok(shared.into_inner().unwrap_or_else(|e| e.into_inner()))
}

#[cfg(test)]
pub(crate) fn enumerate(root: &Path, settings: &Value) -> Result<Vec<String>> {
    Ok(enumerate_packed(root, settings)?.to_vec())
}

fn match_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

fn is_under_any(path: &str, target_keys: &[String]) -> bool {
    let key = match_key(path);
    target_keys.iter().any(|target| {
        key == *target
            || key
                .strip_prefix(target.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Targeted pruned walk that reuses the exact `build_walker` ignore/override
/// semantics while only descending into ancestors of `dirty_paths` and the
/// dirty subtrees themselves.
fn enumerate_dirty(root: &Path, settings: &Value, dirty_paths: &[String]) -> Result<PackedPaths> {
    let target_keys: Arc<[String]> = Arc::from(
        dirty_paths
            .iter()
            .map(|p| match_key(p))
            .collect::<Vec<_>>(),
    );
    let mut ancestors = HashSet::new();
    for rel in target_keys.iter() {
        let mut cursor = rel.as_str();
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if !ancestors.insert(parent.to_owned()) {
                break;
            }
            cursor = parent;
        }
    }
    let ancestors = Arc::new(ancestors);
    let root_owned = root.to_path_buf();
    let mut builder = build_walker(root, settings)?;
    let filter_root = root_owned.clone();
    let filter_targets = Arc::clone(&target_keys);
    let filter_ancestors = Arc::clone(&ancestors);
    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        let Ok(relative) = entry.path().strip_prefix(&filter_root) else {
            return false;
        };
        let rel = normalize_relative(&relative.to_string_lossy());
        if rel.is_empty() {
            return true;
        }
        let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
        if is_dir {
            filter_ancestors.contains(&match_key(&rel)) || is_under_any(&rel, &filter_targets)
        } else {
            is_under_any(&rel, &filter_targets)
        }
    });

    let mut found = PackedPaths::default();
    for entry in builder.build().flatten() {
        if entry.depth() == 0 || !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if let Ok(relative) = entry.path().strip_prefix(&root_owned) {
            let rel = normalize_relative(&relative.to_string_lossy());
            if !rel.is_empty() && is_under_any(&rel, &target_keys) {
                found.push(&rel);
                if found.len() >= MAX_FILES {
                    break;
                }
            }
        }
    }
    Ok(found)
}

fn apply_patch(base: &PackedPaths, dirty_paths: &[String], added: &PackedPaths) -> PackedPaths {
    let target_keys: Vec<String> = dirty_paths.iter().map(|p| match_key(p)).collect();
    let mut next = PackedPaths::default();
    let mut seen = HashSet::new();
    for path in base.iter() {
        if !is_under_any(path, &target_keys) && seen.insert(match_key(path)) {
            next.push(path);
        }
    }
    for path in added.iter() {
        if next.len() >= MAX_FILES {
            break;
        }
        if seen.insert(match_key(path)) {
            next.push(path);
        }
    }
    next
}

#[tauri::command]
pub async fn quick_file_paths(
    window: WebviewWindow,
    force: Option<bool>,
) -> Result<QuickFilePaths> {
    crate::state::blocking(window, move |window, state| {
        let (root, cache) = {
            let windows = state.windows.lock_recover();
            let Some(window_state) = windows.get(window.label()) else {
                return Ok(QuickFilePaths {
                    root: None,
                    paths: vec![],
                    excludes: serde_json::Map::new(),
                });
            };
            (window_state.root.clone(), Arc::clone(&window_state.quick_files))
        };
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
        let paths = cache.load(&root, &settings, force.unwrap_or(false))?;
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

    #[test]
    fn incremental_cache_patches_additions_removals_and_ignores_without_full_rescan() {
        let directory = fixture(&[
            (".gitignore", "*.log\nignored_dir/\n"),
            ("src/App.ts", "app"),
            ("src/sub/Old.ts", "old"),
        ]);
        let root = directory.path();
        let settings = crate::configuration::defaults();
        let cache = QuickFileCache::default();

        let mut initial = cache.load(root, &settings, false).unwrap();
        initial.sort();
        assert_eq!(initial, [".gitignore", "src/App.ts", "src/sub/Old.ts"]);

        // Add one tracked file, one gitignored file, and one file under an ignored dir.
        fs::write(root.join("src/New.ts"), "new").unwrap();
        fs::write(root.join("src/debug.log"), "ignored").unwrap();
        fs::create_dir_all(root.join("ignored_dir")).unwrap();
        fs::write(root.join("ignored_dir/secret.ts"), "ignored").unwrap();
        fs::remove_dir_all(root.join("src/sub")).unwrap();

        cache.mark_dirty_relative("src/New.ts");
        cache.mark_dirty_relative("src/debug.log");
        cache.mark_dirty_relative("ignored_dir/secret.ts");
        cache.mark_dirty_relative("src/sub");

        let mut patched = cache.load(root, &settings, false).unwrap();
        patched.sort();
        assert_eq!(patched, [".gitignore", "src/App.ts", "src/New.ts"]);

        // Changing .gitignore invalidates the cache so newly un-ignored files appear.
        fs::write(root.join(".gitignore"), "").unwrap();
        cache.mark_dirty_relative(".gitignore");
        let mut after_ignore = cache.load(root, &settings, false).unwrap();
        after_ignore.sort();
        assert_eq!(
            after_ignore,
            [
                ".gitignore",
                "ignored_dir/secret.ts",
                "src/App.ts",
                "src/New.ts",
                "src/debug.log"
            ]
        );
    }
}
