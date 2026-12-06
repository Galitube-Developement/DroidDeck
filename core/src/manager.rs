//! Runs instances: creates them, starts and stops emulator processes, and
//! works out each one's state from the process and from adb.

use crate::adb;
use crate::engine::{google::GoogleEngine, pick_port, port_is_free, Engine, EngineKind};
use crate::error::{Error, Result};
use crate::instances::{make_id, now_secs, random_suffix, InstanceConfig, NewInstance, Registry};
use crate::prereq::hide_console;
use crate::Paths;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ADB_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Stopped,
    /// Process launched, adb does not see the device yet.
    Starting,
    /// adb sees the device, Android is still booting.
    Booting,
    Running,
    Stopping,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceView {
    #[serde(flatten)]
    pub config: InstanceConfig,
    pub state: State,
    pub port: Option<u16>,
    /// adb serial while running, for Android Studio and other dev tools.
    pub serial: Option<String>,
}

struct Running {
    /// `None` when we found an emulator that was already running (e.g. after
    /// DroidDeck restarted).
    child: Option<Child>,
    port: u16,
    booted: bool,
    stopping: bool,
    since: Instant,
}

#[derive(Default)]
struct Live {
    running: HashMap<String, Running>,
    /// Emulator ports that belong to emulators DroidDeck did not create.
    foreign: HashSet<u16>,
    adb_started: bool,
}

pub struct Manager {
    pub paths: Paths,
    pub registry: Registry,
    google: GoogleEngine,
    live: Mutex<Live>,
}

/// How a device in `adb devices` relates to the instances we track.
/// Pure so it can be tested.
pub fn derive_state(tracked: bool, booted: bool, stopping: bool, adb_state: Option<&str>) -> State {
    match (tracked, stopping, booted, adb_state) {
        (false, ..) => State::Stopped,
        (true, true, ..) => State::Stopping,
        (true, false, true, _) => State::Running,
        (true, false, false, Some("device")) => State::Booting,
        _ => State::Starting,
    }
}

/// Start a process that keeps running when DroidDeck closes: its own process
/// group, no console, and outside any job object DroidDeck was started in
/// (a job that kills its members on close would take the phones with it).
fn spawn_detached(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let base = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        cmd.creation_flags(base | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            // The job forbids breakaway: start inside it instead.
            Err(e) if e.raw_os_error() == Some(5) => {
                cmd.creation_flags(base);
                cmd.spawn()
            }
            r => r,
        }
    }
    #[cfg(not(windows))]
    {
        cmd.spawn()
    }
}

impl Manager {
    pub fn new(paths: Paths) -> Self {
        Self {
            registry: Registry::new(paths.instances()),
            google: GoogleEngine::new(paths.clone()),
            paths,
            live: Mutex::new(Live::default()),
        }
    }

    fn engine(&self, kind: EngineKind) -> Result<&dyn Engine> {
        match kind {
            EngineKind::Google => Ok(&self.google),
            EngineKind::Qemu => Err(Error::Engine("The QEMU engine arrives in a later version.".into())),
        }
    }

    fn adb(&self) -> std::path::PathBuf {
        self.google.adb_exe()
    }

    /// Start the adb server with no pipes attached. If `adb devices` starts
    /// it instead, the server inherits our stdout pipe and reading the
    /// output never ends.
    fn ensure_adb_server(&self, live: &mut Live) {
        if live.adb_started || !self.adb().exists() {
            return;
        }
        let mut cmd = Command::new(self.adb());
        cmd.arg("start-server").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        hide_console(&mut cmd);
        if cmd.status().map(|s| s.success()).unwrap_or(false) {
            live.adb_started = true;
        }
    }

