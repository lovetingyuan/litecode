mod matcher;
mod paths;
mod scanner;
#[cfg(test)]
#[path = "search/scope_tests.rs"]
mod scope_tests;

use crate::sync::MutexExt;
use crate::{
    error::{AppError, Result},
    media::media_type,
    state::{AppState, Mirror, SearchTask},
};
use ignore::WalkState;
use matcher::Matcher;
use paths::{PathFilter, TargetScope};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tauri::{Manager, State, WebviewWindow, ipc::Channel};
use tokio::sync::mpsc;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub include: String,
    pub exclude: String,
    pub use_ignore: bool,
    pub open_only: bool,
    pub changed_only: bool,
    pub follow_symlinks: bool,
    pub encoding: Option<String>,
    pub context: u32,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SearchMatch {
    pub path: String,
    pub document_id: Option<String>,
    pub version: Option<u64>,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    pub preview: String,
    pub matched: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchBatch {
    pub request_id: String,
    pub sequence: u64,
    pub matches: Vec<SearchMatch>,
    pub done: bool,
    pub limited: bool,
    pub cancelled: bool,
    pub errors: Vec<String>,
}

const MAX_RESULTS: usize = 20_000;
const FIRST_FLUSH_MATCHES: usize = 64;
const BATCH_FLUSH_MATCHES: usize = 512;
const FIRST_FLUSH_MS: u64 = 16;
const BATCH_FLUSH_MS: u64 = 40;
const MAX_IN_FLIGHT_BATCHES: u64 = 6;
const WORKER_CHANNEL_CAPACITY: usize = 128;

fn key(label: &str, id: &str) -> String {
    format!("{label}/{id}")
}

fn normalized(path: &str) -> String {
    crate::file_moves::visible(Path::new(path)).to_lowercase()
}

fn split_globs(value: &str) -> Vec<&str> {
    let mut depth = 0_u32;
    let mut start = 0;
    let mut escaped = false;
    let mut class_start = None;
    let mut result = vec![];
    for (i, ch) in value.char_indices() {
        if let Some(first) = class_start {
            if ch == ']' && i > first {
                class_start = None;
            }
            continue;
        }
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => {
                let first = i + 1;
                class_start = Some(first + usize::from(value[first..].starts_with(['!', '^'])));
            }
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let item = value[start..i].trim();
                if !item.is_empty() {
                    result.push(item);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let last = value[start..].trim();
    if !last.is_empty() {
        result.push(last);
    }
    result
}

#[cfg(test)]
pub fn byte_position(text: &str, offset: usize, start_line: usize) -> (usize, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let line = start_line + before.bytes().filter(|b| *b == b'\n').count();
    let column = before
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .encode_utf16()
        .count()
        + 1;
    (line, column)
}

pub(super) struct Budget {
    limit: usize,
    count: AtomicUsize,
    limited: AtomicBool,
    task: Arc<SearchTask>,
}

impl Budget {
    fn new(limit: usize, task: Arc<SearchTask>) -> Self {
        Self {
            limit,
            count: AtomicUsize::new(0),
            limited: AtomicBool::new(false),
            task,
        }
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.limited.load(Ordering::Acquire) || self.task.cancelled.load(Ordering::Acquire)
    }

    fn is_limited(&self) -> bool {
        self.limited.load(Ordering::Acquire)
    }

    fn remaining(&self) -> usize {
        if self.is_stopped() {
            return 0;
        }
        self.limit
            .saturating_sub(self.count.load(Ordering::Acquire))
    }

    /// Reserves slots for `matches`, truncating any overflow past `limit`.
    /// Returns `true` when scanning should continue, `false` when stopped or capped.
    fn take(&self, matches: &mut Vec<SearchMatch>) -> bool {
        if matches.is_empty() {
            return !self.is_stopped();
        }
        let before = self.count.fetch_add(matches.len(), Ordering::AcqRel);
        let left = self.limit.saturating_sub(before);
        if matches.len() < left {
            return !self.is_stopped();
        }
        matches.truncate(left);
        self.limited.store(true, Ordering::Release);
        false
    }
}

enum WorkerEvent {
    Matches(Vec<SearchMatch>),
    Error(String),
}

async fn send_batch(
    task: &SearchTask,
    channel: &Channel<SearchBatch>,
    batch: &mut SearchBatch,
) -> bool {
    loop {
        if task.cancelled.load(Ordering::Acquire) {
            return false;
        }
        if batch.sequence <= task.acknowledged.load(Ordering::Acquire) + MAX_IN_FLIGHT_BATCHES {
            break;
        }
        let notified = task.notify.notified();
        if task.cancelled.load(Ordering::Acquire) {
            return false;
        }
        if batch.sequence <= task.acknowledged.load(Ordering::Acquire) + MAX_IN_FLIGHT_BATCHES {
            break;
        }
        notified.await;
    }
    if !batch.errors.is_empty() && !task.cancelled.load(Ordering::Acquire) {
        crate::logging::error(
            "search_batch_failed",
            None,
            "search",
            &format!(
                "Search {} reported {} errors in batch {}. Search diagnostics omitted.",
                batch.request_id,
                batch.errors.len(),
                batch.sequence
            ),
        );
    }
    if channel.send(batch.clone()).is_err() {
        return false;
    }
    batch.matches.clear();
    batch.errors.clear();
    batch.sequence += 1;
    true
}

struct SearchRun<'a> {
    query: &'a Query,
    task: &'a Arc<SearchTask>,
    channel: &'a Channel<SearchBatch>,
    batch: &'a mut SearchBatch,
}

impl SearchRun<'_> {
    async fn search(
        &mut self,
        root: Option<&Path>,
        documents: &[Mirror],
        settings: &serde_json::Value,
        allowed: Option<&HashSet<String>>,
    ) -> Result<()> {
        let matcher = Matcher::new(self.query)?;
        let filter = Arc::new(PathFilter::new(self.query, settings)?);
        let enum_settings = paths::enumeration_settings(self.query, settings);

        let documents_by_path: HashMap<String, Mirror> = documents
            .iter()
            .filter_map(|m| m.path.as_deref().map(|p| (normalized(p), m.clone())))
            .collect();

        // Validate the workspace root eagerly before spawning workers so missing
        // directories return an error even if cancellation or empty scope occurs.
        let workspace_walker = if let Some(root) = root
            && (!self.query.open_only || !documents_by_path.is_empty())
        {
            Some(build_scoped_walker(
                root,
                &enum_settings,
                &documents_by_path,
                allowed,
                !self.query.open_only,
            )?)
        } else {
            None
        };

        if self.task.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }

        let external_roots: Vec<PathBuf> = documents
            .iter()
            .filter_map(|m| m.path.as_deref())
            .filter(|p| root.is_none_or(|r| !crate::file_moves::within(Path::new(p), r)))
            .filter_map(|p| Path::new(p).parent().map(Path::to_path_buf))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let untitled: Vec<Mirror> = documents
            .iter()
            .filter(|m| m.path.is_none())
            .cloned()
            .collect();

        let budget = Arc::new(Budget::new(MAX_RESULTS, Arc::clone(self.task)));
        let (tx, mut rx) = mpsc::channel::<WorkerEvent>(WORKER_CHANNEL_CAPACITY);

        let worker_budget = Arc::clone(&budget);
        let worker_root = root.map(Path::to_path_buf);
        let worker_allowed = allowed.cloned().map(Arc::new);
        let worker_encoding = self.query.encoding.clone();
        let worker_disk = !self.query.open_only;
        let worker_documents = Arc::new(documents_by_path);

        let handle = tauri::async_runtime::spawn_blocking(move || -> Result<()> {
            if let Some(root) = worker_root.as_deref()
                && let Some(Some(walker)) = workspace_walker
            {
                run_parallel_walk(
                    walker,
                    root,
                    Some(root),
                    &filter,
                    &matcher,
                    &worker_documents,
                    worker_allowed.as_deref(),
                    worker_encoding.as_deref(),
                    worker_disk,
                    &worker_budget,
                    &tx,
                );
            }

            for external in &external_roots {
                if worker_budget.is_stopped() {
                    break;
                }
                let external_docs: HashMap<String, Mirror> = worker_documents
                    .iter()
                    .filter(|(_, m)| {
                        m.path
                            .as_ref()
                            .is_some_and(|p| Path::new(p).parent() == Some(external.as_path()))
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if external_docs.is_empty() {
                    continue;
                }
                if let Ok(Some(walker)) = build_scoped_walker(
                    external,
                    &enum_settings,
                    &external_docs,
                    worker_allowed.as_deref(),
                    false,
                ) {
                    let external_docs = Arc::new(external_docs);
                    run_parallel_walk(
                        walker,
                        external,
                        worker_root.as_deref(),
                        &filter,
                        &matcher,
                        &external_docs,
                        worker_allowed.as_deref(),
                        worker_encoding.as_deref(),
                        false,
                        &worker_budget,
                        &tx,
                    );
                }
            }

            if !untitled.is_empty() && worker_allowed.is_none() && !worker_budget.is_stopped() {
                let worker = scanner::Worker::new(&matcher);
                for mirror in &untitled {
                    if worker_budget.is_stopped() {
                        break;
                    }
                    if filter.accepts(Path::new(&mirror.id), None)? {
                        let limit = worker_budget.remaining();
                        if limit == 0 {
                            break;
                        }
                        let mut hits =
                            worker.search_mirror(mirror, &mirror.id, limit, &worker_budget)?;
                        let keep_going = worker_budget.take(&mut hits);
                        if !hits.is_empty() && tx.blocking_send(WorkerEvent::Matches(hits)).is_err()
                        {
                            break;
                        }
                        if !keep_going {
                            break;
                        }
                    }
                }
            }
            Ok(())
        });

        let mut flush = tokio::time::interval(Duration::from_millis(FIRST_FLUSH_MS));
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume the immediate tick so the first timed flush fires after FIRST_FLUSH_MS.
        flush.tick().await;
        let mut flushed_first = false;

        loop {
            if self.task.cancelled.load(Ordering::Acquire) {
                break;
            }
            let event = tokio::select! {
                event = rx.recv() => event,
                _ = flush.tick() => {
                    if !self.batch.matches.is_empty() || !self.batch.errors.is_empty() {
                        if !send_batch(self.task, self.channel, self.batch).await {
                            self.task.cancelled.store(true, Ordering::Release);
                            break;
                        }
                        if !flushed_first {
                            flushed_first = true;
                            flush = tokio::time::interval(Duration::from_millis(BATCH_FLUSH_MS));
                            flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                            flush.tick().await;
                        }
                    }
                    continue;
                }
            };
            let Some(event) = event else {
                break;
            };
            match event {
                WorkerEvent::Matches(hits) => {
                    self.batch.matches.extend(hits);
                }
                WorkerEvent::Error(error) => {
                    self.batch.errors.push(error);
                }
            }
            let threshold = if flushed_first {
                BATCH_FLUSH_MATCHES
            } else {
                FIRST_FLUSH_MATCHES
            };
            if self.batch.matches.len() >= threshold {
                if !send_batch(self.task, self.channel, self.batch).await {
                    self.task.cancelled.store(true, Ordering::Release);
                    break;
                }
                if !flushed_first {
                    flushed_first = true;
                    flush = tokio::time::interval(Duration::from_millis(BATCH_FLUSH_MS));
                    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    flush.tick().await;
                }
            }
        }

        // Dropping the receiver immediately unblocks any worker awaiting `blocking_send`.
        drop(rx);
        let worker_result = handle
            .await
            .map_err(|error| AppError::new("searchTool", error.to_string()))?;
        if budget.is_limited() {
            self.batch.limited = true;
        }
        worker_result
    }
}

fn build_scoped_walker(
    root: &Path,
    settings: &serde_json::Value,
    documents: &HashMap<String, Mirror>,
    allowed: Option<&HashSet<String>>,
    disk: bool,
) -> Result<Option<ignore::WalkBuilder>> {
    let mut builder = crate::quick_files::build_walker(root, settings)?;
    if !disk {
        let keys: Vec<&String> = documents
            .keys()
            .filter(|k| allowed.is_none_or(|a| a.contains(*k)))
            .collect();
        let scope = TargetScope::from_normalized_keys(keys);
        if scope.is_empty() {
            return Ok(None);
        }
        builder.filter_entry(move |entry| scope.allows(entry));
    } else if let Some(allowed) = allowed {
        let scope = TargetScope::from_normalized_keys(allowed.iter());
        if scope.is_empty() {
            return Ok(None);
        }
        builder.filter_entry(move |entry| scope.allows(entry));
    }
    Ok(Some(builder))
}

#[allow(clippy::too_many_arguments)]
fn run_parallel_walk(
    walker: ignore::WalkBuilder,
    walk_root: &Path,
    filter_root: Option<&Path>,
    filter: &Arc<PathFilter>,
    matcher: &Matcher,
    documents: &Arc<HashMap<String, Mirror>>,
    allowed: Option<&HashSet<String>>,
    encoding: Option<&str>,
    disk: bool,
    budget: &Arc<Budget>,
    tx: &mpsc::Sender<WorkerEvent>,
) {
    let same_root = filter_root == Some(walk_root);
    let has_mirrors_or_allowed = !documents.is_empty() || allowed.is_some();

    walker.build_parallel().run(|| {
        let mut worker = scanner::Worker::new(matcher);
        let filter = Arc::clone(filter);
        let documents = Arc::clone(documents);
        let budget = Arc::clone(budget);
        let tx = tx.clone();

        Box::new(move |entry| {
            if budget.is_stopped() {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            if entry.depth() == 0 || !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return WalkState::Continue;
            }
            let path = entry.path();

            let accepted = if same_root {
                if filter.is_trivial_for_walk() {
                    Ok(true)
                } else if let Ok(rel) = path.strip_prefix(walk_root) {
                    let mut rel_str = rel.to_string_lossy().into_owned();
                    if cfg!(windows) && rel_str.contains('\\') {
                        rel_str = rel_str.replace('\\', "/");
                    }
                    filter.accepts_walked(path, &rel_str, walk_root)
                } else {
                    filter.accepts(path, filter_root)
                }
            } else {
                filter.accepts(path, filter_root)
            };
            match accepted {
                Ok(true) => {}
                Ok(false) => return WalkState::Continue,
                Err(error) => {
                    let _ = tx.blocking_send(WorkerEvent::Error(format!(
                        "Cannot inspect {}: {}",
                        path.display(),
                        error.message
                    )));
                    return WalkState::Continue;
                }
            }

            let mirror = if has_mirrors_or_allowed {
                let key = normalized(&path.to_string_lossy());
                if allowed.is_some_and(|a| !a.contains(&key)) {
                    return WalkState::Continue;
                }
                documents.get(&key)
            } else {
                None
            };

            let limit = budget.remaining();
            if limit == 0 {
                return WalkState::Quit;
            }

            let found = if let Some(mirror) = mirror {
                let display = mirror.path.as_deref().unwrap_or(&mirror.id);
                worker.search_mirror(mirror, display, limit, &budget)
            } else if disk {
                if media_type(path).is_some_and(|(kind, _)| !kind.is_text()) {
                    return WalkState::Continue;
                }
                worker.search_file(path, encoding, limit, &budget)
            } else {
                return WalkState::Continue;
            };

            match found {
                Ok(mut hits) => {
                    if hits.is_empty() {
                        return if budget.is_stopped() {
                            WalkState::Quit
                        } else {
                            WalkState::Continue
                        };
                    }
                    let keep_going = budget.take(&mut hits);
                    if !hits.is_empty() && tx.blocking_send(WorkerEvent::Matches(hits)).is_err() {
                        return WalkState::Quit;
                    }
                    if keep_going {
                        WalkState::Continue
                    } else {
                        WalkState::Quit
                    }
                }
                Err(error) => {
                    let _ = tx.blocking_send(WorkerEvent::Error(format!(
                        "Cannot read {}: {}",
                        path.display(),
                        error.message
                    )));
                    WalkState::Continue
                }
            }
        })
    });
}

#[tauri::command]
pub async fn search_start(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
    query: Query,
    on_batch: Channel<SearchBatch>,
) -> Result<()> {
    if query.text.is_empty() {
        return Err(AppError::new("query", "Search text is empty"));
    }
    let (root, documents, repositories) = {
        let windows = state.windows.lock_recover();
        let w = windows
            .get(window.label())
            .ok_or_else(|| AppError::new("window", "Window not initialized"))?;
        (
            w.root.clone(),
            w.documents
                .values()
                .filter(|m| m.kind.is_text())
                .cloned()
                .collect::<Vec<_>>(),
            w.repositories.clone(),
        )
    };
    let task = Arc::new(SearchTask::default());
    let task_key = key(window.label(), &request_id);
    {
        let mut tasks = state.searches.lock_recover();
        if tasks
            .keys()
            .filter(|k| k.starts_with(&format!("{}/", window.label())))
            .count()
            >= 8
        {
            return Err(AppError::new(
                "searchBusy",
                "Eight searches are already running in this window. Cancel a search first.",
            ));
        }
        tasks.insert(task_key.clone(), task.clone());
    }
    let app = window.app_handle().clone();
    let settings_path = state.data_dir.join("settings.json");
    tauri::async_runtime::spawn(async move {
        let mut batch = SearchBatch {
            request_id,
            sequence: 1,
            matches: vec![],
            done: false,
            limited: false,
            cancelled: false,
            errors: vec![],
        };
        let allowed = if query.changed_only {
            let result = if let Some(root) = root.clone() {
                let repositories = repositories.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    workspace_changed(&root, &repositories)
                })
                .await
                .unwrap_or_else(|error| Err(AppError::new("git", error.to_string())))
                .map(Some)
            } else {
                Ok(None)
            };
            match result {
                Ok(paths) => Some(paths.unwrap_or_default()),
                Err(e) => {
                    batch.errors.push(e.message);
                    Some(HashSet::new())
                }
            }
        } else {
            None
        };
        let settings_root = root.clone();
        let settings_app = app.clone();
        let settings = tauri::async_runtime::spawn_blocking(move || {
            let mut warnings = vec![];
            let settings = settings_app.state::<AppState>().settings_cache.load(
                &settings_path,
                settings_root.as_deref(),
                &mut warnings,
            );
            (settings, warnings)
        })
        .await;
        match settings {
            Ok((settings, warnings)) => {
                batch.errors.extend(warnings);
                let mut run = SearchRun {
                    query: &query,
                    task: &task,
                    channel: &on_batch,
                    batch: &mut batch,
                };
                if let Err(e) = run
                    .search(root.as_deref(), &documents, &settings, allowed.as_ref())
                    .await
                {
                    batch.errors.push(e.message);
                }
            }
            Err(error) => batch
                .errors
                .push(format!("Cannot load search settings: {error}")),
        }
        batch.done = true;
        batch.cancelled = task.cancelled.load(Ordering::Acquire);
        if batch.cancelled {
            let _ = on_batch.send(batch);
        } else {
            send_batch(&task, &on_batch, &mut batch).await;
        }
        app.state::<AppState>()
            .searches
            .lock_recover()
            .remove(&task_key);
    });
    Ok(())
}

