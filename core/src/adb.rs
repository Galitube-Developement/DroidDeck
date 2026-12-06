//! adb helpers: argument builders and output parsers are pure; [`run`]
//! executes them with the SDK's own `adb.exe`.

use crate::prereq::hide_console;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Emulators started with `-port N` show up as `emulator-N`.
pub fn emulator_serial(console_port: u16) -> String {
    format!("emulator-{console_port}")
}

pub fn port_of_serial(serial: &str) -> Option<u16> {
    serial.strip_prefix("emulator-")?.parse().ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    /// `device`, `offline`, `unauthorized`, ...
    pub state: String,
}

/// Parse `adb devices` output.
pub fn parse_devices(out: &str) -> Vec<Device> {
    out.lines()
        .skip_while(|l| !l.starts_with("List of devices"))
        .skip(1)
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some(Device { serial: it.next()?.to_string(), state: it.next()?.to_string() })
        })
        .collect()
}

/// `adb -s <serial> emu avd name` prints the AVD name, then `OK`.
pub fn parse_avd_name(out: &str) -> Option<String> {
    out.lines().map(str::trim).find(|l| !l.is_empty() && *l != "OK").map(str::to_string)
}

pub fn args_devices() -> Vec<String> {
    vec!["devices".into()]
}

pub fn args_boot_completed(serial: &str) -> Vec<String> {
    ["-s", serial, "shell", "getprop", "sys.boot_completed"].map(String::from).to_vec()
}

pub fn args_avd_name(serial: &str) -> Vec<String> {
    ["-s", serial, "emu", "avd", "name"].map(String::from).to_vec()
}

pub fn args_emu_kill(serial: &str) -> Vec<String> {
    ["-s", serial, "emu", "kill"].map(String::from).to_vec()
}

fn with_serial(serial: &str, rest: &[&str]) -> Vec<String> {
    ["-s", serial].iter().chain(rest).map(|s| s.to_string()).collect()
}

pub fn args_push(serial: &str, local: &str, remote: &str) -> Vec<String> {
    with_serial(serial, &["push", local, remote])
}

pub fn args_pull(serial: &str, remote: &str, local: &str) -> Vec<String> {
    with_serial(serial, &["pull", remote, local])
}

pub fn args_shell(serial: &str, cmd: &[&str]) -> Vec<String> {
    let mut v = with_serial(serial, &["shell"]);
    v.extend(cmd.iter().map(|s| s.to_string()));
    v
}

/// Install or update an APK, keeping its data.
pub fn args_install(serial: &str, apk: &str) -> Vec<String> {
    with_serial(serial, &["install", "-r", apk])
}

/// Forward a local TCP port to a socket on the phone.
pub fn args_forward(serial: &str, local_port: u16, remote: &str) -> Vec<String> {
    with_serial(serial, &["forward", &format!("tcp:{local_port}"), remote])
}

pub fn args_forward_remove(serial: &str, local_port: u16) -> Vec<String> {
    with_serial(serial, &["forward", "--remove", &format!("tcp:{local_port}")])
}

pub fn args_root(serial: &str, on: bool) -> Vec<String> {
    with_serial(serial, &[if on { "root" } else { "unroot" }])
}

/// Run adb and return stdout. Gives up after `timeout` so a stuck device
/// never freezes the UI.
pub fn run(adb: &Path, args: &[String], timeout: Duration) -> std::io::Result<String> {
    run_inner(adb, args, timeout, false)
}

/// Like [`run`], with stderr appended (adb prints install and push errors there).
pub fn run_all(adb: &Path, args: &[String], timeout: Duration) -> std::io::Result<String> {
    run_inner(adb, args, timeout, true)
}

fn run_inner(adb: &Path, args: &[String], timeout: Duration, stderr: bool) -> std::io::Result<String> {
    use std::io::Read;
    use std::sync::mpsc;
    let mut cmd = Command::new(adb);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(if stderr { std::process::Stdio::piped() } else { std::process::Stdio::null() });
    hide_console(&mut cmd);
    let mut child = cmd.spawn()?;
    // Read both pipes on their own threads so a chatty command can't fill a
    // pipe and stall.
    let (tx, rx) = mpsc::channel::<(u8, String)>();
    let mut readers = 0;
    if let Some(mut o) = child.stdout.take() {
        let tx = tx.clone();
        readers += 1;
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = o.read_to_string(&mut s);
            let _ = tx.send((0, s));
        });
    }
    if let Some(mut e) = child.stderr.take() {
        let tx = tx.clone();
        readers += 1;
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            let _ = tx.send((1, s));
        });
    }
    drop(tx);
    let start = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "adb timed out"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (mut out, mut err) = (String::new(), String::new());
    for _ in 0..readers {
        // A pipe still held by a background adb server would never close.
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok((0, s)) => out = s,
            Ok((_, s)) => err = s,
            Err(_) => break,
        }
    }
    out.push_str(&err);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_list() {
        let out = "* daemon not running; starting now at tcp:5037\n* daemon started successfully\nList of devices attached\nemulator-5554\tdevice\nemulator-5556\toffline\n127.0.0.1:5555\tdevice\n\n";
        let d = parse_devices(out);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0], Device { serial: "emulator-5554".into(), state: "device".into() });
        assert_eq!(d[1].state, "offline");
        assert_eq!(port_of_serial(&d[1].serial), Some(5556));
        assert_eq!(port_of_serial(&d[2].serial), None);
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }

    #[test]
    fn parses_avd_name() {
        assert_eq!(parse_avd_name("Game_Phone_3f2a\r\nOK\r\n").as_deref(), Some("Game_Phone_3f2a"));
        assert_eq!(parse_avd_name("OK\n"), None);
    }

    #[test]
    fn builds_args() {
        assert_eq!(emulator_serial(5556), "emulator-5556");
        assert_eq!(args_emu_kill("emulator-5554"), ["-s", "emulator-5554", "emu", "kill"]);
        assert_eq!(args_boot_completed("x").last().unwrap(), "sys.boot_completed");
        assert_eq!(args_install("e", "C:/a b.apk"), ["-s", "e", "install", "-r", "C:/a b.apk"]);
        assert_eq!(args_shell("e", &["sh", "/x.sh"]), ["-s", "e", "shell", "sh", "/x.sh"]);
        assert_eq!(args_root("e", false), ["-s", "e", "unroot"]);
    }
}
