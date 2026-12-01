mod paths;
#[cfg(test)]
#[path = "search/scope_tests.rs"]
mod scope_tests;
mod text;

use crate::sync::MutexExt;
use crate::{
    error::{AppError, Result},
    media::media_type,
    state::{AppState, Mirror, SearchTask},
};
use paths::{CandidateFiles, PathBatch, PathFilter};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{Manager, State, WebviewWindow, ipc::Channel};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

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

fn key(label: &str, id: &str) -> String {
    format!("{label}/{id}")
}
fn normalized(path: &str) -> String {
    crate::file_moves::visible(Path::new(path)).to_lowercase()
}

pub fn rg_path(app: &tauri::AppHandle) -> PathBuf {
    let executable = if cfg!(windows) { "rg.exe" } else { "rg" };
    app.path()
        .resource_dir()
        .ok()
        .map(|p| p.join("tools").join(executable))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("rg"))
}

#[cfg(test)]
pub(crate) fn test_rg_path() -> PathBuf {
    if cfg!(windows) {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/rg.exe")
    } else {
        PathBuf::from("rg")
    }
}

fn add_arguments(command: &mut Command, query: &Query) {
    command.args([
        "--json",
        "--line-buffered",
        "--pcre2",
        "--multiline",
        "--line-number",
        "--hidden",
        "--color=never",
        "--no-config",
        "--max-filesize=20M",
    ]);
    if !query.case_sensitive {
        command.arg("--ignore-case");
    }
    if !query.use_ignore {
        command.arg("--no-ignore");
    }
    if query.follow_symlinks {
        command.arg("--follow");
    }
    if let Some(encoding) = &query.encoding {
        command.args(["--encoding", encoding]);
    }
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

const MAX_RESULTS: usize = 20_000;
const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

fn parse_matches<'a>(
    value: &'a serde_json::Value,
    path: &'a str,
    mirror: Option<&'a Mirror>,
    limit: usize,
) -> impl Iterator<Item = SearchMatch> + 'a {
    let data = &value["data"];
    let text = data["lines"]["text"].as_str().unwrap_or("");
    let start_line = data["line_number"].as_u64().unwrap_or(1) as usize;
    let (mut offset, mut line, mut column) = (0, start_line, 1);
    let mut position = move |target: usize| {
        let mut target = target.min(text.len());
        while !text.is_char_boundary(target) {
            target -= 1;
        }
        if target < offset {
            (offset, line, column) = (0, start_line, 1);
        }
        for c in text[offset..target].chars() {
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += c.len_utf16();
            }
        }
        offset = target;
        (line, column)
    };
    let mut preview_line = None;
    let mut preview = String::new();
    data["submatches"]
        .as_array()
        .filter(|_| value["type"] == "match" && data["lines"]["text"].is_string())
        .into_iter()
        .flatten()
        .take(limit)
        .map(move |m| {
            let start = (m["start"].as_u64().unwrap_or(0) as usize).min(text.len());
            let (line, column) = position(start);
            let (end_line, end_column) = position(m["end"].as_u64().unwrap_or(0) as usize);
            if preview_line != Some(line) {
                let mut boundary = start;
                while !text.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                let line_start = text[..boundary].rfind('\n').map_or(0, |i| i + 1);
                preview = text[line_start..]
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(2000)
                    .collect::<String>()
                    .trim_end()
                    .into();
                preview_line = Some(line);
            }
            SearchMatch {
                path: path.into(),
                document_id: mirror.map(|d| d.id.clone()),
                version: mirror.map(|d| d.version),
                line,
                column,
                end_line,
                end_column,
                preview: preview.clone(),
                matched: m["match"]["text"].as_str().unwrap_or("").into(),
            }
        })
}

async fn read_event(
    reader: &mut (impl AsyncBufRead + Unpin),
    task: &SearchTask,
    skip_matches: bool,
) -> Result<Option<Vec<u8>>> {
    read_record(
        reader,
        task,
        b'\n',
        skip_matches.then_some(b"{\"type\":\"match\","),
    )
    .await
}