    pub fn create(&self, new: NewInstance) -> Result<InstanceConfig> {
        new.validate()?;
        let engine = self.engine(new.engine)?;
        let mut id = make_id(&new.name, &random_suffix());
        while self.registry.exists(&id) {
            id = make_id(&new.name, &random_suffix());
        }
        let cfg = InstanceConfig {
            id,
            name: new.name.trim().to_string(),
            engine: new.engine,
            image: new.image,
            cores: new.cores,
            ram_mb: new.ram_mb,
            width: new.width,
            height: new.height,
            dpi: new.dpi,
            root: false,
            created: now_secs(),
        };
        self.registry.save(&cfg)?;
        if let Err(e) = engine.create(&cfg) {
            let _ = self.registry.remove(&cfg.id);
            return Err(e);
        }
        Ok(cfg)
    }

    pub fn start(&self, id: &str) -> Result<u16> {
        let cfg = self.registry.get(id)?;
        let engine = self.engine(cfg.engine)?;
        engine.check_ready(&cfg)?;
        let mut live = self.live.lock().unwrap();
        if let Some(r) = live.running.get(id) {
            return Ok(r.port);
        }
        self.ensure_adb_server(&mut live);
        let used: Vec<u16> = live.running.values().map(|r| r.port).chain(live.foreign.iter().copied()).collect();
        let port = pick_port(&used, port_is_free)
            .ok_or_else(|| Error::Engine("All 16 emulator slots are in use. Stop a phone first.".into()))?;

        let spec = engine.start_command(&cfg, port);
        let log = std::fs::File::create(self.registry.dir(id).join("emulator.log"))?;
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        let child = spawn_detached(&mut cmd).map_err(|e| Error::Engine(format!("Could not start the emulator: {e}")))?;
        live.running.insert(
            id.to_string(),
            Running { child: Some(child), port, booted: false, stopping: false, since: Instant::now() },
        );
        Ok(port)
    }

    pub fn stop(&self, id: &str) -> Result<()> {
        let mut live = self.live.lock().unwrap();
        let Some(r) = live.running.get_mut(id) else { return Ok(()) };
        r.stopping = true;
        r.since = Instant::now();
        let serial = adb::emulator_serial(r.port);
        let asked = adb::run(&self.adb(), &adb::args_emu_kill(&serial), ADB_TIMEOUT).is_ok();
        if !asked {
            if let Some(c) = r.child.as_mut() {
                let _ = c.kill();
            }
        }
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let cfg = self.registry.get(id)?;
        if self.live.lock().unwrap().running.contains_key(id) {
            return Err(Error::Invalid(format!("Stop {} before deleting it.", cfg.name)));
        }
        self.engine(cfg.engine)?.delete(&cfg)?;
        self.registry.remove(id)
    }

