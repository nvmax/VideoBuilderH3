//! The ComfyUI process on this computer: finding it, closing it and starting it again from its start file.
//! A silent or refusing ComfyUI is only called dead when its process is gone, because it also refuses connections while it starts.

use std::ffi::OsString;
use std::path::Path;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// The port ComfyUI listens on when its command line names none.
const DEFAULT_PORT: u16 = 8188;

/// One running ComfyUI process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComfyProcess {
    pub pid: u32,
    /// When it started, in seconds since the Unix epoch.
    pub started: u64,
}

/// The port of a ComfyUI address that is this computer, such as `http://127.0.0.1:8188`. `None` for another computer, whose processes cannot be seen.
pub fn local_port(base: &str) -> Option<u16> {
    let url = reqwest::Url::parse(base).ok()?;
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    let local = host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    local.then(|| url.port_or_known_default())?
}

/// Whether a process is a ComfyUI that serves `port`: a Python running ComfyUI's `main.py`, with that `--port` or the default one.
pub fn is_comfy_command(name: &str, command: &[String], folder: Option<&Path>, port: u16) -> bool {
    if !name.to_ascii_lowercase().starts_with("python") {
        return false;
    }
    let file_name = |arg: &str| arg.rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
    let Some(main) = command.iter().skip(1).find(|arg| file_name(arg) == "main.py") else { return false };
    let full = match folder {
        Some(folder) if !Path::new(main).is_absolute() => folder.join(main).display().to_string(),
        _ => main.clone(),
    };
    if !full.to_ascii_lowercase().contains("comfyui") && !command.iter().any(|arg| arg == "--windows-standalone-build") {
        return false;
    }
    let mut named = None;
    let mut args = command.iter();
    while let Some(arg) = args.next() {
        if arg == "--port" {
            named = args.next().and_then(|v| v.parse().ok());
        } else if let Some(value) = arg.strip_prefix("--port=") {
            named = value.parse().ok();
        }
    }
    named.unwrap_or(DEFAULT_PORT) == port
}

/// Every ComfyUI process on this computer that serves `port`. It reads the whole process list, so call it from a blocking thread.
pub fn find_processes(port: u16) -> Vec<ComfyProcess> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always).with_cwd(UpdateKind::Always));
    let text = |part: &OsString| part.to_string_lossy().into_owned();
    system
        .processes()
        .iter()
        .filter(|(_, p)| p.thread_kind().is_none())
        .filter(|(_, p)| is_comfy_command(&p.name().to_string_lossy(), &p.cmd().iter().map(text).collect::<Vec<_>>(), p.cwd(), port))
        .map(|(pid, p)| ComfyProcess { pid: pid.as_u32(), started: p.start_time() })
        .collect()
}

/// End one process at once. `false` when it is not there or this user may not end it.
pub fn close(pid: u32) -> bool {
    let mut system = System::new();
    let pid = Pid::from_u32(pid);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing());
    system.process(pid).is_some_and(|p| p.kill())
}

/// Run ComfyUI's start file (such as `run_nvidia_gpu.bat`) in a console window of its own, in the file's folder, the way a double click does. The window
/// and ComfyUI keep running when the app closes.
#[cfg(windows)]
pub fn start(file: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("{} is not a file in a folder.", file.display()));
    let folder = file.parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(invalid)?;
    // The outer cmd stays hidden. `start` opens the window ComfyUI runs in. The file is named in full because Windows can be set to not look for it in the
    // current folder, and the doubled quotes keep a path with spaces or brackets whole.
    let status = Command::new("cmd")
        .raw_arg(format!("/c start \"ComfyUI\" /D \"{}\" cmd /c \"\"{}\"\"", folder.display(), file.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!("Windows could not start {} ({status}).", file.display())));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn start(_file: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Starting ComfyUI from the app only works on Windows."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_a_local_address_has_a_port() {
        assert_eq!(local_port("http://127.0.0.1:8188"), Some(8188));
        assert_eq!(local_port("http://localhost:9000/"), Some(9000));
        assert_eq!(local_port("http://[::1]:8188"), Some(8188));
        assert_eq!(local_port("http://192.168.1.20:8188"), None);
        assert_eq!(local_port("not a url"), None);
    }

    #[test]
    fn a_comfyui_is_a_python_running_its_main_py_on_that_port() {
        let portable = command(&[".\\python_embeded\\python.exe", "-s", "ComfyUI\\main.py", "--windows-standalone-build", "--default-device", "0"]);
        assert!(is_comfy_command("python.exe", &portable, None, 8188));
        assert!(!is_comfy_command("python.exe", &portable, None, 8189), "another port is another ComfyUI");
        assert!(!is_comfy_command("cmd.exe", &portable, None, 8188));
        // `python main.py` started inside the ComfyUI folder, on its own port.
        let plain = command(&["python", "main.py", "--port=8200"]);
        assert!(is_comfy_command("python3.12", &plain, Some(Path::new("/home/me/ComfyUI")), 8200));
        assert!(!is_comfy_command("python3.12", &plain, Some(Path::new("/home/me/website")), 8200), "any other main.py");
        assert!(!is_comfy_command("python.exe", &command(&["python.exe", "server.py"]), Some(Path::new("C:\\ComfyUI")), 8188));
    }

    #[cfg(windows)]
    #[test]
    fn a_process_is_closed_at_once() {
        // A harmless process of the test's own that would run for half a minute.
        let mut child = std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        assert!(close(child.id()));
        assert!(!child.wait().unwrap().success());
        assert!(!close(child.id()), "it is gone");
    }

    /// Opens a console window for a moment, so it is run by hand. The start file's name and folder have spaces and brackets on purpose.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn a_start_file_runs_in_its_folder_in_a_console_of_its_own() {
        let folder = std::env::temp_dir().join(format!("h3 start (test) {}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("run me (now).bat");
        std::fs::write(&file, "@powershell -NoProfile -Command \"Set-Content ran.txt ([Console]::IsOutputRedirected)\"\r\n").unwrap();
        start(&file).unwrap();
        let ran = folder.join("ran.txt");
        let mut text = String::new();
        for _ in 0..200 {
            text = std::fs::read_to_string(&ran).unwrap_or_default();
            if !text.trim().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        // ComfyUI's output has to go to the window, not to wherever the app's output goes.
        assert_eq!(text.trim(), "False", "the file ran in its folder with a console for its output");
        std::thread::sleep(std::time::Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// Reads the real process list and closes nothing. Run it by hand with ComfyUI up: `cargo test -p h3-comfy -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn show_the_comfyui_processes_of_this_computer() {
        println!("{:?}", find_processes(DEFAULT_PORT));
    }
}
