use crate::files;
use crate::sync::MutexExt;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::SystemTime,
};

type FileStamp = Option<(u64, Option<SystemTime>)>;

struct CachedSettings {
    user_stamp: FileStamp,
    workspace_stamp: FileStamp,
    value: Arc<Value>,
}

#[derive(Default)]
pub struct SettingsCache {
    entries: Mutex<HashMap<(PathBuf, Option<PathBuf>), CachedSettings>>,
}

fn file_stamp(path: &Path) -> FileStamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

impl SettingsCache {
    pub fn load(
        &self,
        user: &Path,
        workspace: Option<&Path>,
        warnings: &mut Vec<String>,
    ) -> Arc<Value> {
        let user_stamp = file_stamp(user);
        let workspace_file = workspace.map(|root| root.join(".litecode/settings.json"));
        let workspace_stamp = workspace_file.as_deref().and_then(file_stamp);
        let key = (user.to_path_buf(), workspace.map(Path::to_path_buf));
        {
            let entries = self.entries.lock_recover();
            if let Some(cached) = entries.get(&key)
                && cached.user_stamp == user_stamp
                && cached.workspace_stamp == workspace_stamp
            {
                return Arc::clone(&cached.value);
            }
        }
        let mut local_warnings = vec![];
        let value = Arc::new(load_settings(user, workspace, &mut local_warnings));
        if local_warnings.is_empty() {
            let mut entries = self.entries.lock_recover();
            if entries.len() >= 16 && !entries.contains_key(&key) {
                entries.clear();
            }
            entries.insert(
                key,
                CachedSettings {
                    user_stamp,
                    workspace_stamp,
                    value: Arc::clone(&value),
                },
            );
        } else {
            warnings.extend(local_warnings);
        }
        value
    }
}

