//! Runs instances: creates them, starts and stops emulator processes, and
//! works out each one's state from the process and from adb.

use crate::adb;
use crate::engine::{google::GoogleEngine, pick_port, port_is_free, skip_when_cloning, Engine, EngineKind};
use crate::error::{Error, Result};
use crate::instances::{make_id, now_secs, random_suffix, InstanceConfig, InstanceUpdate, NewInstance, Registry};
use crate::root::{self, RootMethod};
use std::path::{Path, PathBuf};
use crate::prereq::hide_console;
use crate::Paths;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ADB_TIMEOUT: Duration = Duration::from_secs(5);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const BOOT_TIMEOUT: Duration = Duration::from_secs(300);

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
    pub root_method: RootMethod,
    /// Root is set up (patched ramdisk present) for Magisk images.
    pub root_ready: bool,
    /// Running, but its root setting changed since it booted.
    pub restart_needed: bool,
}

struct Running {
    /// `None` when we found an emulator that was already running (e.g. after
    /// DroidDeck restarted).
    child: Option<Child>,
    port: u16,
    booted: bool,
    stopping: bool,
    since: Instant,
    /// Root setting it was started with.
    root_at_boot: bool,
    /// Post-boot work (adb root, Magisk app) already started.
    hooks_done: bool,
}

impl Running {
    fn new(child: Option<Child>, port: u16, root_at_boot: bool) -> Self {
        Self { child, port, booted: false, stopping: false, since: Instant::now(), root_at_boot, hooks_done: false }
    }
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
            cold_boot_next: false,
            no_audio: false,
            headless: false,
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
        live.running.insert(id.to_string(), Running::new(Some(child), port, cfg.root));
        drop(live);
        if cfg.cold_boot_next {
            let _ = self.registry.save(&InstanceConfig { cold_boot_next: false, ..cfg });
        }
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
                    let root = configs.iter().find(|c| c.id == n).is_some_and(|c| c.root);
                    live.running.insert(n, Running::new(None, port, root));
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

