//! Prerequisite checks: hardware virtualization, Windows Hypervisor Platform
//! (WHPX), RAM, CPU cores, free disk and Windows build.
//!
//! One PowerShell probe gathers raw facts as JSON ([`probe_command`]); the
//! rules that turn them into a report ([`evaluate`]) are pure and tested.

use serde::{Deserialize, Serialize};
use std::process::Command;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Raw facts reported by the probe script. Every field is optional because WMI
/// can leave any of them empty.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Probe {
    pub cpu_name: Option<String>,
    pub logical_cores: Option<u32>,
    /// `Win32_Processor.VirtualizationFirmwareEnabled`. Reads `false` while a
    /// hypervisor (Hyper-V, WSL2) is already running, so check
    /// `hypervisor_present` first.
    pub vt_firmware: Option<bool>,
    pub hypervisor_present: Option<bool>,
    /// `Win32_OptionalFeature.InstallState` of `HypervisorPlatform`:
    /// 1 enabled, 2 disabled, 3 absent, 4 unknown.
    pub whpx_state: Option<u32>,
    pub total_mem_bytes: Option<u64>,
    pub free_disk_bytes: Option<u64>,
    pub os_build: Option<String>,
    pub os_caption: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

/// A fix the UI can offer as a button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FixAction {
    EnableWhpx,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub id: &'static str,
    pub title: &'static str,
    pub status: Status,
    pub detail: String,
    /// What the user can do about a warning or failure.
    pub hint: Option<String>,
    pub fix: Option<FixAction>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub checks: Vec<Check>,
    /// False when any check failed: emulators will not start.
    pub ready: bool,
    pub cpu_name: Option<String>,
    pub os_caption: Option<String>,
}

/// PowerShell script that prints the [`Probe`] as one line of JSON.
/// `drive` is the drive holding DroidDeck's data (for the free-space check).
pub fn probe_script(drive: char) -> String {
    let drive = drive.to_ascii_uppercase();
    format!(
        r#"$ErrorActionPreference='SilentlyContinue'
$cpu=Get-CimInstance Win32_Processor|Select-Object -First 1
$cs=Get-CimInstance Win32_ComputerSystem
$os=Get-CimInstance Win32_OperatingSystem
$whpx=Get-CimInstance Win32_OptionalFeature -Filter "Name='HypervisorPlatform'"
$disk=Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='{drive}:'"
[pscustomobject]@{{
cpuName=$cpu.Name
logicalCores=$cs.NumberOfLogicalProcessors
vtFirmware=$cpu.VirtualizationFirmwareEnabled
hypervisorPresent=$cs.HypervisorPresent
whpxState=$whpx.InstallState
totalMemBytes=$cs.TotalPhysicalMemory
freeDiskBytes=$disk.FreeSpace
osBuild=$os.BuildNumber
osCaption=$os.Caption
}}|ConvertTo-Json -Compress"#
    )
}

/// `(program, args)` that runs the probe without loading the user's profile.
pub fn probe_command(drive: char) -> (String, Vec<String>) {
    (
        "powershell.exe".into(),
        vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-Command".into(),
            probe_script(drive),
        ],
    )
}

/// `(program, args)` that asks Windows (through a UAC prompt) to enable the
/// Windows Hypervisor Platform feature. A restart is needed afterwards.
pub fn enable_whpx_command() -> (String, Vec<String>) {
    (
        "powershell.exe".into(),
        vec![
            "-NoProfile".into(),
            "-Command".into(),
            "Start-Process powershell.exe -Verb RunAs -Wait -ArgumentList '-NoProfile','-Command','Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All -NoRestart; Read-Host ''Done. Restart Windows to finish. Press Enter to close'''".into(),
        ],
    )
}

pub fn parse_probe(json: &str) -> Result<Probe, serde_json::Error> {
    serde_json::from_str(json.trim())
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GIB)
}

