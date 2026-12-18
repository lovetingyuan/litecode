use crate::formatter_trust::{PRETTIER_CONFIGS, find_config, find_prettier, require_source};
use crate::sync::MutexExt;
use crate::sync::RwLockExt;
use crate::{
    error::{AppError, Result},
    state::AppState,
};
use serde::Serialize;
use std::{fs, path::PathBuf};
use tauri::{Manager, State, WebviewWindow};
use tokio::{io::AsyncWriteExt, process::Command};

pub struct ServerSpec {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub root: Option<PathBuf>,
    pub description: String,
    pub initialization_options: serde_json::Value,
}

// Node's module loader cannot resolve Windows extended-length resource paths.
// Keep canonical paths for authorization, and use Win32 paths at process boundaries.
pub fn process_path(path: &std::path::Path) -> PathBuf {
    let value = path.to_string_lossy();
    if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(local) = value.strip_prefix(r"\\?\") {
        PathBuf::from(local)
    } else {
        path.to_path_buf()
    }
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(name);
    if direct.is_file() {
        return Some(direct);
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .find_map(|directory| {
            [directory.join(name), directory.join(format!("{name}.exe"))]
                .into_iter()
                .find(|p| p.is_file())
        })
}

pub fn settings(window: &WebviewWindow, state: &AppState) -> serde_json::Value {
    let root = state
        .windows
        .lock_recover()
        .get(window.label())
        .and_then(|w| w.root.clone());
    crate::configuration::load_settings(
        &state.data_dir.join("settings.json"),
        root.as_deref(),
        &mut vec![],
    )
}

fn node(window: &WebviewWindow, state: &AppState) -> Result<PathBuf> {
    let configured = settings(window, state)["litecode.nodePath"]
        .as_str()
        .map(PathBuf::from);
    configured.or_else(|| {
        let installed = state.data_dir.join("tools/node-v24.12.0-win-x64/node.exe"); installed.is_file().then_some(installed)
    }).or_else(|| find_executable("node")).ok_or_else(|| AppError::new("missingTool", "Node.js is required for formatting and language services. Install Node.js 24 LTS or set litecode.nodePath to node.exe."))
}

fn packaged(window: &WebviewWindow, path: &str) -> PathBuf {
    let resource = window
        .app_handle()
        .path()
        .resource_dir()
        .unwrap_or_default()
        .join("tools")
        .join(path);
    if resource.exists() {
        process_path(&resource)
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tools")
            .join(path)
    }
}

pub fn server_spec(window: &WebviewWindow, state: &AppState, language: &str) -> Result<ServerSpec> {
    let root = state.require_workspace_trust(window.label())?;
    state.require_language_path(
        window.label(),
        root.as_deref().unwrap_or(std::path::Path::new(".")),
    )?;
    let settings = crate::configuration::load_settings(
        &state.data_dir.join("settings.json"),
        root.as_deref(),
        &mut vec![],
    );
    let tools = process_path(&state.data_dir.join("tools/languages/node_modules"));
    let vue_tools = if tools.join("@vue/language-server/index.js").is_file()
        && tools.join("@vue/typescript-plugin/index.js").is_file()
    {
        tools.clone()
    } else {
        packaged(window, "typescript/node_modules")
    };
    match language {
        "rust" => {
            let executable = settings["rust-analyzer.server.path"].as_str().map(PathBuf::from).or_else(|| find_executable("rust-analyzer")).ok_or_else(|| AppError::new("missingTool", "rust-analyzer is missing. Install your project's Rust toolchain, then run: rustup component add rust-analyzer rust-src rustfmt. Cargo and rustc are also required."))?;
            Ok(ServerSpec {
                executable,
                arguments: vec![],
                root,
                description: "rust-analyzer".into(),
                initialization_options: serde_json::json!({}),
            })
        }
        "typescript" | "javascript" | "vue-typescript" => {
            let vue = language == "vue-typescript";
            if vue && !vue_tools.join("@vue/typescript-plugin/index.js").is_file() {
                return Err(AppError::new(
                    "missingTool",
                    "Vue language tools are missing. Reinstall LiteCode or run npm run build:tools for source builds.",
                ));
            }
            let project_ts = root
                .as_ref()
                .map(|r| r.join("node_modules/typescript/package.json"))
                .filter(|p| p.exists());
            let version = project_ts
                .as_ref()
                .and_then(|p| fs::read(p).ok())
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| v["version"].as_str().map(str::to_owned));
            let old = version
                .as_deref()
                .and_then(|v| v.split('.').next())
                .and_then(|v| v.parse::<u32>().ok())
                .is_some_and(|major| major < 7);
            let native = settings["typescript.native.serverPath"]
                .as_str()
                .map(PathBuf::from)
                .or_else(|| {
                    let native = tools.join("@typescript/native-preview-win32-x64/lib/tsgo.exe");
                    native.is_file().then_some(native)
                })
                .or_else(|| find_executable("tsgo"));
            // tsgo cannot load the JavaScript plugin that maps Vue virtual files.
            if !vue
                && !old
                && let Some(executable) = native
            {
                return Ok(ServerSpec {
                    executable,
                    arguments: vec!["--lsp".into(), "--stdio".into()],
                    root,
                    description: "TypeScript Native LSP".into(),
                    initialization_options: serde_json::json!({}),
                });
            }
            let script = settings["litecode.typescriptLanguageServerPath"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    let installed = tools.join("typescript-language-server/lib/cli.mjs");
                    if installed.is_file() {
                        installed
                    } else {
                        packaged(
                            window,
                            "typescript/node_modules/typescript-language-server/lib/cli.mjs",
                        )
                    }
                });
            if !script.is_file() {
                return Err(AppError::new(
                    "missingTool",
                    "TypeScript language server is missing. Check litecode.typescriptLanguageServerPath or reinstall LiteCode. For source builds, run npm run build:tools. Existing project dependencies are never installed automatically.",
                ));
            }
            Ok(ServerSpec {
                executable: node(window, state)?,
                // The server resolves workspace TypeScript from the LSP root URI.
                arguments: vec![script.to_string_lossy().into(), "--stdio".into()],
                root,
                description: format!(
                    "TypeScript {} compatibility LSP",
                    version.unwrap_or_else(|| "bundled".into())
                ),
                initialization_options: if vue {
                    serde_json::json!({
                        "plugins": [{
                            "name": "@vue/typescript-plugin",
                            "location": vue_tools.join("@vue/typescript-plugin").to_string_lossy(),
                            "languages": ["vue"]
                        }],
                        "tsserver": { "useSyntaxServer": "never" }
                    })
                } else {
                    serde_json::json!({})
                },
            })
        }
        "vue" => {
            let script = vue_tools.join("@vue/language-server/index.js");
            if !script.is_file() {
                return Err(AppError::new(
                    "missingTool",
                    "Vue language server is missing. Reinstall LiteCode or run npm run build:tools for source builds.",
                ));
            }
            let sdk = root
                .as_ref()
                .map(|r| process_path(&r.join("node_modules/typescript/lib")))
                .filter(|p| p.join("typescript.js").is_file())
                .unwrap_or_else(|| vue_tools.join("typescript/lib"));
            Ok(ServerSpec {
                executable: node(window, state)?,
                arguments: vec![
                    script.to_string_lossy().into(),
                    "--stdio".into(),
                    format!("--tsdk={}", sdk.display()),
                ],
                root,
                description: "Vue Language Server".into(),
                initialization_options: serde_json::json!({}),
            })
        }
        "html" | "css" | "scss" | "less" | "json" | "jsonc" => {
            let script = packaged(window, "web-language-server.cjs");
            if !script.exists() {
                return Err(AppError::new(
                    "missingTool",
                    "Language service bundle is missing. Run npm run build:tools.",
                ));
            }
            Ok(ServerSpec {
                executable: node(window, state)?,
                arguments: vec![
                    script.to_string_lossy().into(),
                    "--stdio".into(),
                    language.into(),
                ],
                root,
                description: format!("Microsoft {language} language service"),
                initialization_options: serde_json::json!({}),
            })
        }
        _ => Err(AppError::new(
            "language",
            "This language supports syntax highlighting and general editing only",
        )),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolReport {
    pub node: Option<String>,
    pub rustc: Option<String>,
    pub cargo: Option<String>,
    pub rustfmt: Option<String>,
    pub rust_analyzer: Option<String>,
    pub data_dir: String,
}

#[tauri::command]
pub fn tool_status(window: WebviewWindow, state: State<'_, AppState>) -> ToolReport {
    ToolReport {
        node: node(&window, &state)
            .ok()
            .map(|p| p.to_string_lossy().into()),
        rustc: find_executable("rustc").map(|p| p.to_string_lossy().into()),
        cargo: find_executable("cargo").map(|p| p.to_string_lossy().into()),
        rustfmt: find_executable("rustfmt").map(|p| p.to_string_lossy().into()),
        rust_analyzer: find_executable("rust-analyzer").map(|p| p.to_string_lossy().into()),
        data_dir: state.data_dir.to_string_lossy().into(),
    }
}

#[tauri::command]
pub async fn format_document(
    window: WebviewWindow,
    path: Option<String>,
    text: String,
    language: String,
) -> Result<String> {
    let (mut child, _empty_config) = crate::state::blocking(window, move |window, state| {
        let workspace_root = state.require_workspace_trust(window.label())?;
        let has_file = path.is_some();
        let path = if let Some(path) = path {
            process_path(&state.authorize(window.label(), &path)?)
        } else {
            let extension = match language.as_str() {
                "typescript" => "ts",
                "typescriptreact" => "tsx",
                "javascript" => "js",
                "javascriptreact" => "jsx",
                "rust" => "rs",
                "jsonc" => "jsonc",
                "html" => "html",
                "css" => "css",
                "scss" => "scss",
                "less" => "less",
                "json" => "json",
                "markdown" => "md",
                "vue" => "vue",
                _ => {
                    return Err(AppError::new(
                        "formatter",
                        "No formatter is configured for this language",
                    ));
                }
            };
            let root = state
                .windows
                .lock_recover()
                .get(window.label())
                .and_then(|w| w.root.clone())
                .unwrap_or_else(|| state.data_dir.clone());
            process_path(&root.join(format!("Untitled.{extension}")))
        };
        let root = workspace_root
            .clone()
            .unwrap_or_else(|| path.parent().unwrap().into());
        let mut sources = if has_file || workspace_root.is_some() {
            vec![path.parent().unwrap().to_path_buf()]
        } else {
            vec![]
        };
        for source in &sources {
            require_source(state, window.label(), source, &workspace_root)?;
        }
        // An explicit empty config prevents implicit discovery outside checked paths.
        let mut empty_config = tempfile::Builder::new().suffix(".json").tempfile()?;
        let mut command;
        if language == "rust" {
            let executable = find_executable("rustfmt").ok_or_else(|| {
                AppError::new(
                    "missingTool",
                    "rustfmt is missing. Run rustup component add rustfmt for your project toolchain.",
                )
            })?;
            command = Command::new(executable);
            command.args(["--emit", "stdout"]);
            if let Some(config) = find_config(&path, &[".rustfmt.toml", "rustfmt.toml"], false)? {
                sources.push(config.clone());
                command.arg("--config-path").arg(process_path(&config));
            } else {
                command.arg("--config-path").arg(empty_config.path());
            }
            if let Some(toolchain) = find_config(
                &root.join("Untitled.rs"),
                &["rust-toolchain", "rust-toolchain.toml"],
                false,
            )? {
                sources.push(toolchain);
            }
            let regex = regex::Regex::new(r#"edition\s*=\s*"(2015|2018|2021|2024)""#).unwrap();
            for directory in path.parent().unwrap().ancestors() {
                if let Ok(cargo) = fs::read_to_string(directory.join("Cargo.toml"))
                    && let Some(captures) = regex.captures(&cargo)
                {
                    command.args(["--edition", &captures[1]]);
                    break;
                }
            }
        } else {
            let config_settings = settings(&window, state);
            let use_editorconfig = config_settings["prettier.useEditorConfig"]
                .as_bool()
                .unwrap_or(true);
            let script = if let Some(script) = find_prettier(&path)? {
                sources.push(script.clone());
                script
            } else {
                packaged(&window, "formatters/node_modules/prettier/bin/prettier.cjs")
            };
            if !script.exists() {
                return Err(AppError::new(
                    "missingTool",
                    "Bundled Prettier is missing. Reinstall LiteCode, or run npm run build:tools for a source build.",
                ));
            }
            command = Command::new(node(&window, state)?);
            command
                .arg(process_path(&script))
                .arg(if use_editorconfig {
                    "--editorconfig"
                } else {
                    "--no-editorconfig"
                })
                .arg("--stdin-filepath")
                .arg(&path);
            // A .json filename may still be a JSONC document (for example tsconfig.json).
            if language == "jsonc" {
                command.args(["--parser", "jsonc"]);
            }
            if let Some(config) = find_config(&path, PRETTIER_CONFIGS, true)? {
                sources.push(config.clone());
                command.arg("--config").arg(process_path(&config));
            } else {
                // --no-config also skips EditorConfig in Prettier's CLI.
                let fallback = serde_json::to_vec(&prettier_fallback_config(&config_settings))?;
                std::io::Write::write_all(&mut empty_config, &fallback)?;
                std::io::Write::flush(&mut empty_config)?;
                command.arg("--config").arg(empty_config.path());
            }
        }
        command
            .current_dir(process_path(&root))
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let child = {
            let _disk = state.disk_lock.write_recover();
            if state.require_workspace_trust(window.label())? != workspace_root {
                return Err(AppError::new(
                    "workspace",
                    "The workspace changed before formatting started.",
                ));
            }
            for source in &sources {
                require_source(state, window.label(), source, &workspace_root)?;
            }
            command.spawn()?
        };
        Ok((child, empty_config))
    })
    .await?;
    let mut stdin = child.stdin.take().unwrap();
    tokio::spawn(async move {
        let _ = stdin.write_all(text.as_bytes()).await;
    });
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| {
            AppError::new(
                "timeout",
                "Formatter exceeded 30 seconds; no edits were applied",
            )
        })??;
    if !output.status.success() {
        return Err(AppError::new(
            "formatter",
            "Could not format the document. Check its syntax and formatter settings.",
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| AppError::new("encoding", e.to_string()))
}

#[tauri::command]
pub async fn install_tools(
    window: WebviewWindow,
    state: State<'_, AppState>,
    kind: String,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let _install_guard = state.tool_lock.try_lock().map_err(|_| {
        AppError::new(
            "toolBusy",
            "A tool installation is already running. Wait for it to finish before retrying.",
        )
    })?;
    if !matches!(kind.as_str(), "node" | "languages") {
        return Err(AppError::new("tool", "Unknown tool package"));
    }
    let tools = process_path(&state.data_dir.join("tools"));
    fs::create_dir_all(&tools)?;
    let node_home = tools.join("node-v24.12.0-win-x64");
    if !node_home.join("node.exe").is_file() {
        let url = "https://nodejs.org/dist/v24.12.0/node-v24.12.0-win-x64.zip";
        let expected = "9c125f61ae947b52e779095830f9cac267846a043ef7192183c84016aaad2812";
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(180))
            .build()
            .map_err(|e| AppError::new("download", e.to_string()))?;
        let mut response = client
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| AppError::new("download", e.to_string()))?;
        let mut bytes = vec![];
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| AppError::new("download", e.to_string()))?
        {
            if window
                .app_handle()
                .get_webview_window(window.label())
                .is_none()
            {
                return Err(AppError::new(
                    "cancelled",
                    "Window closed; tool download cancelled",
                ));
            }
            if bytes.len() + chunk.len() > 100 * 1024 * 1024 {
                return Err(AppError::new("download", "Download exceeded size limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        if format!("{:x}", Sha256::digest(&bytes)) != expected {
            return Err(AppError::new(
                "integrity",
                "Node.js SHA-256 mismatch; download was not installed",
            ));
        }
        let temp = tempfile::tempdir_in(&tools)?;
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .map_err(|e| AppError::new("archive", e.to_string()))?;
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| AppError::new("archive", e.to_string()))?;
            let path = entry
                .enclosed_name()
                .ok_or_else(|| AppError::new("archive", "Unsafe archive entry"))?;
            let target = temp.path().join(path);
            if entry.is_dir() {
                fs::create_dir_all(&target)?;
            } else {
                fs::create_dir_all(target.parent().unwrap())?;
                std::io::copy(&mut entry, &mut fs::File::create(target)?)?;
            }
        }
        fs::rename(temp.path().join("node-v24.12.0-win-x64"), &node_home)?;
    }
    if kind == "node" {
        return Ok("Node.js 24.12.0 installed and verified. It can now be used offline.".into());
    }
    if kind != "languages" {
        return Err(AppError::new("tool", "Unknown tool package"));
    }
    let temp = tempfile::tempdir_in(&tools)?;
    for (source, target) in [
        ("languages-package.json", "package.json"),
        ("languages-package-lock.json", "package-lock.json"),
    ] {
        fs::copy(packaged(&window, source), temp.path().join(target))?;
    }
    let mut command = Command::new(node_home.join("node.exe"));
    command
        .arg(node_home.join("node_modules/npm/bin/npm-cli.js"))
        .args([
            "ci",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--registry=https://registry.npmjs.org",
        ])
        .current_dir(temp.path())
        .env(
            "PATH",
            format!(
                "{};{}",
                node_home.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .kill_on_drop(true)
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let output = tokio::time::timeout(std::time::Duration::from_secs(300), command.output())
        .await
        .map_err(|_| {
            AppError::new(
                "timeout",
                "Language tools installation timed out; previous tools remain available",
            )
        })??;
    if !output.status.success() {
        return Err(AppError::new(
            "install",
            "Could not install language tools. Check your connection and try again.",
        ));
    }
    let destination = tools.join("languages");
    let previous = tools.join("languages-previous");
    if previous.exists() {
        return Err(AppError::new(
            "rollback",
            "A previous tool version is retained at tools/languages-previous. Remove it explicitly before another upgrade.",
        ));
    }
    if destination.exists() {
        fs::rename(&destination, &previous)?;
    }
    if let Err(e) = fs::rename(temp.path(), &destination) {
        if previous.exists() {
            let _ = fs::rename(previous, destination);
        }
        return Err(e.into());
    }
    Ok("Pinned TypeScript Native, TypeScript compatibility server and Vue Language Tools installed. npm verified package integrity against the bundled lockfile.".into())
}

fn prettier_fallback_config(settings: &serde_json::Value) -> serde_json::Value {
    let mut config = serde_json::Map::new();
    if let Some(width) = settings["prettier.printWidth"]
        .as_u64()
        .filter(|value| (1..=10000).contains(value))
    {
        config.insert("printWidth".into(), width.into());
    }
    if let Some(width) = settings["prettier.tabWidth"]
        .as_u64()
        .filter(|value| (1..=16).contains(value))
    {
        config.insert("tabWidth".into(), width.into());
    }
    for (setting, option) in [
        ("prettier.useTabs", "useTabs"),
        ("prettier.semi", "semi"),
        ("prettier.singleQuote", "singleQuote"),
        ("prettier.jsxSingleQuote", "jsxSingleQuote"),
        ("prettier.bracketSpacing", "bracketSpacing"),
        ("prettier.bracketSameLine", "bracketSameLine"),
        (
            "prettier.vueIndentScriptAndStyle",
            "vueIndentScriptAndStyle",
        ),
        ("prettier.singleAttributePerLine", "singleAttributePerLine"),
    ] {
        if let Some(value) = settings[setting].as_bool() {
            config.insert(option.into(), value.into());
        }
    }
    for (setting, option, allowed) in [
        (
            "prettier.endOfLine",
            "endOfLine",
            &["lf", "crlf", "cr", "auto"][..],
        ),
        (
            "prettier.quoteProps",
            "quoteProps",
            &["as-needed", "consistent", "preserve"][..],
        ),
        (
            "prettier.trailingComma",
            "trailingComma",
            &["all", "es5", "none"][..],
        ),
        (
            "prettier.arrowParens",
            "arrowParens",
            &["always", "avoid"][..],
        ),
        (
            "prettier.proseWrap",
            "proseWrap",
            &["always", "never", "preserve"][..],
        ),
        (
            "prettier.htmlWhitespaceSensitivity",
            "htmlWhitespaceSensitivity",
            &["css", "strict", "ignore"][..],
        ),
    ] {
        if let Some(value) = settings[setting]
            .as_str()
            .filter(|value| allowed.contains(value))
        {
            config.insert(option.into(), value.into());
        }
    }
    serde_json::Value::Object(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn process_paths_remove_windows_verbatim_prefixes() {
        for (input, expected) in [
            (
                r"\\?\D:\project with spaces\格式化\prettier.cjs",
                r"D:\project with spaces\格式化\prettier.cjs",
            ),
            (
                r"\\?\UNC\server\share\prettier.cjs",
                r"\\server\share\prettier.cjs",
            ),
            (r"D:\project\prettier.cjs", r"D:\project\prettier.cjs"),
            (
                r"\\server\share\prettier.cjs",
                r"\\server\share\prettier.cjs",
            ),
            ("--stdio", "--stdio"),
        ] {
            assert_eq!(process_path(Path::new(input)), PathBuf::from(expected));
        }
    }

    #[test]
    fn prettier_fallback_config_omits_null_editorconfig_fields_and_filters_invalid_values() {
        let defaults = crate::configuration::defaults();
        let fallback = prettier_fallback_config(&defaults);
        assert!(fallback.get("printWidth").is_none());
        assert!(fallback.get("tabWidth").is_none());
        assert!(fallback.get("useTabs").is_none());
        assert!(fallback.get("endOfLine").is_none());
        assert_eq!(fallback["semi"], true);
        assert_eq!(fallback["singleQuote"], false);
        assert_eq!(fallback["trailingComma"], "all");
        assert_eq!(fallback["vueIndentScriptAndStyle"], false);

        let custom = serde_json::json!({
            "prettier.printWidth": 100,
            "prettier.tabWidth": 4,
            "prettier.useTabs": true,
            "prettier.endOfLine": "lf",
            "prettier.semi": false,
            "prettier.singleQuote": true,
            "prettier.vueIndentScriptAndStyle": true,
            "prettier.singleAttributePerLine": true,
            "prettier.trailingComma": "es5",
            "prettier.arrowParens": "avoid",
        });
        let config = prettier_fallback_config(&custom);
        assert_eq!(config["printWidth"], 100);
        assert_eq!(config["tabWidth"], 4);
        assert_eq!(config["useTabs"], true);
        assert_eq!(config["endOfLine"], "lf");
        assert_eq!(config["semi"], false);
        assert_eq!(config["singleQuote"], true);
        assert_eq!(config["vueIndentScriptAndStyle"], true);
        assert_eq!(config["singleAttributePerLine"], true);
        assert_eq!(config["trailingComma"], "es5");
        assert_eq!(config["arrowParens"], "avoid");

        let invalid = serde_json::json!({
            "prettier.printWidth": 0,
            "prettier.tabWidth": 99,
            "prettier.endOfLine": "invalid",
            "prettier.semi": "false",
            "prettier.trailingComma": "unknown",
        });
        assert_eq!(prettier_fallback_config(&invalid), serde_json::json!({}));
    }
}