pub fn read_json(path: &Path, warnings: &mut Vec<String>) -> Value {
    match fs::read(path) {
        Ok(bytes) => {
            let parsed = if matches!(
                path.file_name().and_then(|s| s.to_str()),
                Some("settings.json" | "keybindings.json")
            ) {
                parse(&bytes).map_err(|e| e.to_string())
            } else {
                serde_json::from_slice(&bytes).map_err(|e| e.to_string())
            };
            parsed.unwrap_or_else(|e| {
                crate::logging::warning("configuration_parse_failed", None, &format!("Could not parse {}. Parser output omitted.", path.display()));
                let backup = path.with_extension(format!("corrupt-{}.json", &files::hash(&bytes)[..12]));
                let preserved = files::atomic_write(&backup, &bytes).is_ok();
                warnings.push(format!(
                    "Cannot read {}: {e}. {}",
                    path.display(), if preserved { format!("Original bytes preserved at {}", backup.display()) } else { "Could not create a corruption backup; inspect file permissions before editing configuration.".into() }
                ));
                Value::Null
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(e) => {
            crate::logging::warning(
                "configuration_read_failed",
                None,
                &format!("{}: {e}", path.display()),
            );
            warnings.push(format!("{}: {e}", path.display()));
            Value::Null
        }
    }
}

pub fn load_settings(user: &Path, workspace: Option<&Path>, warnings: &mut Vec<String>) -> Value {
    let mut settings = defaults();
    for path in std::iter::once(user.to_path_buf())
        .chain(workspace.map(|root| root.join(".litecode/settings.json")))
    {
        if let Some(values) = read_json(&path, warnings).as_object() {
            for (key, value) in values {
                if matches!(
                    key.as_str(),
                    "files.exclude"
                        | "search.exclude"
                        | "terminal.integrated.profiles.windows"
                        | "terminal.integrated.env.windows"
                ) && let Some(rules) = value.as_object()
                {
                    settings[key].as_object_mut().unwrap().extend(rules.clone());
                } else if !matches!(
                    key.as_str(),
                    "files.exclude"
                        | "search.exclude"
                        | "terminal.integrated.profiles.windows"
                        | "terminal.integrated.env.windows"
                ) {
                    settings[key] = value.clone();
                }
            }
        }
    }
    settings
}

pub fn parse(bytes: &[u8]) -> Result<Value, serde_json_lenient::Error> {
    serde_json_lenient::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
}

pub fn defaults() -> Value {
    static DEFAULTS: OnceLock<Value> = OnceLock::new();
    DEFAULTS
        .get_or_init(|| {
            let schema: Value =
                serde_json::from_str(include_str!("../../src/config/settings-schema.json"))
                    .unwrap();
            Value::Object(
                schema["properties"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, setting)| (key.clone(), setting["default"].clone()))
                    .collect(),
            )
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_maps_merge_entries_and_null_profiles_hide_detection() {
        let temp = tempfile::tempdir().unwrap();
        let user = temp.path().join("settings.json");
        let root = temp.path().join("project");
        fs::create_dir_all(root.join(".litecode")).unwrap();
        fs::write(&user, r#"{"terminal.integrated.env.windows":{"A":"user","B":"keep"},"terminal.integrated.profiles.windows":{"Test":{"path":"C:/shell.exe"}}}"#).unwrap();
        fs::write(root.join(".litecode/settings.json"), r#"{"terminal.integrated.env.windows":{"A":null},"terminal.integrated.profiles.windows":{"Command Prompt":null}}"#).unwrap();
        let config = load_settings(&user, Some(&root), &mut vec![]);
        assert!(config["terminal.integrated.env.windows"]["A"].is_null());
        assert_eq!(config["terminal.integrated.env.windows"]["B"], "keep");
        assert!(config["terminal.integrated.profiles.windows"]["Test"].is_object());
        assert!(config["terminal.integrated.profiles.windows"]["Command Prompt"].is_null());
    }

    #[test]
    fn exclusion_patterns_merge_individually_across_configuration_layers() {
        let temp = tempfile::tempdir().unwrap();
        let user = temp.path().join("settings.json");
        let root = temp.path().join("project");
        fs::create_dir_all(root.join(".litecode")).unwrap();
        fs::write(&user, r#"{"search.exclude":{"**/node_modules":false,"**/cache":true},"files.exclude":{"**/*.js":{"when":"$(basename).ts"}}}"#).unwrap();
        fs::write(
            root.join(".litecode/settings.json"),
            r#"{"search.exclude":{"**/cache":false,"generated":true}}"#,
        )
        .unwrap();
        let settings = load_settings(&user, Some(&root), &mut vec![]);
        assert_eq!(settings["search.exclude"]["**/node_modules"], false);
        assert_eq!(settings["search.exclude"]["**/cache"], false);
        assert_eq!(settings["search.exclude"]["generated"], true);
        assert_eq!(settings["search.exclude"]["**/bower_components"], true);
        assert_eq!(settings["files.exclude"]["**/.git"], true);
        assert_eq!(
            settings["files.exclude"]["**/*.js"]["when"],
            "$(basename).ts"
        );
        fs::write(root.join(".litecode/settings.json"), "{}").unwrap();
        assert_eq!(
            load_settings(&user, Some(&root), &mut vec![])["search.exclude"]["**/cache"],
            true
        );
    }

    #[test]
    fn jsonc_keeps_string_contents_and_accepts_comments_and_trailing_commas() {
        let value = parse(
            br#"{ // a comment
          "editor.lineHeight": 24,
          "path": "C:\\tools\\node.exe",
          "url": "https://example.com/*not a comment*/",
          "items": [1, /* block comment */ 2,],
        }"#,
        )
        .unwrap();
        assert_eq!(value["editor.lineHeight"], 24);
        assert_eq!(value["path"], r"C:\tools\node.exe");
        assert_eq!(value["url"], "https://example.com/*not a comment*/");
        assert_eq!(value["items"], serde_json::json!([1, 2]));
        assert!(parse(br#"{"broken": }"#).is_err());
    }

    #[test]
    fn settings_merge_defaults_user_and_workspace_and_reset_deleted_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let user = temp.path().join("settings.json");
        let workspace = temp.path().join("project");
        fs::create_dir_all(workspace.join(".litecode")).unwrap();
        let project = workspace.join(".litecode/settings.json");
        fs::write(
            &user,
            "{ // user\n\"editor.lineHeight\":24,\"editor.fontSize\":16,}",
        )
        .unwrap();
        fs::write(&project, "{/* project */\"editor.lineHeight\":30,}").unwrap();
        let mut warnings = vec![];
        let settings = load_settings(&user, Some(&workspace), &mut warnings);
        assert_eq!(settings["editor.lineHeight"], 30);
        assert_eq!(settings["editor.fontSize"], 16);
        assert_eq!(settings["editor.tabSize"], 4);
        assert!(warnings.is_empty());
        fs::write(&project, "{}").unwrap();
        assert_eq!(
            load_settings(&user, Some(&workspace), &mut warnings)["editor.lineHeight"],
            24
        );
        fs::write(&user, "{}").unwrap();
        assert_eq!(
            load_settings(&user, Some(&workspace), &mut warnings)["editor.lineHeight"],
            20
        );
        assert!(
            !user
                .with_extension(format!("corrupt-{}.json", &files::hash(b"{}")[..12]))
                .exists()
        );
        fs::write(&user, "{ broken }").unwrap();
        assert_eq!(
            load_settings(&user, None, &mut warnings)["editor.lineHeight"],
            20
        );
        assert_eq!(warnings.len(), 1);
        assert!(
            user.with_extension(format!(
                "corrupt-{}.json",
                &files::hash(b"{ broken }")[..12]
            ))
            .is_file()
        );
    }
}
