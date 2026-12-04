use super::{Query, normalized, split_globs};
use crate::error::{AppError, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::DirEntry;
use serde_json::Value;
use std::{collections::HashSet, path::Path};

struct Exclusion {
    pattern: GlobSet,
    when: Option<String>,
    absolute: bool,
}

pub(super) struct PathFilter {
    include: Patterns,
    exclude: Patterns,
    settings: Vec<Exclusion>,
    walk_settings: Vec<Exclusion>,
    needs_absolute: bool,
}

struct Patterns {
    relative: GlobSet,
    absolute: GlobSet,
}

fn is_absolute(pattern: &str) -> bool {
    pattern.starts_with('/') || pattern.as_bytes().get(1) == Some(&b':')
}

impl Patterns {
    fn new(value: &str) -> Result<Self> {
        let (absolute, relative): (Vec<_>, Vec<_>) = input_patterns(value)
            .into_iter()
            .partition(|p| is_absolute(p));
        Ok(Self {
            relative: compile(relative)?,
            absolute: compile(absolute)?,
        })
    }

    fn is_empty(&self) -> bool {
        self.relative.is_empty() && self.absolute.is_empty()
    }

    fn matches(&self, relative: &str, absolute: Option<&str>) -> bool {
        Path::new(relative)
            .ancestors()
            .any(|p| self.relative.is_match(p))
            || absolute.is_some_and(|absolute| {
                Path::new(absolute)
                    .ancestors()
                    .any(|p| self.absolute.is_match(p))
            })
    }
}

fn compile(patterns: impl IntoIterator<Item = String>) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(
            GlobBuilder::new(&pattern)
                .literal_separator(true)
                .backslash_escape(false)
                .build()
                .map_err(|e| {
                    AppError::new("searchGlob", format!("Invalid pattern {pattern}: {e}"))
                })?,
        );
    }
    builder
        .build()
        .map_err(|e| AppError::new("searchGlob", e.to_string()))
}

fn input_patterns(value: &str) -> Vec<String> {
    let value = value.replace('\\', "/");
    split_globs(&value)
        .into_iter()
        .map(|pattern| {
            let pattern = pattern.trim_end_matches('/');
            if pattern.is_empty() || pattern == "." {
                "**".into()
            } else if let Some(pattern) = pattern.strip_prefix("./") {
                pattern.into()
            } else if is_absolute(pattern) {
                visible(Path::new(pattern))
            } else {
                format!("**/{pattern}")
            }
        })
        .collect()
}

pub(super) fn visible(path: &Path) -> String {
    let path = crate::file_moves::visible(path);
    let path = if let Some(unc) = path.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_owned()
    };
    // Windows drive letters are case insensitive even when glob matching is not.
    if path.as_bytes().get(1) == Some(&b':') {
        format!("{}{}", path[..1].to_ascii_lowercase(), &path[1..])
    } else {
        path
    }
}

pub(super) fn relative(path: &Path, root: &Path) -> Option<String> {
    let path = visible(path);
    let root = visible(root);
    let root = root.trim_end_matches('/');
    let prefix = path.get(..root.len())?;
    let same = if cfg!(windows) {
        prefix.eq_ignore_ascii_case(root)
    } else {
        prefix == root
    };
    if !same {
        return None;
    }
    path.get(root.len()..)?.strip_prefix('/').map(str::to_owned)
}

impl PathFilter {
    pub(super) fn new(query: &Query, settings: &Value) -> Result<Self> {
        let settings = if query.use_ignore {
            crate::quick_files::exclusion_rules(settings)
        } else {
            Default::default()
        };
        let mut exclusions = vec![];
        let mut walk_exclusions = vec![];
        for (pattern, value) in settings {
            if pattern.is_empty() || value == false {
                continue;
            }
            let when = value["when"].as_str().map(str::to_owned);
            if value == true || when.is_some() {
                let absolute = is_absolute(&pattern.replace('\\', "/"));
                let compiled = compile([visible(Path::new(&pattern)).trim_end_matches('/').into()])?;
                if absolute || when.is_some() {
                    walk_exclusions.push(Exclusion {
                        pattern: compiled.clone(),
                        when: when.clone(),
                        absolute,
                    });
                }
                exclusions.push(Exclusion {
                    pattern: compiled,
                    when,
                    absolute,
                });
            }
        }
        let include = Patterns::new(&query.include)?;
        let exclude = Patterns::new(&query.exclude)?;
        let needs_absolute = !include.absolute.is_empty()
            || !exclude.absolute.is_empty()
            || walk_exclusions.iter().any(|rule| rule.absolute);
        Ok(Self {
            include,
            exclude,
            settings: exclusions,
            walk_settings: walk_exclusions,
            needs_absolute,
        })
    }