fn workspace_changed(
    root: &Path,
    index: &crate::workspace::RepositoryIndex,
) -> Result<HashSet<String>> {
    crate::workspace::discover_repositories(root, index, || false);
    Ok(crate::workspace::git_snapshot(root, index, 0)?
        .git
        .into_iter()
        .filter(|g| g.status != "ignored")
        .map(|g| normalized(&root.join(g.path).to_string_lossy()))
        .collect())
}

#[tauri::command]
pub fn search_ack(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
    sequence: u64,
) {
    if let Some(task) = state
        .searches
        .lock_recover()
        .get(&key(window.label(), &request_id))
    {
        task.acknowledged.fetch_max(sequence, Ordering::Release);
        task.notify.notify_waiters();
    }
}

#[tauri::command]
pub fn search_cancel(window: WebviewWindow, state: State<'_, AppState>, request_id: String) {
    if let Some(task) = state
        .searches
        .lock_recover()
        .get(&key(window.label(), &request_id))
    {
        task.cancelled.store(true, Ordering::Release);
        task.notify.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_query(text: &str) -> Query {
        Query {
            text: text.into(),
            case_sensitive: true,
            whole_word: false,
            regex: false,
            include: String::new(),
            exclude: String::new(),
            use_ignore: true,
            open_only: false,
            changed_only: false,
            follow_symlinks: false,
            encoding: None,
            context: 0,
        }
    }

    #[test]
    fn normalized_unc_paths_match_display_paths_and_remain_absolute() {
        assert_eq!(
            normalized(r"\\?\UNC\server\share\中文 File.txt"),
            "//server/share/中文 file.txt"
        );
        assert_eq!(
            normalized(r"\\?\UNC\server\share\中文 File.txt"),
            normalized(r"\\server\share\中文 File.txt")
        );
        assert_eq!(
            normalized(r"\\?\D:\中文 File.txt"),
            normalized(r"D:\中文 File.txt")
        );
    }

    #[test]
    fn dense_results_are_bounded_and_keep_utf16_multiline_positions() {
        let task = Arc::new(SearchTask::default());
        let budget = Budget::new(MAX_RESULTS, task);

        let text = "🙂a ".repeat(25_000);
        let mirror: Mirror = serde_json::from_value(serde_json::json!({
            "id": "dense.txt", "path": null, "text": text, "version": 1,
            "revision": null, "encoding": "utf-8", "dirty": true
        }))
        .unwrap();
        let matcher = Matcher::new(&test_query("a")).unwrap();
        let worker = scanner::Worker::new(&matcher);
        assert_eq!(
            worker
                .search_mirror(&mirror, "dense.txt", 0, &budget)
                .unwrap()
                .len(),
            0
        );
        let results = worker
            .search_mirror(&mirror, "dense.txt", MAX_RESULTS, &budget)
            .unwrap();
        assert_eq!(results.len(), MAX_RESULTS);
        assert_eq!(results[0].column, 3);
        let last = results.last().unwrap();
        assert_eq!((last.line, last.column), (1, (MAX_RESULTS - 1) * 4 + 3));
        assert_eq!(
            worker
                .search_mirror(&mirror, "dense.txt", 17, &budget)
                .unwrap()
                .len(),
            17
        );

        let multi_text = "中文🙂x\r\nsecond";
        let multi_mirror: Mirror = serde_json::from_value(serde_json::json!({
            "id": "multi.txt", "path": null, "text": multi_text, "version": 2,
            "revision": null, "encoding": "utf-8", "dirty": true
        }))
        .unwrap();
        let matcher = Matcher::new(&test_query("🙂x\nse")).unwrap();
        let worker = scanner::Worker::new(&matcher);
        let matches = worker
            .search_mirror(&multi_mirror, "multi.txt", 20, &budget)
            .unwrap();
        assert_eq!(matches.len(), 1);
        let result = &matches[0];
        let start = multi_text.find("🙂x\r\nse").unwrap();
        let end = start + "🙂x\r\nse".len();
        assert_eq!(
            (result.line, result.column),
            byte_position(multi_text, start, 1)
        );
        assert_eq!(
            (result.end_line, result.end_column),
            byte_position(multi_text, end, 1)
        );
    }

    #[test]
    fn utf16_and_multiline_positions() {
        let s = "中文🙂x\r\nsecond";
        assert_eq!(byte_position(s, "中文🙂".len(), 4), (4, 5));
        assert_eq!(byte_position(s, "中文🙂x\r\nsec".len(), 4), (5, 4));
    }

    #[test]
    fn comma_lists_keep_brace_alternations() {
        assert_eq!(
            split_globs("**/*.{ts,tsx}, src/{a,b}/** , *.json"),
            vec!["**/*.{ts,tsx}", "src/{a,b}/**", "*.json"]
        );
    }

    #[test]
    fn folder_globs_keep_literal_characters_and_match_only_descendants() {
        for (pattern, directory) in [
            ("src/**", "src"),
            ("src/[[]a[]][,][{]b[}][*]/**", "src/[a],{b}*"),
            ("[}]a[,]b/**", "}a,b"),
            ("{!}important/**", "!important"),
            ("src/[?]/**", "src/?"),
            ("[ ]spaced[ ]folder/**", " spaced folder"),
        ] {
            let list = format!("{pattern}, *.json");
            assert_eq!(split_globs(&list), vec![pattern, "*.json"]);
            let glob = globset::Glob::new(pattern).unwrap().compile_matcher();
            assert!(glob.is_match(format!("{directory}/file.ts")));
            assert!(glob.is_match(format!("{directory}/nested/file.ts")));
            assert!(!glob.is_match(format!("other/{directory}/file.ts")));
            assert!(!glob.is_match(format!("{directory}-other/file.ts")));
        }
        assert_eq!(split_globs("[!],]/**, *.ts"), vec!["[!],]/**", "*.ts"]);
    }
}
