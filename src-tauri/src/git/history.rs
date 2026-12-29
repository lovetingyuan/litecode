use super::{context, git_error};
use crate::{error::Result, state::AppState};
use git2::{Commit, ErrorCode, Oid, Repository, Sort};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use tauri::{State, WebviewWindow};

const MAX_PAGE_SIZE: usize = 200;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryCommit {
    pub sha: String,
    pub summary: String,
    pub snippet: Option<String>,
    pub author: String,
    pub author_time: i64,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub head: Option<String>,
    pub commits: Vec<HistoryCommit>,
    pub next_skip: Option<usize>,
}

fn parse_sha(sha: &str) -> Result<Oid> {
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(git_error("A full commit SHA is required"));
    }
    Oid::from_str(sha).map_err(git_error)
}

fn commit_summary(commit: &Commit<'_>) -> String {
    commit
        .summary_bytes()
        .map(|bytes| String::from_utf8_lossy(bytes).trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| {
            String::from_utf8_lossy(commit.message_bytes())
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_owned()
        })
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct HistoryAuthor {
    name: String,
    email: String,
}

impl HistoryAuthor {
    fn from_commit(commit: &Commit<'_>) -> Self {
        let author = commit.author();
        Self {
            name: String::from_utf8_lossy(author.name_bytes()).into_owned(),
            email: String::from_utf8_lossy(author.email_bytes()).into_owned(),
        }
    }
}

#[derive(Default, Deserialize)]
pub struct HistoryFilter {
    text: String,
    authors: BTreeSet<HistoryAuthor>,
    since: Option<i64>,
    until: Option<i64>,
}

struct Search {
    message: Regex,
    prefix: Option<String>,
}

impl Search {
    fn new(text: &str) -> Result<Option<Self>> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let message = RegexBuilder::new(&regex::escape(text))
            .case_insensitive(true)
            .build()
            .map_err(git_error)?;
        let prefix = (text.len() >= 4 && text.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| text.to_ascii_lowercase());
        Ok(Some(Self { message, prefix }))
    }

    fn matches(&self, commit: &Commit<'_>, snippet: &mut Option<String>) -> bool {
        if self
            .prefix
            .as_ref()
            .is_some_and(|prefix| commit.id().to_string().starts_with(prefix))
        {
            return true;
        }
        let message = String::from_utf8_lossy(commit.message_bytes());
        let Some(hit) = self.message.find(&message) else {
            return false;
        };
        if !self.message.is_match(&commit_summary(commit)) {
            let line = message[..hit.start()]
                .rsplit('\n')
                .next()
                .unwrap_or_default();
            let offset = line.char_indices().rev().nth(15).map_or(0, |(i, _)| i);
            let start = hit.start() - line.len() + offset;
            *snippet = Some(
                message[start..]
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(160)
                    .collect(),
            );
        }
        true
    }
}

