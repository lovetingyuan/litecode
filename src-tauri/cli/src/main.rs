use litecode_cli::args::{Action, LaunchRequest, WindowMode, parse_args, to_forward_args};
use std::fs;
use std::process::{Command, ExitCode, Stdio};

fn main() -> ExitCode {
    let action = match parse_args(std::env::args_os().skip(1), WindowMode::Auto) {
        Ok(action) => action,
        Err(error) => {
            eprintln!("litecode: {error}");
            return ExitCode::FAILURE;
        }
    };

    match action {
        Action::Help => {
            print!("{}", litecode_cli::help_text());
            ExitCode::SUCCESS
        }
        Action::Version => {
            println!("{}", litecode_cli::VERSION);
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Action::RegisterPath(dir) => match litecode_cli::path_env::register_user_path(&dir) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("litecode: failed to register PATH: {error}");
                ExitCode::FAILURE
            }
        },
        #[cfg(windows)]
        Action::UnregisterPath(dir) => match litecode_cli::path_env::unregister_user_path(&dir) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("litecode: failed to unregister PATH: {error}");
                ExitCode::FAILURE
            }
        },
        Action::Launch(request) => match run_launch(request) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("litecode: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

fn validate_targets(request: &LaunchRequest) -> Result<(), String> {
    for target in &request.targets {
        let metadata = fs::metadata(&target.path)
            .map_err(|error| format!("cannot open '{}': {error}", target.path.display()))?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(format!(
                "'{}' is not a regular file or directory",
                target.path.display()
            ));
        }
        if metadata.is_dir() && target.line.is_some() {
            return Err(format!(
                "'{}' is a directory and cannot be opened at a line number",
                target.path.display()
            ));
        }
    }
    Ok(())
}

fn run_launch(request: LaunchRequest) -> Result<(), String> {
    validate_targets(&request)?;

    #[cfg(windows)]
    {
        if win_ipc::try_forward(&request)? {
            return Ok(());
        }
        let gui_exe = win_ipc::find_gui_executable()?;
        let forward_args = to_forward_args(&request);
        Command::new(&gui_exe)
            .args(&forward_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("failed to launch '{}': {error}", gui_exe.display()))?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let current = std::env::current_exe()
            .map_err(|error| format!("failed to locate executable: {error}"))?;
        let parent = current
            .parent()
            .and_then(|dir| dir.parent())
            .ok_or_else(|| "failed to locate LiteCode installation directory".to_string())?;
        let gui_exe = parent.join("litecode");
        let forward_args = to_forward_args(&request);
        Command::new(&gui_exe)
            .args(&forward_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("failed to launch '{}': {error}", gui_exe.display()))?;
        Ok(())
    }
}

#[cfg(windows)]
mod win_ipc {
    use litecode_cli::args::LaunchRequest;
    use litecode_cli::protocol::{ACK, encode_request, pipe_name};
    use std::fs::OpenOptions;
    use std::io::{self, Read, Write};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows::Win32::UI::Shell::{FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    const APP_IDENTIFIER: &str = "com.tingyuan.litecode";
    const FORWARD_TIMEOUT: Duration = Duration::from_secs(5);
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;

    fn install_dir() -> Result<PathBuf, String> {
        let exe = std::env::current_exe()
            .map_err(|error| format!("failed to locate current executable: {error}"))?;
        let bin_dir = exe
            .parent()
            .ok_or_else(|| "failed to determine CLI directory".to_string())?;
        // Standard layout is `<install_dir>\bin\litecode.exe`; fall back to `bin_dir` if invoked directly.
        let parent = bin_dir.parent().unwrap_or(bin_dir);
        if parent.join("litecode.exe").is_file() || parent.join("LiteCode.exe").is_file() {
            Ok(parent.to_path_buf())
        } else {
            Ok(bin_dir.to_path_buf())
        }
    }

    pub fn find_gui_executable() -> Result<PathBuf, String> {
        let dir = install_dir()?;
        for candidate in ["litecode.exe", "LiteCode.exe"] {
            let path = dir.join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
        Err(format!(
            "could not find LiteCode executable in '{}'",
            dir.display()
        ))
    }

    fn roaming_app_data() -> io::Result<PathBuf> {
        unsafe {
            let raw = SHGetKnownFolderPath(&FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, None)
                .map_err(io::Error::other)?;
            let text = raw.to_string().map_err(io::Error::other);
            CoTaskMemFree(Some(raw.0 as *const _));
            Ok(PathBuf::from(text?))
        }
    }

    fn data_directory(install: &Path) -> io::Result<PathBuf> {
        let portable = install.join("data");
        if portable.is_dir() {
            return Ok(portable);
        }
        let base = roaming_app_data()?.join(APP_IDENTIFIER);
        Ok(if cfg!(debug_assertions) {
            base.join("dev")
        } else {
            base
        })
    }

    /// Attempts to forward the launch request to an already running LiteCode instance.
    /// Returns `Ok(true)` if forwarded, `Ok(false)` if no instance is currently running.
    pub fn try_forward(request: &LaunchRequest) -> Result<bool, String> {
        let install = install_dir()?;
        let data_dir = match data_directory(&install) {
            Ok(dir) if dir.is_dir() => dir,
            _ => return Ok(false),
        };
        let name = match pipe_name(&data_dir) {
            Ok(name) => name,
            Err(_) => return Ok(false),
        };
        let frame = encode_request(request).map_err(|error| error.to_string())?;
        let deadline = Instant::now() + FORWARD_TIMEOUT;

        loop {
            match OpenOptions::new().read(true).write(true).open(&name) {
                Ok(mut pipe) => {
                    let mut pid = 0u32;
                    unsafe {
                        if GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid)
                            .is_ok()
                        {
                            let _ = AllowSetForegroundWindow(pid);
                        }
                    }
                    if pipe.write_all(&frame).is_err() {
                        // The running instance may be shutting down; fall back to cold launch.
                        return Ok(false);
                    }
                    let mut ack = [0u8; 4];
                    match pipe.read_exact(&mut ack) {
                        Ok(()) if &ack == ACK => return Ok(true),
                        Ok(()) => {
                            return Err(
                                "the running LiteCode instance rejected the open request".into()
                            );
                        }
                        Err(_) => return Ok(false),
                    }
                }
                Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {
                    return Ok(false);
                }
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    if Instant::now() >= deadline {
                        return Err(
                            "the running LiteCode instance did not respond in time".into()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return Ok(false),
            }
        }
    }
}