async fn read_record(
    reader: &mut (impl AsyncBufRead + Unpin),
    task: &SearchTask,
    delimiter: u8,
    skip_prefix: Option<&[u8]>,
) -> Result<Option<Vec<u8>>> {
    let mut bytes = vec![];
    loop {
        if task.cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        if skip_prefix.is_some_and(|prefix| bytes.starts_with(prefix)) {
            // A rejected file's match may exceed the event limit on its own.
            let chunk = tokio::select! {
                chunk = reader.fill_buf() => chunk?,
                _ = tokio::time::sleep(Duration::from_millis(40)) => continue,
            };
            let end = chunk.iter().position(|&byte| byte == delimiter);
            let consumed = end.map_or(chunk.len(), |index| index + 1);
            reader.consume(consumed);
            if end.is_some() || consumed == 0 {
                return Ok(Some(vec![]));
            }
            continue;
        }
        let limit = skip_prefix
            .filter(|prefix| bytes.len() < prefix.len())
            .map_or(MAX_EVENT_BYTES + 1, <[u8]>::len);
        let mut bounded = (&mut *reader).take((limit - bytes.len()) as u64);
        let read = tokio::select! {
            read = bounded.read_until(delimiter, &mut bytes) => read?,
            _ = tokio::time::sleep(Duration::from_millis(40)) => continue,
        };
        if bytes.len() > MAX_EVENT_BYTES {
            return Err(AppError::new(
                "searchLimit",
                "A search result exceeded 8 MiB. Narrow the query or exclude files with very long lines.",
            ));
        }
        if read == 0 || bytes.last() == Some(&delimiter) {
            return Ok((!bytes.is_empty()).then_some(bytes));
        }
    }
}