        // Post-boot work for rooted phones, once per boot, off this thread.
        for c in &configs {
            let Some(r) = live.running.get_mut(&c.id) else { continue };
            if !r.booted || r.hooks_done || r.stopping {
                continue;
            }
            r.hooks_done = true;
            if r.root_at_boot {
                let (adb, serial, method) = (self.adb(), adb::emulator_serial(r.port), root::method_for_image(&c.image));
                let apk = self.magisk_apk();
                std::thread::spawn(move || after_rooted_boot(&adb, &serial, method, &apk));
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
                let root_method = root::method_for_image(&config.image);
                let root_ready =
                    root_method == RootMethod::AdbRoot || root::patched_ramdisk(&self.registry.dir(&config.id)).exists();
                let restart_needed = r.is_some_and(|r| !r.stopping && r.root_at_boot != config.root);
                InstanceView {
                    config,
                    state,
                    port,
                    serial: port.map(adb::emulator_serial),
                    root_method,
                    root_ready,
                    restart_needed,
                }
            })
            .collect()
    }

    // ---------- M2: settings, clone, APKs, root ----------

    fn is_running(&self, id: &str) -> bool {
        self.live.lock().unwrap().running.contains_key(id)
    }

    /// Serial of a phone that has finished booting.
    fn booted_serial(&self, id: &str) -> Result<String> {
        let live = self.live.lock().unwrap();
        match live.running.get(id) {
            Some(r) if r.booted && !r.stopping => Ok(adb::emulator_serial(r.port)),
            Some(_) => Err(Error::Invalid("Wait until the phone has finished starting.".into())),
            None => Err(Error::Invalid("Start the phone first.".into())),
        }
    }

    /// Cached Magisk APK (downloaded by [`root::fetch_magisk`]).
    pub fn magisk_apk(&self) -> PathBuf {
        self.paths.downloads().join("magisk").join("Magisk.apk")
    }

    /// Change name, hardware and launch options. The name and launch options
    /// can change while running; everything else needs the phone stopped. A new Android version erases its data
    /// and turns root off.
    pub fn update(&self, id: &str, upd: InstanceUpdate) -> Result<InstanceConfig> {
        upd.validate()?;
        let old = self.registry.get(id)?;
        let running = self.is_running(id);
        if running && !upd.only_renames(&old) {
            return Err(Error::Invalid(format!("Stop {} to change its hardware or Android version.", old.name)));
        }
        let mut new = upd.apply(&old);
        if new.image != old.image {
            new.root = false;
        }
        if !upd.only_renames(&old) {
            self.engine(new.engine)?.update(&old, &new)?;
            new.cold_boot_next = true;
        }
        self.registry.save(&new)?;
        Ok(new)
    }

    /// Factory reset a stopped phone: apps and data are erased, its settings
    /// stay. A Magisk-rooted phone keeps root; the Magisk app is reinstalled
    /// after the next boot.
    pub fn wipe_data(&self, id: &str) -> Result<InstanceConfig> {
        let cfg = self.registry.get(id)?;
        if self.is_running(id) {
            return Err(Error::Invalid(format!("Stop {} before wiping its data.", cfg.name)));
        }
        self.engine(cfg.engine)?.wipe_data(&cfg)?;
        let new = InstanceConfig { cold_boot_next: true, ..cfg };
        self.registry.save(&new)?;
        Ok(new)
    }

    /// Copy a stopped phone, apps and data included.
    pub fn clone_instance(&self, id: &str, name: &str) -> Result<InstanceConfig> {
        let src = self.registry.get(id)?;
        if self.is_running(id) {
            return Err(Error::Invalid(format!("Stop {} before cloning it.", src.name)));
        }
        let name = if name.trim().is_empty() { format!("{} copy", src.name) } else { name.trim().to_string() };
        if name.chars().count() > 40 {
            return Err(Error::Invalid("The name can be at most 40 characters.".into()));
        }
        let mut new_id = make_id(&name, &random_suffix());
        while self.registry.exists(&new_id) {
            new_id = make_id(&name, &random_suffix());
        }
        let cfg = InstanceConfig { id: new_id, name, created: now_secs(), cold_boot_next: true, ..src };
        let dst = self.registry.dir(&cfg.id);
        let result = copy_dir_filtered(&self.registry.dir(id), &dst)
            .map_err(Error::from)
            .and_then(|_| self.registry.save(&cfg))
            .and_then(|_| self.engine(cfg.engine)?.finish_clone(&cfg));
        if let Err(e) = result {
            let _ = self.registry.remove(&cfg.id);
            return Err(e);
        }
        Ok(cfg)
    }

    /// Install (or update) an APK on a running phone.
    pub fn install_apk(&self, id: &str, apk: &Path) -> Result<()> {
        let serial = self.booted_serial(id)?;
        let out = adb::run_all(&self.adb(), &adb::args_install(&serial, &apk.display().to_string()), INSTALL_TIMEOUT)?;
        root::parse_install_result(&out).map_err(Error::Engine)
    }

    /// Turn root on or off. Takes effect at the next boot (Google APIs phones
    /// switch right away). Magisk phones need [`Self::prepare_magisk_root`]
    /// first; turning root on without it is refused.
    pub fn set_root(&self, id: &str, on: bool) -> Result<InstanceConfig> {
        let cfg = self.registry.get(id)?;
        let method = root::method_for_image(&cfg.image);
        if on && method == RootMethod::Magisk && !root::patched_ramdisk(&self.registry.dir(id)).exists() {
            return Err(Error::Invalid("Root for Google Play phones has to be set up first.".into()));
        }
        let new = InstanceConfig { root: on, cold_boot_next: cfg.cold_boot_next || method == RootMethod::Magisk, ..cfg };
        self.registry.save(&new)?;
        if method == RootMethod::AdbRoot {
            let mut live = self.live.lock().unwrap();
            if let Some(r) = live.running.get_mut(id) {
                if r.booted {
                    let _ = adb::run(&self.adb(), &adb::args_root(&adb::emulator_serial(r.port), on), ADB_TIMEOUT);
                    r.root_at_boot = on;
                }
            }
        }
        Ok(new)
    }

    /// Wait until `id` reaches `want`, polling like the UI does.
    fn wait_for(&self, id: &str, want: State, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            let state = self.list().into_iter().find(|v| v.config.id == id).map(|v| v.state);
            if state == Some(want) {
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(Error::Engine(format!("Timed out waiting for the phone ({state:?})")));
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }

    /// Stop, wait until the emulator has exited, start again.
    pub fn restart(&self, id: &str) -> Result<()> {
        if self.is_running(id) {
            self.stop(id)?;
            self.wait_for(id, State::Stopped, Duration::from_secs(60))?;
        }
        self.start(id).map(|_| ())
    }

    /// Set up Magisk root for a Google Play phone: boot it if needed, patch
    /// its ramdisk inside the emulator with Magisk's own tools, keep the
    /// result in the instance folder, turn root on and restart rooted.
    /// `apk` is the Magisk APK; `step` reports progress for the UI.
    pub fn prepare_magisk_root(&self, id: &str, apk: &Path, mut step: impl FnMut(&str)) -> Result<()> {
        let cfg = self.registry.get(id)?;
        if root::method_for_image(&cfg.image) != RootMethod::Magisk {
            return self.set_root(id, true).map(|_| ());
        }
        if !self.is_running(id) {
            step("Starting the phone");
            self.start(id)?;
        }
        step("Waiting for Android to boot");
        self.wait_for(id, State::Running, BOOT_TIMEOUT)?;
        let serial = self.booted_serial(id)?;
        let adb = self.adb();
        let sh = |cmd: &[&str]| adb::run_all(&adb, &adb::args_shell(&serial, cmd), Duration::from_secs(120));
        let push = |local: &Path, remote: &str| -> Result<()> {
            let out = adb::run_all(&adb, &adb::args_push(&serial, &local.display().to_string(), remote), Duration::from_secs(120))?;
            if out.contains("error") || out.contains("failed") {
                return Err(Error::Engine(format!("adb push failed: {}", out.trim())));
            }
            Ok(())
        };

        step("Patching the ramdisk with Magisk");
        let work = root::root_dir(&self.registry.dir(id));
        let bins = work.join("bin");
        root::extract_magisk_binaries(apk, &bins)?;
        std::fs::write(work.join("patch.sh"), root::patch_script())?;
        let image_dir = crate::sdk::install::install_dir(&self.paths.sdk_root(), &cfg.image);
        let dev = root::DEVICE_DIR;
        sh(&["rm", "-rf", dev])?;
        sh(&["mkdir", "-p", dev])?;
        for (_, name) in root::MAGISK_BINARIES {
            push(&bins.join(name), &format!("{dev}/{name}"))?;
        }
        push(&image_dir.join("ramdisk.img"), &format!("{dev}/ramdisk.img"))?;
        push(&work.join("patch.sh"), &format!("{dev}/patch.sh"))?;
        let out = sh(&["sh", &format!("{dev}/patch.sh")])?;
        std::fs::write(work.join("patch.log"), &out)?;
        root::parse_patch_result(&out).map_err(Error::Engine)?;
        let target = root::patched_ramdisk(&self.registry.dir(id));
        let tmp = target.with_extension("part");
        let pulled = adb::run_all(&adb, &adb::args_pull(&serial, &format!("{dev}/ramdisk-magisk.img"), &tmp.display().to_string()), Duration::from_secs(120))?;
        if !tmp.exists() {
            return Err(Error::Engine(format!("Could not copy the patched ramdisk: {}", pulled.trim())));
        }
        std::fs::rename(&tmp, &target)?;
        let _ = sh(&["rm", "-rf", dev]);
        let _ = std::fs::remove_dir_all(&bins);

        self.set_root(id, true)?;
        step("Restarting with root");
        self.restart(id)?;
        Ok(())
    }
}