    pub(super) fn is_trivial_for_walk(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty() && self.walk_settings.is_empty()
    }

    /// Fast filter for entries already pruned by `WalkBuilder` (whose relative `true`
    /// exclusions were already enforced via `OverrideBuilder`).
    pub(super) fn accepts_walked(
        &self,
        path: &Path,
        relative: &str,
        root: &Path,
    ) -> Result<bool> {
        if self.is_trivial_for_walk() {
            return Ok(true);
        }
        let absolute = self.needs_absolute.then(|| visible(path));
        if (!self.include.is_empty() && !self.include.matches(relative, absolute.as_deref()))
            || self.exclude.matches(relative, absolute.as_deref())
        {
            return Ok(false);
        }
        if self.walk_settings.is_empty() {
            return Ok(true);
        }
        check_exclusions(&self.walk_settings, relative, Some(root))
    }

    pub(super) fn accepts(&self, path: &Path, root: Option<&Path>) -> Result<bool> {
        let absolute = visible(path);
        let relative = root
            .and_then(|root| relative(path, root))
            .unwrap_or_else(|| absolute.clone());
        if (!self.include.is_empty() && !self.include.matches(&relative, Some(&absolute)))
            || self.exclude.matches(&relative, Some(&absolute))
        {
            return Ok(false);
        }
        if self.settings.is_empty() {
            return Ok(true);
        }
        check_exclusions(&self.settings, &relative, root)
    }
}

fn check_exclusions(rules: &[Exclusion], relative: &str, root: Option<&Path>) -> Result<bool> {
    for ancestor in Path::new(relative)
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
    {
        let mut absolute_buf = None;
        let mut absolute_visible = None;
        for rule in rules {
            let candidate = if rule.absolute {
                let abs_str = absolute_visible.get_or_insert_with(|| {
                    let abs = absolute_buf.get_or_insert_with(|| {
                        root.map_or_else(|| ancestor.to_path_buf(), |r| r.join(ancestor))
                    });
                    visible(abs)
                });
                Path::new(abs_str.as_str())
            } else {
                ancestor
            };
            if !rule.pattern.is_match(candidate) {
                continue;
            }
            let Some(when) = &rule.when else {
                return Ok(false);
            };
            let abs = absolute_buf.get_or_insert_with(|| {
                root.map_or_else(|| ancestor.to_path_buf(), |r| r.join(ancestor))
            });
            let basename = ancestor.file_stem().unwrap_or_default().to_string_lossy();
            let sibling = abs.with_file_name(when.replace("$(basename)", &basename));
            if sibling.try_exists()? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(super) fn enumeration_settings(query: &Query, settings: &Value) -> Value {
    let mut settings = if query.use_ignore {
        settings.clone()
    } else {
        serde_json::json!({})
    };
    if !query.use_ignore {
        settings["search.useIgnoreFiles"] = false.into();
    }
    settings["search.followSymlinks"] = query.follow_symlinks.into();
    settings
}

/// Restricts a `WalkBuilder` traversal to a specific set of target files and
/// their ancestor directories so `open_only`, `changed_only`, and external tabs
/// obey all nested `.gitignore` / `.ignore` rules without scanning the whole tree.
pub(super) struct TargetScope {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

impl TargetScope {
    pub(super) fn from_normalized_keys<'a>(keys: impl IntoIterator<Item = &'a String>) -> Self {
        let mut files = HashSet::new();
        let mut dirs = HashSet::new();
        for key in keys {
            files.insert(key.clone());
            let mut cursor = key.as_str();
            while let Some(slash) = cursor.rfind('/') {
                cursor = &cursor[..slash];
                if cursor.is_empty() || cursor == "/" || !dirs.insert(cursor.to_owned()) {
                    break;
                }
            }
        }
        Self { files, dirs }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub(super) fn allows(&self, entry: &DirEntry) -> bool {
        if entry.depth() == 0 {
            return true;
        }
        let key = normalized(&entry.path().to_string_lossy());
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            self.dirs.contains(&key)
        } else {
            self.files.contains(&key)
        }
    }
}