/// Turn raw facts into a report. Pure: no I/O.
pub fn evaluate(p: &Probe) -> Report {
    let mut checks = Vec::new();

    // Hardware virtualization (VT-x / AMD-V).
    checks.push(match (p.hypervisor_present, p.vt_firmware) {
        (Some(true), _) => Check {
            id: "virtualization",
            title: "Hardware virtualization",
            status: Status::Ok,
            detail: "Enabled (a Windows hypervisor is running).".into(),
            hint: None,
            fix: None,
        },
        (_, Some(true)) => Check {
            id: "virtualization",
            title: "Hardware virtualization",
            status: Status::Ok,
            detail: "Enabled in firmware.".into(),
            hint: None,
            fix: None,
        },
        (_, Some(false)) => Check {
            id: "virtualization",
            title: "Hardware virtualization",
            status: Status::Fail,
            detail: "VT-x / AMD-V is turned off in the BIOS/UEFI.".into(),
            hint: Some(
                "Restart into BIOS/UEFI setup and enable Intel VT-x (Virtualization Technology) or AMD SVM, then boot Windows again."
                    .into(),
            ),
            fix: None,
        },
        _ => Check {
            id: "virtualization",
            title: "Hardware virtualization",
            status: Status::Warn,
            detail: "Could not tell whether virtualization is enabled.".into(),
            hint: Some("Check Task Manager > Performance > CPU > Virtualization.".into()),
            fix: None,
        },
    });

    // Windows Hypervisor Platform: the accelerator both engines use.
    let whpx_hint = "Turn on \"Windows Hypervisor Platform\" in Windows Features (optionalfeatures.exe), then restart Windows.";
    checks.push(match p.whpx_state {
        Some(1) => Check {
            id: "whpx",
            title: "Windows Hypervisor Platform",
            status: Status::Ok,
            detail: "Enabled.".into(),
            hint: None,
            fix: None,
        },
        Some(2) | Some(3) => Check {
            id: "whpx",
            title: "Windows Hypervisor Platform",
            status: Status::Fail,
            detail: "Not enabled. Emulators need it for acceleration.".into(),
            hint: Some(whpx_hint.into()),
            fix: Some(FixAction::EnableWhpx),
        },
        _ => Check {
            id: "whpx",
            title: "Windows Hypervisor Platform",
            status: Status::Warn,
            detail: "Could not read the feature state.".into(),
            hint: Some(whpx_hint.into()),
            fix: Some(FixAction::EnableWhpx),
        },
    });

    // RAM: each phone wants 2–4 GB on top of Windows.
    checks.push(match p.total_mem_bytes {
        Some(b) if (b as f64) < 4.0 * GIB => Check {
            id: "ram",
            title: "Memory",
            status: Status::Fail,
            detail: format!("{} installed.", gib(b)),
            hint: Some("At least 4 GB is needed to run one instance.".into()),
            fix: None,
        },
        Some(b) if (b as f64) < 7.5 * GIB => Check {
            id: "ram",
            title: "Memory",
            status: Status::Warn,
            detail: format!("{} installed.", gib(b)),
            hint: Some("Enough for one instance. 16 GB or more is better for several.".into()),
            fix: None,
        },
        Some(b) => Check {
            id: "ram",
            title: "Memory",
            status: Status::Ok,
            detail: format!("{} installed (about {} instances at 2 GB each).", gib(b), suggested_instances(b)),
            hint: None,
            fix: None,
        },
        None => unknown("ram", "Memory"),
    });

    // CPU cores.
    checks.push(match p.logical_cores {
        Some(n) if n < 4 => Check {
            id: "cpu",
            title: "CPU cores",
            status: Status::Warn,
            detail: format!("{n} logical cores."),
            hint: Some("Instances will be slow; give each one 2 cores at most.".into()),
            fix: None,
        },
        Some(n) => Check {
            id: "cpu",
            title: "CPU cores",
            status: Status::Ok,
            detail: format!("{n} logical cores."),
            hint: None,
            fix: None,
        },
        None => unknown("cpu", "CPU cores"),
    });

    // Free disk on the data drive: SDK (~3 GB) + one image (~2 GB) + userdata.
    checks.push(match p.free_disk_bytes {
        Some(b) if (b as f64) < 8.0 * GIB => Check {
            id: "disk",
            title: "Free disk space",
            status: Status::Fail,
            detail: format!("{} free.", gib(b)),
            hint: Some("Free at least 8 GB: the SDK and one system image need about 6 GB.".into()),
            fix: None,
        },
        Some(b) if (b as f64) < 20.0 * GIB => Check {
            id: "disk",
            title: "Free disk space",
            status: Status::Warn,
            detail: format!("{} free.", gib(b)),
            hint: Some("Each instance needs a few GB more. 20 GB or more is recommended.".into()),
            fix: None,
        },
        Some(b) => Check {
            id: "disk",
            title: "Free disk space",
            status: Status::Ok,
            detail: format!("{} free.", gib(b)),
            hint: None,
            fix: None,
        },
        None => unknown("disk", "Free disk space"),
    });

    // WHPX for the Android Emulator needs Windows 10 1803 (build 17134) or newer.
    let build: Option<u32> = p.os_build.as_deref().and_then(|b| b.trim().parse().ok());
    checks.push(match build {
        Some(b) if b < 17134 => Check {
            id: "windows",
            title: "Windows version",
            status: Status::Fail,
            detail: format!("Build {b}."),
            hint: Some("Update to Windows 10 version 1803 or newer.".into()),
            fix: None,
        },
        Some(b) => Check {
            id: "windows",
            title: "Windows version",
            status: Status::Ok,
            detail: format!("Build {b}."),
            hint: None,
            fix: None,
        },
        None => unknown("windows", "Windows version"),
    });

    let ready = checks.iter().all(|c| c.status != Status::Fail);
    Report {
        checks,
        ready,
        cpu_name: p.cpu_name.as_ref().map(|s| s.trim().to_string()),
        os_caption: p.os_caption.clone(),
    }
}

