use std::{
    env,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

#[cfg(target_os = "windows")]
const PROCESS_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
const RETRY_DELAY: Duration = Duration::from_millis(250);
const RENAME_ATTEMPTS: usize = 20;

fn main() {
    if let Err(error) = run() {
        log(&error);
        eprintln!("update helper failed: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err("expected: <old-pid> <current-exe> <staged-exe>".to_string());
    }
    let old_pid = args[0]
        .to_string_lossy()
        .parse::<u32>()
        .map_err(|_| "old pid is not a valid integer".to_string())?;
    let current_exe = PathBuf::from(&args[1]);
    let staged_exe = PathBuf::from(&args[2]);
    log(&format!(
        "waiting for pid {old_pid}; current={}; staged={}",
        current_exe.display(),
        staged_exe.display()
    ));
    wait_for_process_exit(old_pid)?;
    let backup = match replace_executable(&current_exe, &staged_exe) {
        Ok(backup) => backup,
        Err(error) => {
            // The old process has already exited at this point. If replacement
            // failed before or during rollback, give the user a running old
            // application rather than leaving only a helper error behind.
            if current_exe.exists() {
                if let Err(start_error) = start_application(&current_exe) {
                    return Err(format!(
                        "{error}; could not restart previous application: {start_error}"
                    ));
                }
                log("previous application restarted after failed update");
            }
            return Err(error);
        }
    };
    log(&format!(
        "installed new executable; backup={}",
        backup.display()
    ));
    start_application(&current_exe)
        .map_err(|error| format!("could not start updated application: {error}"))?;
    log("updated application started");
    Ok(())
}

fn start_application(path: &Path) -> Result<(), String> {
    Command::new(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn log(message: &str) {
    // The helper is launched with null stdio so it can outlive the application.
    // Keep a small local log beside the executable for diagnostics instead.
    if let Some(parent) = env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        let path = parent.join("update_helper.log");
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{message}");
        }
    }
}

fn replace_executable(current: &Path, staged: &Path) -> Result<PathBuf, String> {
    let file_name = current
        .file_name()
        .ok_or_else(|| "current executable has no file name".to_string())?
        .to_string_lossy();
    let backup = current.with_file_name(format!("{file_name}.backup"));
    if backup.exists() {
        remove_with_retry(&backup)?;
    }
    rename_with_retry(current, &backup)?;
    if let Err(error) = rename_with_retry(staged, current) {
        // Best-effort rollback. The backup is deliberately retained if this
        // also fails so the previous executable is not silently destroyed.
        let _ = rename_with_retry(&backup, current);
        return Err(format!("could not install staged executable: {error}"));
    }
    Ok(backup)
}

fn remove_with_retry(path: &Path) -> Result<(), String> {
    let mut last_error = None;
    for attempt in 0..RENAME_ATTEMPTS {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < RENAME_ATTEMPTS {
                    thread::sleep(RETRY_DELAY);
                }
            }
        }
    }
    Err(format!(
        "could not remove {}: {}",
        path.display(),
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

fn rename_with_retry(from: &Path, to: &Path) -> Result<(), String> {
    let mut last_error = None;
    for attempt in 0..RENAME_ATTEMPTS {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < RENAME_ATTEMPTS {
                    thread::sleep(RETRY_DELAY);
                }
            }
        }
    }
    Err(format!(
        "could not rename {} to {}: {}",
        from.display(),
        to.display(),
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

#[cfg(target_os = "windows")]
fn wait_for_process_exit(pid: u32) -> Result<(), String> {
    use std::ffi::c_void;

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT_MS: u32 = 0x0000_0102;
    const WAIT_FAILED: u32 = 0xffff_ffff;
    const ERROR_INVALID_PARAMETER: i32 = 87;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    // OpenProcess is deliberately limited to SYNCHRONIZE. The helper and the
    // application run as the same user, so access is expected; if the process
    // has already exited, ERROR_INVALID_PARAMETER is the normal race outcome.
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
            return Ok(());
        }
        return Err(format!("could not open old process {pid}: {error}"));
    }
    let timeout_ms = PROCESS_WAIT_TIMEOUT.as_millis().min(u32::MAX as u128) as u32;
    let result = unsafe { WaitForSingleObject(handle, timeout_ms) };
    unsafe {
        CloseHandle(handle);
    }
    match result {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT_MS => Err(format!("timed out waiting for old process {pid}")),
        WAIT_FAILED => Err(format!(
            "WaitForSingleObject failed for old process {pid}: {}",
            std::io::Error::last_os_error()
        )),
        other => Err(format!("unexpected wait result {other:#x} for pid {pid}")),
    }
}

#[cfg(not(target_os = "windows"))]
fn wait_for_process_exit(_pid: u32) -> Result<(), String> {
    // The updater itself is Windows-only. This stub keeps `cargo test` and
    // cross-platform UI development builds compiling without a Windows SDK.
    Ok(())
}
