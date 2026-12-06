//! Engines that run Android. Each one turns an [`InstanceConfig`] into files
//! on disk and commands; the [`crate::manager::Manager`] runs the commands.

pub mod google;

use crate::error::Result;
use crate::instances::InstanceConfig;
use crate::root::RootMethod;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineKind {
    /// Google Android Emulator (Engine A).
    #[default]
    Google,
    /// QEMU + BlissOS / Android-x86 (Engine B, M4).
    Qemu,
}

/// A process to start: program, arguments and extra environment. Plain data
/// so tests can check it without spawning anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub trait Engine: Send + Sync {
    fn kind(&self) -> EngineKind;

    /// Check that the engine's own pieces (binaries, image) are installed.
    fn check_ready(&self, cfg: &InstanceConfig) -> Result<()>;

    /// Write the engine's files for a new instance.
    fn create(&self, cfg: &InstanceConfig) -> Result<()>;

    /// Command that boots the instance with its console/adb on `port`.
    fn start_command(&self, cfg: &InstanceConfig, port: u16) -> CommandSpec;

    /// adb serial of an instance running on `port`.
    fn adb_serial(&self, port: u16) -> String;

    /// Remove the engine's files for an instance (the instance folder itself
    /// is removed by the registry).
    fn delete(&self, cfg: &InstanceConfig) -> Result<()>;

    /// Apply changed settings to a stopped instance. Changing the Android
    /// version erases the phone's data.
    fn update(&self, old: &InstanceConfig, new: &InstanceConfig) -> Result<()>;

    /// The instance folder was copied from another instance: make the copy
    /// its own (ids, names, pointers).
    fn finish_clone(&self, cfg: &InstanceConfig) -> Result<()>;

    /// Factory reset: erase apps and user data, keep the phone and its settings.
    fn wipe_data(&self, cfg: &InstanceConfig) -> Result<()>;

    fn root_method(&self, cfg: &InstanceConfig) -> RootMethod;
}

/// Files and folders a clone must not copy: run-time locks, the generated
/// hardware file that holds absolute paths, the quick-boot snapshots (they
/// point at the original's files) and logs.
pub fn skip_when_cloning(name: &str) -> bool {
    name.ends_with(".lock")
        || name == "snapshots"
        || name.starts_with("hardware-qemu.ini")
        || name == "emulator.log"
        || name == "config.json"
}

/// Console ports adb scans on its own: 5554, 5556 … 5584 (16 instances).
pub const FIRST_PORT: u16 = 5554;
pub const LAST_PORT: u16 = 5584;

/// Lowest console port that is not taken by a running instance and whose
/// console and adb ports (`p`, `p + 1`) are free on this machine.
pub fn pick_port(used: &[u16], is_free: impl Fn(u16) -> bool) -> Option<u16> {
    (FIRST_PORT..=LAST_PORT)
        .step_by(2)
        .find(|p| !used.contains(p) && is_free(*p) && is_free(p + 1))
}

/// True when nothing listens on `127.0.0.1:port`.
pub fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_are_unique_and_even() {
        assert_eq!(pick_port(&[], |_| true), Some(5554));
        assert_eq!(pick_port(&[5554, 5556], |_| true), Some(5558));
        // Something else holds 5555 (adb port of the first slot).
        assert_eq!(pick_port(&[], |p| p != 5555), Some(5556));
        let all: Vec<u16> = (FIRST_PORT..=LAST_PORT).step_by(2).collect();
        assert_eq!(all.len(), 16);
        assert_eq!(pick_port(&all, |_| true), None);
    }

    #[test]
    fn clone_skips_runtime_files() {
        for n in ["multiinstance.lock", "hardware-qemu.ini", "hardware-qemu.ini.lock", "snapshots", "emulator.log", "config.json"] {
            assert!(skip_when_cloning(n), "{n}");
        }
        for n in ["userdata-qemu.img", "config.ini", "root", "avd", "cache.img.qcow2"] {
            assert!(!skip_when_cloning(n), "{n}");
        }
    }

    #[test]
    fn engine_kind_serializes_lowercase() {
        assert_eq!(serde_json::to_string(&EngineKind::Qemu).unwrap(), "\"qemu\"");
    }
}