async fn send_batch(
    task: &SearchTask,
    channel: &Channel<SearchBatch>,
    batch: &mut SearchBatch,
) -> bool {
    while batch.sequence > task.acknowledged.load(Ordering::Acquire) + 3 {
        if task.cancelled.load(Ordering::Acquire) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    if !batch.errors.is_empty() && !task.cancelled.load(Ordering::Acquire) {
        // ripgrep diagnostics may echo the search pattern or source lines.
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

async fn read_stream_event(
    reader: &mut (impl AsyncBufRead + Unpin),
    task: &SearchTask,
    channel: &Channel<SearchBatch>,
    batch: &mut SearchBatch,
    flush: &mut tokio::time::Interval,
    skip_matches: bool,
) -> Result<Option<Vec<u8>>> {
    // Keep the read alive across flushes so partially received JSON is preserved.
    let event = read_event(reader, task, skip_matches);
    tokio::pin!(event);
    loop {
        tokio::select! {
            next = &mut event => return next,
            _ = flush.tick() => {
                if !batch.matches.is_empty() && !send_batch(task, channel, batch).await {
                    task.cancelled.store(true, Ordering::Release);
                    return Ok(None);
                }
            }
        }
    }
}

struct SearchRun<'a> {
    rg: &'a Path,
    query: &'a Query,
    task: &'a Arc<SearchTask>,
    channel: &'a Channel<SearchBatch>,
    batch: &'a mut SearchBatch,
    count: usize,
}

impl SearchRun<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new(self.rg);
        add_arguments(&mut command, self.query);
        command
            .arg("--")
            .arg(crate::replacement::pattern(self.query));
        command
    }

    async fn run_rg(
        &mut self,
        root: Option<&Path>,
        mirror: Option<&Mirror>,
        files: &[String],
    ) -> Result<()> {
        let mut command = self.command();
        if let Some(root) = root {
            command.current_dir(root);
        }
        if mirror.is_some() {
            command.arg("-");
        } else if files.is_empty() {
            return Ok(());
        } else {
            command.args(files);
        }
        let Self {
            task,
            channel,
            batch,
            count,
            ..
        } = self;
        command
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().map_err(|e| {
            AppError::new(
                "searchTool",
                format!("Cannot start bundled ripgrep with PCRE2: {e}"),
            )
        })?;
        if let Some(mirror) = mirror {
            let mut stdin = child.stdin.take().unwrap();
            let text = mirror.text.clone();
            tokio::spawn(async move {
                let _ = stdin.write_all(text.as_bytes()).await;
            });
        } else {
            drop(child.stdin.take());
        }
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut flush = tokio::time::interval(Duration::from_millis(40));
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut match_path = mirror.map(|m| m.path.clone().unwrap_or_else(|| m.id.clone()));
        loop {
            let next = match read_stream_event(
                &mut reader,
                task,
                channel,
                batch,
                &mut flush,
                match_path.is_none(),
            )
            .await
            {
                Ok(next) => next,
                Err(error) if error.code == "searchLimit" => {
                    batch.limited = true;
                    batch.errors.push(error.message);
                    let _ = child.kill().await;
                    break;
                }
                Err(error) => return Err(error),
            };
            if task.cancelled.load(Ordering::Acquire) {
                let _ = child.kill().await;
                break;
            }
            let Some(line) = next else { break };
            if line.is_empty() {
                continue;
            }
            let value: serde_json::Value = serde_json::from_slice(&line)?;
            match value["type"].as_str() {
                // ripgrep emits begin only when it has a result for this file.
                Some("begin") if mirror.is_none() => {
                    match_path = None;
                    let Some(relative) = value["data"]["path"]["text"].as_str() else {
                        continue;
                    };
                    let relative = relative.trim_start_matches(".\\").trim_start_matches("./");
                    let path = root.unwrap().join(relative);
                    let display = path.to_string_lossy().into_owned();
                    let task = Arc::clone(task);
                    let encoding = self.query.encoding.clone();
                    let result = tauri::async_runtime::spawn_blocking(move || {
                        text::is_text(&path, encoding.as_deref(), &task.cancelled)
                    })
                    .await
                    .map_err(|error| AppError::new("searchTool", error.to_string()))?;
                    match result {
                        Ok(true) => match_path = Some(display),
                        Ok(false) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => batch.errors.push(format!("Cannot read {display}: {error}")),
                    }
                    continue;
                }
                Some("end") if mirror.is_none() => {
                    match_path = None;
                    continue;
                }
                Some("match") => {}
                _ => continue,
            }
            let Some(path) = &match_path else { continue };
            let matches = parse_matches(&value, path, mirror, MAX_RESULTS.saturating_sub(*count));
            for m in matches {
                if task.cancelled.load(Ordering::Acquire) {
                    let _ = child.kill().await;
                    break;
                }
                *count += 1;
                batch.matches.push(m);
                if *count >= MAX_RESULTS {
                    batch.limited = true;
                    let _ = child.kill().await;
                    break;
                }
                if batch.matches.len() >= 64 && !send_batch(task, channel, batch).await {
                    task.cancelled.store(true, Ordering::Release);
                    let _ = child.kill().await;
                    return Ok(());
                }
            }
            if batch.limited {
                break;
            }
        }
        let status = child.wait().await?;
        if !status.success()
            && status.code() != Some(1)
            && !task.cancelled.load(Ordering::Acquire)
            && !batch.limited
        {
            batch
                .errors
                .push(format!("The search could not finish ({status})."));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // Each scan shares one query's scope, documents, and streaming state.
    async fn scan(
        &mut self,
        root: &Path,
        filter_root: Option<&Path>,
        filter: &PathFilter,
        settings: &serde_json::Value,
        documents: &HashMap<String, &Mirror>,
        allowed: Option<&HashSet<String>>,
        disk: bool,
    ) -> Result<()> {
        if self.task.cancelled.load(Ordering::Acquire) || self.batch.limited {
            return Ok(());
        }
        let settings = paths::enumeration_settings(self.query, settings);
        let mut candidates = CandidateFiles::start(self.rg, root, &settings)?;
        let mut files = PathBatch::new(&self.command());
        while !self.task.cancelled.load(Ordering::Acquire) && !self.batch.limited {
            let Some(relative) = candidates.next(self.task).await? else {
                break;
            };
            let path = root.join(&relative);
            let key = normalized(&path.to_string_lossy());
            if allowed.is_some_and(|a| !a.contains(&key)) || !filter.accepts(&path, filter_root)? {
                continue;
            }
            if let Some(mirror) = documents.get(&key) {
                self.run_rg(Some(root), Some(mirror), &[]).await?;
            } else if disk && media_type(&path).is_none_or(|(kind, _)| kind.is_text()) {
                // Prefix prevents a file named '-' from being interpreted as stdin.
                let relative = format!("./{relative}");
                if !files.fits(&relative) {
                    self.run_rg(Some(root), None, &files.paths).await?;
                    files.clear();
                    if self.task.cancelled.load(Ordering::Acquire) || self.batch.limited {
                        break;
                    }
                }
                files.push(relative)?;
            }
        }
        if !self.task.cancelled.load(Ordering::Acquire) && !self.batch.limited {
            self.run_rg(Some(root), None, &files.paths).await?;
        }
        Ok(())
    }

    async fn search(
        &mut self,
        root: Option<&Path>,
        documents: &[Mirror],
        settings: &serde_json::Value,
        allowed: Option<&HashSet<String>>,
    ) -> Result<()> {
        // Validate even when the scope contains no files to pass to ripgrep.
        pcre2::bytes::RegexBuilder::new()
            .utf(true)
            .ucp(true)
            .multi_line(true)
            .caseless(!self.query.case_sensitive)
            .build(&crate::replacement::pattern(self.query))
            .map_err(|e| AppError::new("regex", e.to_string()))?;
        let filter = PathFilter::new(self.query, settings)?;
        let documents_by_path: HashMap<_, _> = documents
            .iter()
            .filter_map(|m| m.path.as_deref().map(|p| (normalized(p), m)))
            .collect();
        if let Some(root) = root
            && (!self.query.open_only || !documents_by_path.is_empty())
        {
            self.scan(
                root,
                Some(root),
                &filter,
                settings,
                &documents_by_path,
                allowed,
                !self.query.open_only,
            )
            .await?;
        }
        // Outside-workspace tabs retain their existing scope, without searching other disk files.
        let external_roots: BTreeSet<_> = documents
            .iter()
            .filter_map(|m| m.path.as_deref())
            .filter(|p| root.is_none_or(|r| !crate::file_moves::within(Path::new(p), r)))
            .filter_map(|p| Path::new(p).parent().map(Path::to_path_buf))
            .collect();
        for external in external_roots {
            if self.task.cancelled.load(Ordering::Acquire) || self.batch.limited {
                break;
            }
            let external_documents = documents_by_path
                .iter()
                .filter(|(_, m)| {
                    m.path
                        .as_ref()
                        .is_some_and(|p| Path::new(p).parent() == Some(external.as_path()))
                })
                .map(|(path, mirror)| (path.clone(), *mirror))
                .collect();
            self.scan(
                &external,
                root,
                &filter,
                settings,
                &external_documents,
                allowed,
                false,
            )
            .await?;
        }
        for mirror in documents.iter().filter(|m| m.path.is_none()) {
            if self.task.cancelled.load(Ordering::Acquire) || self.batch.limited {
                break;
            }
            if allowed.is_none() && filter.accepts(Path::new(&mirror.id), None)? {
                self.run_rg(root, Some(mirror), &[]).await?;
            }
        }
        Ok(())
    }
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
    let task = Arc::new(SearchTask {
        cancelled: AtomicBool::new(false),
        acknowledged: AtomicU64::new(0),
    });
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
        let settings = tauri::async_runtime::spawn_blocking(move || {
            let mut warnings = vec![];
            let settings = crate::configuration::load_settings(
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
                let rg = rg_path(&app);
                let mut run = SearchRun {
                    rg: &rg,
                    query: &query,
                    task: &task,
                    channel: &on_batch,
                    batch: &mut batch,
                    count: 0,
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn dense_results_are_lazy_bounded_and_keep_utf16_multiline_positions() {
        let text = "🙂a ".repeat(25_000);
        let submatches: Vec<_> = (0..25_000)
            .map(|i| serde_json::json!({"start": i*6+4, "end": i*6+5, "match": {"text": "a"}}))
            .collect();
        let value = serde_json::json!({"type": "match", "data": {"lines": {"text": text}, "line_number": 3, "submatches": submatches}});
        assert_eq!(parse_matches(&value, "dense.txt", None, 0).count(), 0);
        let mut results = parse_matches(&value, "dense.txt", None, MAX_RESULTS);
        assert_eq!(results.next().unwrap().column, 3);
        let last = results.last().unwrap();
        assert_eq!((last.line, last.column), (3, (MAX_RESULTS - 1) * 4 + 3));
        assert_eq!(parse_matches(&value, "dense.txt", None, 17).count(), 17);
        let value = serde_json::json!({"type":"match","data":{"lines":{"text":"中文🙂x\r\nsecond"},"line_number":4,"submatches":[{"start":6,"end":15,"match":{"text":"🙂x\r\nse"}},{"start":15,"end":18,"match":{"text":"con"}}]}});
        for result in parse_matches(&value, "multi.txt", None, 20) {
            let start = value["data"]["submatches"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["match"]["text"] == result.matched)
                .unwrap();
            let text = value["data"]["lines"]["text"].as_str().unwrap();
            assert_eq!(
                (result.line, result.column),
                byte_position(text, start["start"].as_u64().unwrap() as usize, 4)
            );
            assert_eq!(
                (result.end_line, result.end_column),
                byte_position(text, start["end"].as_u64().unwrap() as usize, 4)
            );
        }
    }

    #[tokio::test]
    async fn sparse_batches_flush_before_eof_without_losing_partial_events() {
        let task = SearchTask {
            cancelled: AtomicBool::new(false),
            acknowledged: AtomicU64::new(0),
        };
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        let channel = Channel::new(move |message| {
            sent.send(message.deserialize::<serde_json::Value>().unwrap())
                .unwrap();
            Ok(())
        });
        let value = serde_json::json!({"type":"match","data":{"lines":{"text":"a"},"line_number":1,"submatches":[{"start":0,"end":1,"match":{"text":"a"}}]}});
        let mut batch = SearchBatch {
            request_id: "stream".into(),
            sequence: 1,
            matches: parse_matches(&value, "a.txt", None, MAX_RESULTS).collect(),
            done: false,
            limited: false,
            cancelled: false,
            errors: vec![],
        };
        let (mut writer, input) = tokio::io::duplex(64);
        let mut reader = BufReader::new(input);
        let mut flush = tokio::time::interval(Duration::from_millis(40));
        // Consume the immediate tick so this exercises a timed flush.
        flush.tick().await;
        writer.write_all(b"{\"type\":").await.unwrap();
        {
            let next =
                read_stream_event(&mut reader, &task, &channel, &mut batch, &mut flush, false);
            tokio::pin!(next);
            tokio::select! {
                event = &mut next => panic!("read finished before the rest of the event: {event:?}"),
                message = tokio::time::timeout(Duration::from_secs(2), received.recv()) => {
                    let message = message.unwrap().unwrap();
                    assert_eq!(message["matches"].as_array().unwrap().len(), 1);
                    assert_eq!(message["sequence"], 1);
                    assert_eq!(message["done"], false);
                }
            }
            writer.write_all(b"\"end\"}\n").await.unwrap();
            assert_eq!(next.await.unwrap().unwrap(), b"{\"type\":\"end\"}\n");
        }
        assert!(batch.matches.is_empty());
        assert_eq!(batch.sequence, 2);
        assert!(received.try_recv().is_err());
    }

    #[tokio::test]
    async fn oversized_events_are_bounded_and_cancelled_reads_stop() {
        let task = SearchTask {
            cancelled: AtomicBool::new(false),
            acknowledged: AtomicU64::new(0),
        };
        let bytes = vec![b'a'; MAX_EVENT_BYTES + 100];
        let mut reader = BufReader::new(bytes.as_slice());
        assert_eq!(
            read_event(&mut reader, &task, false)
                .await
                .unwrap_err()
                .code,
            "searchLimit"
        );
        task.cancelled.store(true, Ordering::Release);
        assert!(
            read_event(&mut reader, &task, false)
                .await
                .unwrap()
                .is_none()
        );
        task.cancelled.store(false, Ordering::Release);
        let mut reader = BufReader::new(&b"one\ntwo"[..]);
        assert_eq!(
            read_event(&mut reader, &task, false)
                .await
                .unwrap()
                .unwrap(),
            b"one\n"
        );
        assert_eq!(
            read_event(&mut reader, &task, false)
                .await
                .unwrap()
                .unwrap(),
            b"two"
        );
        assert!(
            read_event(&mut reader, &task, false)
                .await
                .unwrap()
                .is_none()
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