fn read(
    root: &Path,
    head: Option<&str>,
    skip: usize,
    limit: usize,
    filter: HistoryFilter,
) -> Result<HistoryPage> {
    let repo = Repository::open(root).map_err(git_error)?;
    let start = match head {
        Some(sha) => parse_sha(sha)?,
        None => match repo.head().and_then(|reference| reference.peel_to_commit()) {
            Ok(commit) => commit.id(),
            Err(error) if matches!(error.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                return Ok(HistoryPage {
                    head: None,
                    commits: vec![],
                    next_skip: None,
                });
            }
            Err(error) => return Err(git_error(error)),
        },
    };
    let page_size = limit.clamp(1, MAX_PAGE_SIZE);
    let mut walk = repo.revwalk().map_err(git_error)?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)
        .map_err(git_error)?;
    walk.push(start).map_err(git_error)?;

    let search = Search::new(&filter.text)?;
    let mut commits = Vec::with_capacity(page_size);
    let mut next_skip = None;
    for (index, entry) in walk.enumerate().skip(skip) {
        let oid = entry.map_err(git_error)?;
        let commit = repo.find_commit(oid).map_err(git_error)?;
        let author = commit.author();
        let author_time = author.when().seconds();
        if filter.since.is_some_and(|since| author_time < since)
            || filter.until.is_some_and(|until| author_time > until)
            || (!filter.authors.is_empty()
                && !filter
                    .authors
                    .contains(&HistoryAuthor::from_commit(&commit)))
        {
            continue;
        }
        let mut snippet = None;
        if search
            .as_ref()
            .is_some_and(|query| !query.matches(&commit, &mut snippet))
        {
            continue;
        }
        if commits.len() == page_size {
            // Resume at the first unreturned match without re-filtering earlier commits.
            next_skip = Some(index);
            break;
        }
        commits.push(HistoryCommit {
            sha: oid.to_string(),
            summary: commit_summary(&commit),
            snippet,
            author: String::from_utf8_lossy(author.name_bytes()).into_owned(),
            author_time,
        });
    }

    Ok(HistoryPage {
        head: Some(start.to_string()),
        commits,
        next_skip,
    })
}

#[tauri::command]
pub async fn git_history_authors(
    window: WebviewWindow,
    state: State<'_, AppState>,
    expected_root: String,
    session: u64,
    repository: String,
    head: String,
) -> Result<BTreeSet<HistoryAuthor>> {
    let root = context(&state, window.label(), &expected_root, session, &repository)?;
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<_> {
        let repo = Repository::open(root).map_err(git_error)?;
        let mut walk = repo.revwalk().map_err(git_error)?;
        walk.push(parse_sha(&head)?).map_err(git_error)?;
        let mut authors = BTreeSet::new();
        for entry in walk {
            let commit = repo
                .find_commit(entry.map_err(git_error)?)
                .map_err(git_error)?;
            authors.insert(HistoryAuthor::from_commit(&commit));
        }
        Ok(authors)
    })
    .await
    .map_err(git_error)??;
    context(&state, window.label(), &expected_root, session, &repository)?;
    Ok(result)
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    head: Option<String>,
    skip: usize,
    limit: usize,
    filter: HistoryFilter,
}