/// After a rooted boot: Google APIs phones get `adb root`; Magisk phones get
/// the Magisk app (since v31 root is granted per app in its Superuser tab).
fn after_rooted_boot(adb: &Path, serial: &str, method: RootMethod, magisk_apk: &Path) {
    match method {
        RootMethod::AdbRoot => {
            let _ = adb::run(adb, &adb::args_root(serial, true), ADB_TIMEOUT);
        }
        RootMethod::Magisk => {
            let installed = adb::run(adb, &adb::args_shell(serial, &["pm", "path", root::MAGISK_PACKAGE]), ADB_TIMEOUT)
                .map(|o| o.contains("package:"))
                .unwrap_or(true);
            if !installed && magisk_apk.exists() {
                let _ = adb::run_all(adb, &adb::args_install(serial, &magisk_apk.display().to_string()), INSTALL_TIMEOUT);
            }
        }
    }
}

/// Recursive copy that leaves out what [`skip_when_cloning`] names.
fn copy_dir_filtered(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)?.flatten() {
        let name = e.file_name();
        if skip_when_cloning(&name.to_string_lossy()) {
            continue;
        }
        let (from, to) = (e.path(), dst.join(&name));
        if e.file_type()?.is_dir() {
            copy_dir_filtered(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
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
    fn clone_copies_data_but_not_runtime_files() {
        let dir = tempfile::tempdir().unwrap();
        let m = Manager::new(Paths::new(dir.path()));
        let a = m.create(new("Main")).unwrap();
        let avd = dir.path().join("instances").join(&a.id).join("avd");
        std::fs::write(avd.join("userdata-qemu.img"), "apps").unwrap();
        std::fs::write(avd.join("multiinstance.lock"), "").unwrap();
        std::fs::create_dir_all(avd.join("snapshots/default_boot")).unwrap();
        std::fs::write(avd.join("hardware-qemu.ini"), "path=old").unwrap();

        let b = m.clone_instance(&a.id, "Alt").unwrap();
        assert_eq!(b.name, "Alt");
        assert!(b.cold_boot_next);
        let bavd = dir.path().join("instances").join(&b.id).join("avd");
        assert_eq!(std::fs::read_to_string(bavd.join("userdata-qemu.img")).unwrap(), "apps");
        assert!(!bavd.join("multiinstance.lock").exists());
        assert!(!bavd.join("snapshots").exists());
        assert!(!bavd.join("hardware-qemu.ini").exists());
        let ini = std::fs::read_to_string(bavd.join("config.ini")).unwrap();
        assert!(ini.contains(&format!("AvdId={}", b.id)));
        assert!(ini.contains("avd.ini.displayname=Alt"));
        let ptr = std::fs::read_to_string(dir.path().join("avd").join(format!("{}.ini", b.id))).unwrap();
        assert!(ptr.contains(&b.id));
        assert_eq!(m.list().len(), 2);
        // Empty name: "<name> copy".
        assert_eq!(m.clone_instance(&a.id, " ").unwrap().name, "Main copy");
    }

    #[test]
    fn wipe_data_keeps_settings_and_config() {
        let dir = tempfile::tempdir().unwrap();
        let m = Manager::new(Paths::new(dir.path()));
        let a = m.create(new("Main")).unwrap();
        let avd = dir.path().join("instances").join(&a.id).join("avd");
        std::fs::write(avd.join("userdata-qemu.img"), "apps").unwrap();
        std::fs::create_dir_all(avd.join("snapshots/default_boot")).unwrap();
        let w = m.wipe_data(&a.id).unwrap();
        assert!(w.cold_boot_next);
        assert_eq!((w.name.as_str(), w.ram_mb), ("Main", a.ram_mb));
        assert!(!avd.join("userdata-qemu.img").exists());
        assert!(!avd.join("snapshots").exists());
        assert!(avd.join("config.ini").exists());
        assert!(matches!(m.wipe_data("nope"), Err(Error::NotFound(_))));
    }

    #[test]
    fn update_settings_and_root_rules() {
        let dir = tempfile::tempdir().unwrap();
        let m = Manager::new(Paths::new(dir.path()));
        let a = m.create(new("Main")).unwrap(); // Play image
        let upd = InstanceUpdate {
            name: "Renamed".into(),
            image: a.image.clone(),
            cores: 4,
            ram_mb: 4096,
            width: a.width,
            height: a.height,
            dpi: a.dpi,
            no_audio: false,
            headless: false,
            cold_boot_next: false,
        };
        let b = m.update(&a.id, upd.clone()).unwrap();
        assert_eq!((b.name.as_str(), b.cores, b.ram_mb), ("Renamed", 4, 4096));
        assert!(b.cold_boot_next);

        // Play image: Magisk root must be prepared first.
        assert!(m.set_root(&a.id, true).is_err());
        std::fs::create_dir_all(dir.path().join("instances").join(&a.id).join("root")).unwrap();
        std::fs::write(root::patched_ramdisk(&dir.path().join("instances").join(&a.id)), "rd").unwrap();
        assert!(m.set_root(&a.id, true).unwrap().root);
        let v = m.list().into_iter().find(|v| v.config.id == a.id).unwrap();
        assert!(v.root_ready && v.config.root && !v.restart_needed);

        // Switching to a Google APIs image erases data and turns root off.
        let g = m
            .update(&a.id, InstanceUpdate { image: "system-images;android-34;google_apis;x86_64".into(), ..upd })
            .unwrap();
        assert!(!g.root);
        assert!(m.set_root(&a.id, true).unwrap().root, "adb root needs no setup");

        // APK install needs a running phone.
        assert!(m.install_apk(&a.id, Path::new("x.apk")).is_err());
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