    /// Every instance with its current state. Cheap enough to poll every
    /// couple of seconds: one `adb devices` plus a `getprop` per booting phone.
    pub fn list(&self) -> Vec<InstanceView> {
        let configs = self.registry.list();
        let mut live = self.live.lock().unwrap();

        // Processes that exited.
        live.running.retain(|_, r| match r.child.as_mut() {
            Some(c) => !matches!(c.try_wait(), Ok(Some(_))),
            None => true,
        });

        let devices: HashMap<u16, String> = if self.adb().exists() {
            self.ensure_adb_server(&mut live);
            adb::run(&self.adb(), &adb::args_devices(), ADB_TIMEOUT)
                .map(|out| adb::parse_devices(&out))
                .unwrap_or_default()
                .into_iter()
                .filter_map(|d| Some((adb::port_of_serial(&d.serial)?, d.state)))
                .collect()
        } else {
            HashMap::new()
        };

        // Adopted emulators (no child) that disappeared from adb have stopped.
        // Give a fresh stop a moment so it doesn't flicker.
        live.running.retain(|_, r| r.child.is_some() || devices.contains_key(&r.port));

        // Emulators that are running but not tracked: ours if the AVD name matches.
        let tracked_ports: HashSet<u16> = live.running.values().map(|r| r.port).collect();
        let known: HashSet<&str> = configs.iter().map(|c| c.id.as_str()).collect();
        for (&port, state) in &devices {
            if tracked_ports.contains(&port) || live.foreign.contains(&port) || state != "device" {
                continue;
            }
            let name = adb::run(&self.adb(), &adb::args_avd_name(&adb::emulator_serial(port)), ADB_TIMEOUT)
                .ok()
                .and_then(|o| adb::parse_avd_name(&o));
            match name {
                Some(n) if known.contains(n.as_str()) => {
                    live.running.insert(
                        n,
                        Running { child: None, port, booted: false, stopping: false, since: Instant::now() },
                    );
                }
                Some(_) => {
                    live.foreign.insert(port);
                }
                None => {}
            }
        }
        live.foreign.retain(|p| devices.contains_key(p));

        // Boot progress.
        for r in live.running.values_mut() {
            if r.booted || r.stopping || devices.get(&r.port).map(String::as_str) != Some("device") {
                continue;
            }
            let serial = adb::emulator_serial(r.port);
            if let Ok(out) = adb::run(&self.adb(), &adb::args_boot_completed(&serial), ADB_TIMEOUT) {
                r.booted = out.trim() == "1";
            }
        }

        // A stop that hasn't finished after 20 s: force it.
        for r in live.running.values_mut() {
            if r.stopping && r.since.elapsed() > Duration::from_secs(20) {
                if let Some(c) = r.child.as_mut() {
                    let _ = c.kill();
                }
            }
        }

        configs
            .into_iter()
            .map(|config| {
                let r = live.running.get(&config.id);
                let state = derive_state(
                    r.is_some(),
                    r.is_some_and(|r| r.booted),
                    r.is_some_and(|r| r.stopping),
                    r.and_then(|r| devices.get(&r.port)).map(String::as_str),
                );
                let port = r.map(|r| r.port);
                InstanceView { config, state, port, serial: port.map(adb::emulator_serial) }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_derivation() {
        assert_eq!(derive_state(false, false, false, Some("device")), State::Stopped);
        assert_eq!(derive_state(true, false, false, None), State::Starting);
        assert_eq!(derive_state(true, false, false, Some("offline")), State::Starting);
        assert_eq!(derive_state(true, false, false, Some("device")), State::Booting);
        assert_eq!(derive_state(true, true, false, Some("device")), State::Running);
        assert_eq!(derive_state(true, true, true, Some("device")), State::Stopping);
    }

    fn new(name: &str) -> NewInstance {
        NewInstance {
            name: name.into(),
            engine: EngineKind::Google,
            image: crate::engine::google::DEFAULT_IMAGE.into(),
            cores: 2,
            ram_mb: 2048,
            width: 720,
            height: 1280,
            dpi: 320,
        }
    }

    #[test]
    fn create_list_delete_without_sdk() {
        let dir = tempfile::tempdir().unwrap();
        let m = Manager::new(Paths::new(dir.path()));
        let a = m.create(new("Game A")).unwrap();
        let b = m.create(new("Game A")).unwrap();
        assert_ne!(a.id, b.id);
        assert!(a.id.starts_with("Game_A_"));
        let list = m.list();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|v| v.state == State::Stopped && v.port.is_none()));
        // Nothing installed: start explains what is missing.
        let err = m.start(&a.id).unwrap_err().to_string();
        assert!(err.contains("Android tools"), "{err}");
        m.delete(&a.id).unwrap();
        assert_eq!(m.list().len(), 1);
        assert!(!dir.path().join("avd").join(format!("{}.ini", a.id)).exists());
        assert!(matches!(m.delete("nope"), Err(Error::NotFound(_))));
    }

    #[test]
    fn invalid_input_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let m = Manager::new(Paths::new(dir.path()));
        assert!(m.create(NewInstance { ram_mb: 1, ..new("x") }).is_err());
        assert!(m.create(NewInstance { engine: EngineKind::Qemu, ..new("x") }).is_err());
        assert!(m.list().is_empty());
    }
}