#[tauri::command]
pub async fn git_commit_history(
    window: WebviewWindow,
    state: State<'_, AppState>,
    expected_root: String,
    session: u64,
    repository: String,
    query: HistoryQuery,
) -> Result<HistoryPage> {
    let root = context(&state, window.label(), &expected_root, session, &repository)?;
    let result = tauri::async_runtime::spawn_blocking(move || {
        read(
            &root,
            query.head.as_deref(),
            query.skip,
            query.limit,
            query.filter,
        )
    })
    .await
    .map_err(git_error)??;
    context(&state, window.label(), &expected_root, session, &repository)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::canonical;
    use git2::{Signature, Time};
    use std::path::PathBuf;

    fn repo_fixture() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = canonical(temp.path()).unwrap();
        Repository::init(&root).unwrap();
        (temp, root)
    }

    fn make_commit(root: &Path, message: &str, author_name: &str, timestamp: i64) -> String {
        let repo = Repository::open(root).unwrap();
        let mut index = repo.index().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = Signature::new(
            author_name,
            "author@example.invalid",
            &Time::new(timestamp, 0),
        )
        .unwrap();
        let parents: Vec<Commit<'_>> = repo
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok())
            .into_iter()
            .collect();
        let parent_refs: Vec<&Commit<'_>> = parents.iter().collect();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            &parent_refs,
        )
        .unwrap()
        .to_string()
    }

    #[test]
    fn unborn_branch_returns_empty_history() {
        let (_temp, root) = repo_fixture();
        let page = read(&root, None, 0, 50, HistoryFilter::default()).unwrap();
        assert_eq!(
            page,
            HistoryPage {
                head: None,
                commits: vec![],
                next_skip: None,
            }
        );
    }

    #[test]
    fn paginates_current_branch_and_pins_head_across_pages() {
        let (_temp, root) = repo_fixture();
        let first = make_commit(&root, "first commit\n\ndetails", "Alice", 1_700_000_001);
        let second = make_commit(&root, "second commit", "Bob", 1_700_000_002);
        let third = make_commit(&root, "third commit", "Carol", 1_700_000_003);

        let page1 = read(&root, None, 0, 2, HistoryFilter::default()).unwrap();
        assert_eq!(page1.head.as_deref(), Some(third.as_str()));
        assert_eq!(page1.next_skip, Some(2));
        assert_eq!(
            page1
                .commits
                .iter()
                .map(|c| (
                    c.sha.as_str(),
                    c.summary.as_str(),
                    c.author.as_str(),
                    c.author_time
                ))
                .collect::<Vec<_>>(),
            vec![
                (third.as_str(), "third commit", "Carol", 1_700_000_003),
                (second.as_str(), "second commit", "Bob", 1_700_000_002),
            ]
        );

        // Creating a new commit after page 1 must not shift page 2 when pinned to page1.head.
        let _fourth = make_commit(&root, "fourth commit", "Dave", 1_700_000_004);
        let page2 = read(&root, page1.head.as_deref(), 2, 2, HistoryFilter::default()).unwrap();
        assert_eq!(page2.head.as_deref(), Some(third.as_str()));
        assert_eq!(page2.next_skip, None);
        assert_eq!(
            page2.commits,
            vec![HistoryCommit {
                sha: first,
                summary: "first commit".into(),
                snippet: None,
                author: "Alice".into(),
                author_time: 1_700_000_001,
            }]
        );
    }

    #[test]
    fn filters_before_paging_and_keeps_older_ancestors_with_recent_author_dates() {
        let (_temp, root) = repo_fixture();
        let first = make_commit(&root, "title\n\nDetails: FIX crash", "Alice", 100);
        // Place more than a UI page of non-matching commits between the two results.
        for i in 0..51 {
            make_commit(&root, &format!("fix unrelated {i}"), "Carol", 110);
        }
        make_commit(&root, "fix too old", "Alice", 90);
        make_commit(&root, "fix typo", "Bob", 120);
        make_commit(&root, "other", "Bob", 121);
        let filter = || HistoryFilter {
            text: "fix".into(),
            authors: ["Alice", "Bob"]
                .map(|name| HistoryAuthor {
                    name: name.into(),
                    email: "author@example.invalid".into(),
                })
                .into(),
            since: Some(100),
            until: Some(121),
        };
        let page = read(&root, None, 0, 1, filter()).unwrap();
        assert_eq!(page.commits[0].author, "Bob");
        let next = read(
            &root,
            page.head.as_deref(),
            page.next_skip.unwrap(),
            1,
            filter(),
        )
        .unwrap();
        assert_eq!(next.commits[0].sha, first);
        assert_eq!(
            next.commits[0].snippet.as_deref(),
            Some("Details: FIX crash")
        );
        assert_eq!(next.next_skip, None);
    }

    #[test]
    fn hash_prefix_requires_four_digits_and_still_searches_messages() {
        let (_temp, root) = repo_fixture();
        let sha = make_commit(&root, "xyz", "Alice", 100);
        make_commit(&root, &format!("see {}", &sha[..4]), "Bob", 110);
        for (length, count) in [(3, 1), (4, 2), (40, 1)] {
            let filter = HistoryFilter {
                text: sha[..length].to_uppercase(),
                ..Default::default()
            };
            let page = read(&root, None, 0, 50, filter).unwrap();
            assert_eq!(page.commits.len(), count);
        }
    }

    #[test]
    fn rejects_invalid_head_sha() {
        let (_temp, root) = repo_fixture();
        let error = read(&root, Some("not-a-sha"), 0, 50, HistoryFilter::default()).unwrap_err();
        assert_eq!(error.code, "git");
    }
}