fn unknown(id: &'static str, title: &'static str) -> Check {
    Check {
        id,
        title,
        status: Status::Warn,
        detail: "Could not be read.".into(),
        hint: None,
        fix: None,
    }
}

/// Rough number of 2 GB instances that fit, leaving 4 GB for Windows.
pub fn suggested_instances(total_mem_bytes: u64) -> u32 {
    let free = total_mem_bytes as f64 / GIB - 4.0;
    if free <= 0.0 {
        0
    } else {
        (free / 2.0).floor() as u32
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("could not run PowerShell: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("probe failed: {0}")]
    Failed(String),
    #[error("could not read probe output: {0}")]
    Parse(#[from] serde_json::Error),
}

/// Run the probe (Windows only) and evaluate it.
pub fn run(drive: char) -> Result<Report, ProbeError> {
    let (prog, args) = probe_command(drive);
    let mut cmd = Command::new(prog);
    cmd.args(args);
    hide_console(&mut cmd);
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(ProbeError::Failed(String::from_utf8_lossy(&out.stderr).into_owned()));
    }
    let probe = parse_probe(&String::from_utf8_lossy(&out.stdout))?;
    Ok(evaluate(&probe))
}

/// Keep child processes from flashing a console window.
pub fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Probe {
        Probe {
            cpu_name: Some("AMD Ryzen 9 7950X ".into()),
            logical_cores: Some(32),
            vt_firmware: Some(false),
            hypervisor_present: Some(true),
            whpx_state: Some(1),
            total_mem_bytes: Some(64 * 1024 * 1024 * 1024),
            free_disk_bytes: Some(500 * 1024 * 1024 * 1024),
            os_build: Some("26200".into()),
            os_caption: Some("Microsoft Windows 11 Pro".into()),
        }
    }

    fn check<'a>(r: &'a Report, id: &str) -> &'a Check {
        r.checks.iter().find(|c| c.id == id).unwrap()
    }

    #[test]
    fn parses_powershell_json() {
        let json = r#"{"cpuName":"Intel(R) Core(TM) i7","logicalCores":8,"vtFirmware":true,"hypervisorPresent":false,"whpxState":2,"totalMemBytes":17179869184,"freeDiskBytes":null,"osBuild":"19045","osCaption":"Microsoft Windows 10 Home"}"#;
        let p = parse_probe(json).unwrap();
        assert_eq!(p.logical_cores, Some(8));
        assert_eq!(p.whpx_state, Some(2));
        assert_eq!(p.free_disk_bytes, None);
        assert_eq!(p.os_build.as_deref(), Some("19045"));
    }

    #[test]
    fn healthy_machine_is_ready() {
        let r = evaluate(&good());
        assert!(r.ready);
        assert!(r.checks.iter().all(|c| c.status == Status::Ok), "{:?}", r.checks);
        assert_eq!(r.cpu_name.as_deref(), Some("AMD Ryzen 9 7950X"));
    }

    #[test]
    fn running_hypervisor_overrides_firmware_flag() {
        // With Hyper-V on, Win32_Processor reports VT as disabled.
        let r = evaluate(&good());
        assert_eq!(check(&r, "virtualization").status, Status::Ok);
    }

    #[test]
    fn vt_off_in_bios_fails() {
        let p = Probe { hypervisor_present: Some(false), vt_firmware: Some(false), ..good() };
        let r = evaluate(&p);
        assert_eq!(check(&r, "virtualization").status, Status::Fail);
        assert!(!r.ready);
    }

    #[test]
    fn whpx_disabled_offers_fix() {
        let p = Probe { whpx_state: Some(2), ..good() };
        let r = evaluate(&p);
        let c = check(&r, "whpx");
        assert_eq!(c.status, Status::Fail);
        assert_eq!(c.fix, Some(FixAction::EnableWhpx));
        assert!(!r.ready);
    }

    #[test]
    fn unknown_values_warn_but_do_not_block() {
        let r = evaluate(&Probe::default());
        assert!(r.ready);
        assert!(r.checks.iter().all(|c| c.status == Status::Warn));
    }

    #[test]
    fn ram_thresholds() {
        let g = 1024 * 1024 * 1024u64;
        let st = |b| check(&evaluate(&Probe { total_mem_bytes: Some(b), ..good() }), "ram").status;
        assert_eq!(st(3 * g), Status::Fail);
        assert_eq!(st(6 * g), Status::Warn);
        assert_eq!(st(8 * g - 1), Status::Ok); // 8 GB machines report slightly under 8 GiB
        assert_eq!(suggested_instances(16 * g), 6);
        assert_eq!(suggested_instances(2 * g), 0);
    }

    #[test]
    fn disk_and_build_thresholds() {
        let g = 1024 * 1024 * 1024u64;
        let r = evaluate(&Probe { free_disk_bytes: Some(5 * g), os_build: Some("16299".into()), ..good() });
        assert_eq!(check(&r, "disk").status, Status::Fail);
        assert_eq!(check(&r, "windows").status, Status::Fail);
        let r = evaluate(&Probe { free_disk_bytes: Some(15 * g), ..good() });
        assert_eq!(check(&r, "disk").status, Status::Warn);
    }

    #[test]
    fn probe_script_uses_drive() {
        let s = probe_script('d');
        assert!(s.contains("DeviceID='D:'"));
        assert!(s.contains("HypervisorPlatform"));
        let (prog, args) = probe_command('C');
        assert_eq!(prog, "powershell.exe");
        assert!(args.contains(&"-NoProfile".to_string()));
        assert_eq!(args.last().unwrap(), &probe_script('C'));
    }

    #[test]
    fn report_serializes_for_ui() {
        let v = serde_json::to_value(evaluate(&Probe { whpx_state: Some(2), ..good() })).unwrap();
        assert_eq!(v["ready"], false);
        assert_eq!(v["checks"][1]["status"], "fail");
        assert_eq!(v["checks"][1]["fix"], "enableWhpx");
    }
}
