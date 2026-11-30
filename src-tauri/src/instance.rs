use crate::sync::MutexExt;
use litecode_cli::{
    args::{Action, FileTarget, LaunchRequest, MAX_PATH_BYTES, WindowMode, parse_args},
    protocol::{
        ACK, MAGIC_NEW_WINDOW, MAGIC_OPEN_V1, MAGIC_V2, MAX_FRAME_BYTES, decode_path,
        decode_v2_payload, encode_request, pipe_name,
    },
};
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{
    Manager, RunEvent,
    plugin::{Builder, TauriPlugin},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
};

const TIMEOUT: Duration = Duration::from_secs(10);

fn arguments(args: impl IntoIterator<Item = OsString>) -> std::io::Result<Action> {
    parse_args(args, WindowMode::NewWindow).map_err(|error| std::io::Error::other(error.0))
}

async fn write_request(
    writer: &mut (impl AsyncWrite + Unpin),
    request: &LaunchRequest,
) -> std::io::Result<()> {
    let frame = encode_request(request)?;
    writer.write_all(&frame).await
}

async fn read_request(reader: &mut (impl AsyncRead + Unpin)) -> std::io::Result<LaunchRequest> {
    let mut header = [0; 4];
    reader.read_exact(&mut header).await?;
    if &header == MAGIC_V2 {
        let length = reader.read_u32_le().await? as usize;
        if length == 0 || length > MAX_FRAME_BYTES {
            return Err(std::io::Error::other("Invalid open request length"));
        }
        let mut payload = vec![0; length];
        reader.read_exact(&mut payload).await?;
        return decode_v2_payload(&payload);
    }
    if &header == MAGIC_NEW_WINDOW {
        return Ok(LaunchRequest::empty(WindowMode::NewWindow));
    }
    if &header != MAGIC_OPEN_V1 {
        return Err(std::io::Error::other("Invalid open request"));
    }
    let length = reader.read_u32_le().await? as usize;
    if length == 0 || length > MAX_PATH_BYTES || !length.is_multiple_of(2) {
        return Err(std::io::Error::other("Invalid open request length"));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    let path = decode_path(&bytes)?;
    Ok(LaunchRequest {
        window_mode: WindowMode::NewWindow,
        targets: vec![FileTarget {
            path,
            line: None,
            column: None,
        }],
    })
}

pub struct Instance {
    pub data_dir: PathBuf,
    initial_request: Mutex<Option<LaunchRequest>>,
    ready: AtomicBool,
    pending: Mutex<VecDeque<LaunchRequest>>,
    draining: AtomicBool,
}

impl Instance {
    fn new(data_dir: PathBuf, request: LaunchRequest) -> Self {
        Self {
            data_dir,
            initial_request: Mutex::new(request.has_explicit_targets().then_some(request)),
            ready: AtomicBool::new(false),
            pending: Mutex::new(VecDeque::new()),
            draining: AtomicBool::new(false),
        }
    }

    // The first request is handled during setup, before any default or recovery window exists.
    pub fn take_initial_request(&self) -> Option<LaunchRequest> {
        self.initial_request.lock_recover().take()
    }
}

fn bind(name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
    ServerOptions::new()
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .create(name)
}

// The listening pipe is also the instance lock. Never drop the last handle while
// this process can still write sessions, including between client connections.
async fn claim(name: &str, request: &LaunchRequest) -> std::io::Result<Option<NamedPipeServer>> {
    match bind(name, true) {
        Ok(server) => return Ok(Some(server)),
        Err(error) if error.raw_os_error() == Some(5) => (),
        Err(error) => return Err(error),
    }
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    loop {
        match ClientOptions::new().open(name) {
            Ok(mut client) => {
                use std::os::windows::io::AsRawHandle;
                use windows::Win32::{
                    Foundation::HANDLE, System::Pipes::GetNamedPipeServerProcessId,
                    UI::WindowsAndMessaging::AllowSetForegroundWindow,
                };
                let mut pid = 0;
                unsafe {
                    if GetNamedPipeServerProcessId(HANDLE(client.as_raw_handle()), &mut pid).is_ok()
                    {
                        let _ = AllowSetForegroundWindow(pid);
                    }
                }
                let response = tokio::time::timeout_at(deadline, async {
                    write_request(&mut client, request).await?;
                    let mut response = [0; 4];
                    client.read_exact(&mut response).await?;
                    if &response != ACK {
                        return Err(std::io::Error::other(
                            "The running instance did not accept the open request",
                        ));
                    }
                    Ok(None)
                })
                .await
                .map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "The running LiteCode instance did not respond within 10 seconds",
                    )
                })?;
                drop(client);
                match response {
                    Ok(none) => return Ok(none),
                    // The previous instance is exiting: it accepted the connection but closed
                    // the pipe before acknowledging. Wait for it to release the lock.
                    Err(error) if is_transient(&error) => {
                        if let Some(server) = wait_and_rebind(name, deadline, error).await? {
                            return Ok(Some(server));
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
            // NotFound: the last pipe handle was just released. 231: all instances are busy.
            Err(error) if is_transient(&error) || error.raw_os_error() == Some(231) => {
                if let Some(server) = wait_and_rebind(name, deadline, error).await? {
                    return Ok(Some(server));
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_transient(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::NotFound
            | ErrorKind::UnexpectedEof
            | ErrorKind::BrokenPipe
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
    ) || error.raw_os_error() == Some(232) // ERROR_NO_DATA: pipe is being closed
}

/// Tries to take over the lock; otherwise sleeps briefly so the caller can reconnect.
async fn wait_and_rebind(
    name: &str,
    deadline: tokio::time::Instant,
    error: std::io::Error,
) -> std::io::Result<Option<NamedPipeServer>> {
    if let Ok(server) = bind(name, true) {
        return Ok(Some(server));
    }
    if tokio::time::Instant::now() >= deadline {
        return Err(error);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok(None)
}

pub(crate) fn show_error(message: &str) {
    use windows::{
        Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
        core::PCWSTR,
    };
    let message: Vec<u16> = message
        .replace('\0', "")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let title: Vec<u16> = "LiteCode\0".encode_utf16().collect();
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(message.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn describe_request_error(request: &LaunchRequest, error: &crate::error::AppError) -> String {
    if request.targets.len() == 1 {
        format!(
            "Could not open {}: {}",
            request.targets[0].path.display(),
            error.message
        )
    } else if request.targets.is_empty() {
        format!("Could not open a new window: {}", error.message)
    } else {
        format!("Could not open requested paths: {}", error.message)
    }
}

fn drain(app: &tauri::AppHandle) {
    let instance = app.state::<Instance>();
    if !instance.ready.load(Ordering::Acquire) || instance.draining.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        loop {
            let request = {
                let instance = app.state::<Instance>();
                let mut pending = instance.pending.lock_recover();
                let Some(request) = pending.pop_front() else {
                    // Release while holding the queue lock so enqueue cannot miss a wakeup.
                    instance.draining.store(false, Ordering::Release);
                    return;
                };
                request
            };
            let result = crate::launch::execute(&app, request.clone())
                .map_err(|error| describe_request_error(&request, &error));
            if let Err(error) = result {
                crate::logging::error("instance_open_failed", None, "instance", &error);
                show_error(&error);
            }
        }
    });
}

async fn serve(app: tauri::AppHandle, name: String, mut server: NamedPipeServer) {
    loop {
        let connected = server.connect().await;
        let next = match bind(&name, false) {
            Ok(next) => next,
            Err(error) => {
                crate::logging::error(
                    "instance_listener_failed",
                    None,
                    "instance",
                    &error.to_string(),
                );
                app.exit(1);
                // Keep the lock until Tauri has finished exiting.
                std::future::pending::<()>().await;
                return;
            }
        };
        if connected.is_ok() {
            let _ = tokio::time::timeout(TIMEOUT, async {
                let request = read_request(&mut server).await?;
                let instance = app.state::<Instance>();
                {
                    let mut pending = instance.pending.lock_recover();
                    if pending.len() >= 128 {
                        return Err(std::io::Error::other("Too many pending open requests"));
                    }
                    pending.push_back(request);
                }
                drain(&app);
                server.write_all(ACK).await
            })
            .await;
        }
        server = next;
    }
}

pub fn init() -> TauriPlugin<tauri::Wry> {
    Builder::new("instance")
        .setup(|app, _| {
            let result = (|| -> std::result::Result<_, Box<dyn std::error::Error>> {
                let action = arguments(std::env::args_os().skip(1))?;
                let request = match action {
                    Action::Help => {
                        print!("{}", litecode_cli::help_text());
                        std::process::exit(0);
                    }
                    Action::Version => {
                        println!("{}", litecode_cli::VERSION);
                        std::process::exit(0);
                    }
                    Action::RegisterPath(dir) => {
                        litecode_cli::path_env::register_user_path(&dir)?;
                        std::process::exit(0);
                    }
                    Action::UnregisterPath(dir) => {
                        litecode_cli::path_env::unregister_user_path(&dir)?;
                        std::process::exit(0);
                    }
                    Action::Launch(request) => request,
                };
                let data_dir = crate::data_directory(app)?;
                std::fs::create_dir_all(&data_dir)?;
                let name = pipe_name(&data_dir)?;
                let server = tauri::async_runtime::block_on(claim(&name, &request))?;
                Ok((data_dir, name, server, request))
            })();
            match result {
                Ok((data_dir, name, Some(server), request)) => {
                    crate::logging::init(app, &data_dir);
                    app.manage(Instance::new(data_dir, request));
                    tauri::async_runtime::spawn(serve(app.clone(), name, server));
                }
                Ok((_, _, None, _)) => {
                    eprintln!("Forwarded the request to the running LiteCode instance.");
                    std::process::exit(0);
                }
                Err(error) => {
                    crate::logging::error(
                        "instance_start_failed",
                        None,
                        "instance",
                        &error.to_string(),
                    );
                    show_error(&format!(
                        "LiteCode could not start or forward the open request.\n\n{error}"
                    ));
                    std::process::exit(1);
                }
            }
            Ok(())
        })
        .on_event(|app, event| {
            let Some(instance) = app.try_state::<Instance>() else {
                return;
            };
            if let RunEvent::Ready = event {
                instance.ready.store(true, Ordering::Release);
                drain(app);
            }
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn temp_directory() -> tempfile::TempDir {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tmp");
        std::fs::create_dir_all(&root).unwrap();
        tempfile::tempdir_in(root).unwrap()
    }

    fn open_req(path: impl Into<PathBuf>, mode: WindowMode) -> LaunchRequest {
        LaunchRequest {
            window_mode: mode,
            targets: vec![FileTarget {
                path: path.into(),
                line: None,
                column: None,
            }],
        }
    }

    #[test]
    fn startup_open_is_consumed_once_without_replaying_or_removing_forwarded_requests() {
        let directory = temp_directory();
        let initial = open_req(r"C:\项目 with spaces\a.txt", WindowMode::NewWindow);
        let instance = Instance::new(directory.path().into(), initial.clone());
        assert!(instance.pending.lock_recover().is_empty());
        instance.pending.lock_recover().extend([
            open_req(r"C:\next folder", WindowMode::Auto),
            LaunchRequest::empty(WindowMode::NewWindow),
        ]);
        assert_eq!(instance.take_initial_request(), Some(initial));
        assert_eq!(instance.take_initial_request(), None);
        let mut pending = instance.pending.lock_recover();
        assert_eq!(
            pending.pop_front(),
            Some(open_req(r"C:\next folder", WindowMode::Auto))
        );
        assert_eq!(
            pending.pop_front(),
            Some(LaunchRequest::empty(WindowMode::NewWindow))
        );
        assert!(pending.is_empty());

        let normal = Instance::new(
            directory.path().into(),
            LaunchRequest::empty(WindowMode::NewWindow),
        );
        assert_eq!(normal.take_initial_request(), None);
        assert!(normal.pending.lock_recover().is_empty());
    }

    #[test]
    fn command_line_preserves_paths_and_rejects_invalid_arguments() {
        assert_eq!(
            arguments([]).unwrap(),
            Action::Launch(LaunchRequest::empty(WindowMode::NewWindow))
        );
        for path in [
            r"C:\项目 with spaces\a.txt",
            r"C:\.",
            r"\\server\share\项目\.",
            r"relative folder\中文.txt",
        ] {
            for args in [vec![path.into()], vec!["--open-path".into(), path.into()]] {
                let action = arguments(args).unwrap();
                assert_eq!(
                    action,
                    Action::Launch(open_req(
                        std::path::absolute(path).unwrap(),
                        WindowMode::NewWindow
                    ))
                );
            }
        }
        assert!(arguments(["".into()]).is_err());
        assert!(arguments(["--open-path".into()]).is_err());
        assert!(arguments(["--open-path".into(), "".into()]).is_err());
        assert!(arguments(["--open-path".into(), "C:\\one".into(), "C:\\two".into()]).is_err());
        assert!(arguments([format!("C:\\{}", "a".repeat(MAX_PATH_BYTES)).into()]).is_err());
        assert!(
            arguments([
                "--open-path".into(),
                format!("C:\\{}", "a".repeat(MAX_PATH_BYTES)).into()
            ])
            .is_err()
        );
    }

    #[tokio::test]
    async fn request_frames_preserve_order_and_windows_paths() {
        let requests = [
            LaunchRequest::empty(WindowMode::NewWindow),
            LaunchRequest {
                window_mode: WindowMode::Auto,
                targets: vec![FileTarget {
                    path: PathBuf::from(r"C:\项目 with spaces\a🙂.txt"),
                    line: Some(12),
                    column: Some(4),
                }],
            },
            open_req(r"C:\", WindowMode::ReuseWindow),
            open_req(r"\\server\share\项目", WindowMode::NewWindow),
        ];
        let mut bytes = Vec::new();
        for request in &requests {
            write_request(&mut bytes, request).await.unwrap();
        }
        let mut reader = bytes.as_slice();
        for request in requests {
            let decoded = read_request(&mut reader).await.unwrap();
            assert_eq!(decoded, request);
        }
        assert!(reader.is_empty());
    }

    #[tokio::test]
    async fn invalid_requests_are_rejected_before_unbounded_allocation() {
        for length in [0u32, 3, MAX_PATH_BYTES as u32 + 2, u32::MAX] {
            let mut bytes = MAGIC_OPEN_V1.to_vec();
            bytes.extend(length.to_le_bytes());
            assert!(read_request(&mut bytes.as_slice()).await.is_err());
        }
        for length in [0u32, MAX_FRAME_BYTES as u32 + 1, u32::MAX] {
            let mut bytes = MAGIC_V2.to_vec();
            bytes.extend(length.to_le_bytes());
            assert!(read_request(&mut bytes.as_slice()).await.is_err());
        }
        for path in ["relative.txt", "C:\\bad\0name"] {
            let mut bytes = Vec::new();
            write_request(&mut bytes, &open_req(path, WindowMode::Auto))
                .await
                .unwrap();
            assert!(read_request(&mut bytes.as_slice()).await.is_err());
        }
        assert!(read_request(&mut b"NOPE".as_slice()).await.is_err());
        let mut incomplete = MAGIC_V2.to_vec();
        incomplete.extend(8u32.to_le_bytes());
        incomplete.extend([1, 0]);
        assert!(read_request(&mut incomplete.as_slice()).await.is_err());
    }

    #[tokio::test]
    async fn single_instance_forwards_consecutive_open_requests_without_releasing_the_lock() {
        let directory = temp_directory();
        let name = pipe_name(directory.path()).unwrap();
        let mut server = claim(&name, &LaunchRequest::empty(WindowMode::NewWindow))
            .await
            .unwrap()
            .unwrap();
        for path in [
            r"C:\项目 with spaces\a.txt",
            r"C:\项目 with spaces",
            r"C:\项目 with spaces",
        ] {
            let req = open_req(path, WindowMode::Auto);
            let client = tokio::spawn({
                let name = name.clone();
                let req = req.clone();
                async move { claim(&name, &req).await.unwrap().is_none() }
            });
            server.connect().await.unwrap();
            let next = bind(&name, false).unwrap();
            assert_eq!(read_request(&mut server).await.unwrap(), req);
            server.write_all(ACK).await.unwrap();
            assert!(client.await.unwrap());
            server = next;
            assert!(bind(&name, true).is_err());
        }
    }

    #[tokio::test]
    async fn data_directories_are_independent_and_locks_release_without_a_lockfile() {
        let one = temp_directory();
        let two = temp_directory();
        let name = pipe_name(one.path()).unwrap();
        let empty = LaunchRequest::empty(WindowMode::NewWindow);
        let mut first = claim(&name, &empty).await.unwrap().unwrap();
        assert!(bind(&name, true).is_err());
        let independent = claim(&pipe_name(two.path()).unwrap(), &empty)
            .await
            .unwrap()
            .unwrap();
        let client = tokio::spawn({
            let name = name.clone();
            let empty = empty.clone();
            async move { claim(&name, &empty).await.unwrap().is_none() }
        });
        first.connect().await.unwrap();
        let next = bind(&name, false).unwrap();
        assert_eq!(read_request(&mut first).await.unwrap(), empty);
        first.write_all(ACK).await.unwrap();
        assert!(client.await.unwrap());
        drop(first);
        assert!(bind(&name, true).is_err());
        drop(next);
        assert!(claim(&name, &empty).await.unwrap().is_some());
        drop(independent);
    }
}
