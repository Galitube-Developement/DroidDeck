//! Engine A: the Google Android Emulator.
//!
//! AVDs are written directly (no `avdmanager`, so no Java): an `<id>.ini`
//! pointer in DroidDeck's own AVD home, and the AVD content folder inside the
//! instance folder. The emulator is started with `ANDROID_SDK_ROOT` and
//! `ANDROID_AVD_HOME` pointing at DroidDeck's folders, so it never touches the
//! user's Android Studio setup.

use super::{CommandSpec, Engine, EngineKind};
use crate::error::{Error, Result};
use crate::instances::{write_atomic, InstanceConfig};
use crate::root::{self, RootMethod};
use crate::sdk::{install, repo::Manifest};
use crate::Paths;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

pub struct GoogleEngine {
    pub paths: Paths,
}

/// Parts of a system-image SDK path:
/// `system-images;android-34;google_apis_playstore;x86_64`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub platform: String,
    pub api: u32,
    pub tag: String,
    pub abi: String,
}

impl ImageRef {
    pub fn parse(path: &str) -> Option<Self> {
        let parts: Vec<&str> = path.split(';').collect();
        let [kind, platform, tag, abi] = parts.as_slice() else { return None };
        if *kind != "system-images" {
            return None;
        }
        // `android-34` or `android-37.0`; skip ext/beta/canary images.
        let num = platform.strip_prefix("android-")?;
        let api: u32 = num.strip_suffix(".0").unwrap_or(num).parse().ok()?;
        Some(Self { platform: platform.to_string(), api, tag: tag.to_string(), abi: abi.to_string() })
    }

    pub fn play_store(&self) -> bool {
        self.tag == "google_apis_playstore"
    }

    /// `image.sysdir.1` value, relative to the SDK root.
    pub fn sysdir(&self) -> String {
        format!("system-images/{}/{}/{}/", self.platform, self.tag, self.abi)
    }
}

/// Marketing name for an API level.
pub fn android_version(api: u32) -> String {
    match api {
        30 => "11".into(),
        31 => "12".into(),
        32 => "12L".into(),
        33 => "13".into(),
        34 => "14".into(),
        35 => "15".into(),
        36 => "16".into(),
        37 => "17".into(),
        n => format!("API {n}"),
    }
}

/// Oldest image the wizard offers. Android 11 is the first x86_64 image with
/// ARM app translation built in, which most games need.
pub const MIN_API: u32 = 30;
pub const DEFAULT_IMAGE: &str = "system-images;android-34;google_apis_playstore;x86_64";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageOption {
    pub path: String,
    pub api: u32,
    pub android_version: String,
    pub play_store: bool,
    pub size: u64,
    pub license: Option<String>,
    pub installed: bool,
    pub recommended: bool,
}

/// System images the create wizard offers, newest Android first, Play Store
/// before plain Google APIs. `manifests` are the `google_apis` and
/// `google_apis_playstore` system-image manifests.
pub fn image_options(sdk_root: &Path, manifests: &[&Manifest]) -> Vec<ImageOption> {
    let mut seen = std::collections::HashSet::new();
    let mut v = Vec::new();
    for m in manifests {
        for p in &m.packages {
            let Some(r) = ImageRef::parse(&p.path) else { continue };
            if r.abi != "x86_64" || r.api < MIN_API || !matches!(r.tag.as_str(), "google_apis" | "google_apis_playstore") {
                continue;
            }
            if !seen.insert(p.path.clone()) {
                continue;
            }
            let Some(best) = m.latest_stable(&p.path) else { continue };
            v.push(ImageOption {
                path: p.path.clone(),
                api: r.api,
                android_version: android_version(r.api),
                play_store: r.play_store(),
                size: best.windows_archive().map(|a| a.size).unwrap_or(0),
                license: best.license.clone(),
                installed: install::installed_revision(sdk_root, &p.path).is_some(),
                recommended: p.path == DEFAULT_IMAGE,
            });
        }
    }
    v.sort_by(|a, b| b.api.cmp(&a.api).then(b.play_store.cmp(&a.play_store)));
    v
}

/// Screen presets for the wizard: `(label, width, height, dpi)`.
pub const SCREEN_PRESETS: &[(&str, u32, u32, u32)] = &[
    ("Phone · 1080 × 1920", 1080, 1920, 420),
    ("Phone tall · 1080 × 2400", 1080, 2400, 440),
    ("Phone small · 720 × 1280", 720, 1280, 320),
    ("Tablet · 1600 × 2560", 1600, 2560, 320),
    ("Landscape (games) · 1920 × 1080", 1920, 1080, 320),
];

/// Contents of the AVD's `config.ini`.
pub fn config_ini(cfg: &InstanceConfig, image: &ImageRef) -> String {
    let landscape = cfg.width > cfg.height;
    let mut lines: Vec<(String, String)> = vec![
        ("AvdId", cfg.id.clone()),
        ("avd.ini.displayname", cfg.name.clone()),
        ("avd.ini.encoding", "UTF-8".into()),
        ("abi.type", image.abi.clone()),
        ("hw.cpu.arch", if image.abi == "x86_64" { "x86_64".into() } else { image.abi.clone() }),
        ("hw.cpu.ncore", cfg.cores.to_string()),
        ("hw.ramSize", cfg.ram_mb.to_string()),
        ("vm.heapSize", "512".into()),
        ("hw.lcd.width", cfg.width.to_string()),
        ("hw.lcd.height", cfg.height.to_string()),
        ("hw.lcd.density", cfg.dpi.to_string()),
        ("hw.initialOrientation", if landscape { "landscape" } else { "portrait" }.into()),
        ("hw.gpu.enabled", "yes".into()),
        ("hw.gpu.mode", "host".into()),
        ("hw.keyboard", "yes".into()),
        ("hw.mainKeys", "no".into()),
        ("hw.audioInput", "yes".into()),
        ("hw.sdCard", "no".into()),
        ("disk.dataPartition.size", "8G".into()),
        ("image.sysdir.1", image.sysdir()),
        ("tag.id", image.tag.clone()),
        ("tag.display", if image.play_store() { "Google Play" } else { "Google APIs" }.into()),
        ("PlayStore.enabled", image.play_store().to_string()),
        ("skin.dynamic", "yes".into()),
        ("skin.name", format!("{}x{}", cfg.width, cfg.height)),
        ("skin.path", "_no_skin".into()),
        ("showDeviceFrame", "no".into()),
        ("fastboot.forceColdBoot", "no".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    lines.into_iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

/// Replace or add `key=value` lines in an existing `config.ini`, keeping
/// every other line (and anything the emulator added) as it was.
pub fn patch_ini(existing: &str, changes: &[(&str, &str)]) -> String {
    let mut done = vec![false; changes.len()];
    let mut out = String::new();
    for line in existing.lines() {
        let key = line.split_once('=').map(|(k, _)| k.trim());
        match key.and_then(|k| changes.iter().position(|(ck, _)| *ck == k)) {
            Some(i) => {
                out.push_str(&format!("{}={}\n", changes[i].0, changes[i].1));
                done[i] = true;
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    for (i, (k, v)) in changes.iter().enumerate() {
        if !done[i] {
            out.push_str(&format!("{k}={v}\n"));
        }
    }
    out
}

/// `config_ini` as key/value pairs, for [`patch_ini`].
fn ini_pairs(ini: &str) -> Vec<(String, String)> {
    ini.lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

/// AVD files kept when the Android version changes; everything else (user
/// data, overlays on the old image, snapshots) is erased.
pub fn keep_on_wipe(name: &str) -> bool {
    name == "config.ini" || name == "emulator-user.ini"
}

/// Contents of `<avd home>/<id>.ini`, the pointer the emulator looks up.
pub fn pointer_ini(avd_dir: &Path, image: &ImageRef) -> String {
    format!("avd.ini.encoding=UTF-8\npath={}\ntarget={}\n", avd_dir.display(), image.platform)
}

impl GoogleEngine {
    pub fn new(paths: Paths) -> Self {
        Self { paths }
    }

    pub fn emulator_exe(&self) -> PathBuf {
        self.paths.sdk_root().join("emulator").join("emulator.exe")
    }

    pub fn adb_exe(&self) -> PathBuf {
        self.paths.sdk_root().join("platform-tools").join("adb.exe")
    }

    /// AVD content folder (`config.ini`, userdata, snapshots).
    pub fn avd_dir(&self, id: &str) -> PathBuf {
        self.paths.instances().join(id).join("avd")
    }

    fn pointer_path(&self, id: &str) -> PathBuf {
        self.paths.avd_home().join(format!("{id}.ini"))
    }

    fn write_pointer(&self, cfg: &InstanceConfig, image: &ImageRef) -> Result<()> {
        fs::create_dir_all(self.paths.avd_home())?;
        write_atomic(&self.pointer_path(&cfg.id), pointer_ini(&self.avd_dir(&cfg.id), image).as_bytes())?;
        Ok(())
    }

    /// Rewrite `config.ini` with `cfg`'s values, keeping lines the emulator added.
    fn rewrite_config(&self, cfg: &InstanceConfig, image: &ImageRef) -> Result<()> {
        let path = self.avd_dir(&cfg.id).join("config.ini");
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let pairs = ini_pairs(&config_ini(cfg, image));
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        write_atomic(&path, patch_ini(&existing, &refs).as_bytes())?;
        Ok(())
    }

    /// Erase user data (factory reset or Android version change).
    fn wipe(&self, id: &str) -> Result<()> {
        let dir = self.avd_dir(id);
        for e in fs::read_dir(&dir)?.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if keep_on_wipe(&name) {
                continue;
            }
            let p = e.path();
            if p.is_dir() {
                fs::remove_dir_all(p)?;
            } else {
                fs::remove_file(p)?;
            }
        }
        Ok(())
    }

    fn image(cfg: &InstanceConfig) -> Result<ImageRef> {
        ImageRef::parse(&cfg.image).ok_or_else(|| Error::Invalid(format!("unknown system image {}", cfg.image)))
    }
}

impl Engine for GoogleEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Google
    }

    fn check_ready(&self, cfg: &InstanceConfig) -> Result<()> {
        if !self.emulator_exe().exists() || !self.adb_exe().exists() {
            return Err(Error::Engine("Install the Android tools in Setup first.".into()));
        }
        if install::installed_revision(&self.paths.sdk_root(), &cfg.image).is_none() {
            return Err(Error::Engine(format!("The system image for {} is not installed.", cfg.name)));
        }
        Ok(())
    }

    fn create(&self, cfg: &InstanceConfig) -> Result<()> {
        let image = Self::image(cfg)?;
        let dir = self.avd_dir(&cfg.id);
        fs::create_dir_all(&dir)?;
        write_atomic(&dir.join("config.ini"), config_ini(cfg, &image).as_bytes())?;
        self.write_pointer(cfg, &image)?;
        // Some emulator builds refuse an SDK root without a platforms folder.
        fs::create_dir_all(self.paths.sdk_root().join("platforms"))?;
        Ok(())
    }

    fn start_command(&self, cfg: &InstanceConfig, port: u16) -> CommandSpec {
        let mut extra = Vec::new();
        if cfg.cold_boot_next {
            extra.push("-no-snapshot-load".to_string());
        }
        if cfg.no_audio {
            extra.push("-no-audio".to_string());
        }
        if cfg.headless {
            extra.push("-no-window".to_string());
        }
        let ramdisk = root::patched_ramdisk(&self.paths.instances().join(&cfg.id));
        if cfg.root && self.root_method(cfg) == RootMethod::Magisk && ramdisk.exists() {
            extra.push("-ramdisk".into());
            extra.push(ramdisk.display().to_string());
        }
        CommandSpec {
            program: self.emulator_exe(),
            args: [vec![
                "-avd".into(),
                cfg.id.clone(),
                "-port".into(),
                port.to_string(),
                "-gpu".into(),
                "host".into(),
                "-no-boot-anim".into(),
                "-netdelay".into(),
                "none".into(),
                "-netspeed".into(),
                "full".into(),
            ],
            extra]
            .concat(),
            env: vec![
                ("ANDROID_SDK_ROOT".into(), self.paths.sdk_root().display().to_string()),
                ("ANDROID_HOME".into(), self.paths.sdk_root().display().to_string()),
                ("ANDROID_AVD_HOME".into(), self.paths.avd_home().display().to_string()),
            ],
        }
    }

    fn adb_serial(&self, port: u16) -> String {
        crate::adb::emulator_serial(port)
    }

    fn delete(&self, cfg: &InstanceConfig) -> Result<()> {
        let p = self.pointer_path(&cfg.id);
        if p.exists() {
            fs::remove_file(p)?;
        }
        Ok(())
    }

    fn update(&self, old: &InstanceConfig, new: &InstanceConfig) -> Result<()> {
        let image = Self::image(new)?;
        if old.image != new.image {
            self.wipe(&new.id)?;
            // A patched ramdisk belongs to the old image.
            let _ = fs::remove_file(root::patched_ramdisk(&self.paths.instances().join(&new.id)));
        }
        self.rewrite_config(new, &image)?;
        self.write_pointer(new, &image)
    }

    fn finish_clone(&self, cfg: &InstanceConfig) -> Result<()> {
        let image = Self::image(cfg)?;
        self.rewrite_config(cfg, &image)?;
        self.write_pointer(cfg, &image)
    }

    fn wipe_data(&self, cfg: &InstanceConfig) -> Result<()> {
        self.wipe(&cfg.id)
    }

    fn root_method(&self, cfg: &InstanceConfig) -> RootMethod {
        root::method_for_image(&cfg.image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdk::repo::parse_manifest;

    fn cfg() -> InstanceConfig {
        InstanceConfig {
            id: "Game_3f2a".into(),
            name: "Game".into(),
            engine: EngineKind::Google,
            image: DEFAULT_IMAGE.into(),
            cores: 4,
            ram_mb: 4096,
            width: 1080,
            height: 1920,
            dpi: 420,
            root: false,
            created: 1,
            cold_boot_next: false,
            no_audio: false,
            headless: false,
        }
    }

    fn ini_value<'a>(ini: &'a str, key: &str) -> Option<&'a str> {
        ini.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
    }

    #[test]
    fn image_ref_parsing() {
        let r = ImageRef::parse(DEFAULT_IMAGE).unwrap();
        assert_eq!(r.api, 34);
        assert!(r.play_store());
        assert_eq!(r.sysdir(), "system-images/android-34/google_apis_playstore/x86_64/");
        assert_eq!(ImageRef::parse("system-images;android-37.0;google_apis;x86_64").unwrap().api, 37);
        assert!(ImageRef::parse("system-images;android-34-ext12;google_apis;x86_64").is_none());
        assert!(ImageRef::parse("system-images;android-CANARY;google_apis;x86_64").is_none());
        assert!(ImageRef::parse("platform-tools").is_none());
    }

    #[test]
    fn config_ini_has_hardware_and_image() {
        let c = cfg();
        let ini = config_ini(&c, &ImageRef::parse(&c.image).unwrap());
        assert_eq!(ini_value(&ini, "hw.cpu.ncore"), Some("4"));
        assert_eq!(ini_value(&ini, "hw.ramSize"), Some("4096"));
        assert_eq!(ini_value(&ini, "hw.lcd.density"), Some("420"));
        assert_eq!(ini_value(&ini, "hw.gpu.mode"), Some("host"));
        assert_eq!(ini_value(&ini, "PlayStore.enabled"), Some("true"));
        assert_eq!(ini_value(&ini, "image.sysdir.1"), Some("system-images/android-34/google_apis_playstore/x86_64/"));
        assert_eq!(ini_value(&ini, "hw.initialOrientation"), Some("portrait"));
        let land = InstanceConfig { width: 1920, height: 1080, ..cfg() };
        let ini = config_ini(&land, &ImageRef::parse(&land.image).unwrap());
        assert_eq!(ini_value(&ini, "hw.initialOrientation"), Some("landscape"));
    }

    #[test]
    fn patch_ini_replaces_and_appends() {
        let ini = "hw.ramSize=2048\nfoo = bar\nhw.cpu.ncore=2\n";
        let out = patch_ini(ini, &[("hw.ramSize", "4096"), ("hw.lcd.density", "320")]);
        assert_eq!(out, "hw.ramSize=4096\nfoo = bar\nhw.cpu.ncore=2\nhw.lcd.density=320\n");
    }

    #[test]
    fn start_command_uses_port_and_private_homes() {
        let e = GoogleEngine::new(Paths::new("C:/DD"));
        let s = e.start_command(&cfg(), 5556);
        assert!(s.program.ends_with("emulator/emulator.exe"));
        assert_eq!(&s.args[..4], ["-avd", "Game_3f2a", "-port", "5556"]);
        assert!(s.args.windows(2).any(|w| w == ["-gpu", "host"]));
        assert!(s.env.iter().any(|(k, v)| k == "ANDROID_AVD_HOME" && v.ends_with("avd")));
        assert_eq!(e.adb_serial(5556), "emulator-5556");
    }

    #[test]
    fn start_command_adds_cold_boot_and_magisk_ramdisk() {
        let dir = tempfile::tempdir().unwrap();
        let e = GoogleEngine::new(Paths::new(dir.path()));
        let c = InstanceConfig { root: true, cold_boot_next: true, ..cfg() };
        let s = e.start_command(&c, 5554);
        assert!(s.args.contains(&"-no-snapshot-load".to_string()));
        assert!(!s.args.contains(&"-no-audio".to_string()));
        assert!(!s.args.contains(&"-no-window".to_string()));
        let hidden = e.start_command(&InstanceConfig { headless: true, ..cfg() }, 5554);
        assert!(hidden.args.contains(&"-no-window".to_string()));
        let quiet = e.start_command(&InstanceConfig { no_audio: true, ..cfg() }, 5554);
        assert!(quiet.args.contains(&"-no-audio".to_string()));
        assert!(!s.args.contains(&"-ramdisk".to_string()), "no patched ramdisk yet");
        let rd = root::patched_ramdisk(&dir.path().join("instances").join(&c.id));
        fs::create_dir_all(rd.parent().unwrap()).unwrap();
        fs::write(&rd, "x").unwrap();
        let s = e.start_command(&c, 5554);
        let i = s.args.iter().position(|a| a == "-ramdisk").unwrap();
        assert_eq!(s.args[i + 1], rd.display().to_string());
        // Root off: stock ramdisk.
        let s = e.start_command(&InstanceConfig { root: false, ..c }, 5554);
        assert!(!s.args.contains(&"-ramdisk".to_string()));
    }

    #[test]
    fn update_patches_config_and_wipes_on_version_change() {
        let dir = tempfile::tempdir().unwrap();
        let e = GoogleEngine::new(Paths::new(dir.path()));
        let c = cfg();
        e.create(&c).unwrap();
        let avd = e.avd_dir(&c.id);
        fs::write(avd.join("config.ini"), fs::read_to_string(avd.join("config.ini")).unwrap() + "added.by.emulator=1\n").unwrap();
        fs::write(avd.join("userdata-qemu.img"), "data").unwrap();
        fs::create_dir_all(avd.join("snapshots")).unwrap();

        let more_ram = InstanceConfig { ram_mb: 8192, ..c.clone() };
        e.update(&c, &more_ram).unwrap();
        let ini = fs::read_to_string(avd.join("config.ini")).unwrap();
        assert_eq!(ini_value(&ini, "hw.ramSize"), Some("8192"));
        assert_eq!(ini_value(&ini, "added.by.emulator"), Some("1"));
        assert!(avd.join("userdata-qemu.img").exists(), "same version keeps data");

        let a13 = InstanceConfig { image: "system-images;android-33;google_apis;x86_64".into(), ..more_ram.clone() };
        e.update(&more_ram, &a13).unwrap();
        assert!(!avd.join("userdata-qemu.img").exists());
        assert!(!avd.join("snapshots").exists());
        let ini = fs::read_to_string(avd.join("config.ini")).unwrap();
        assert_eq!(ini_value(&ini, "image.sysdir.1"), Some("system-images/android-33/google_apis/x86_64/"));
        assert_eq!(ini_value(&ini, "PlayStore.enabled"), Some("false"));
        let ptr = fs::read_to_string(dir.path().join("avd").join(format!("{}.ini", c.id))).unwrap();
        assert!(ptr.contains("target=android-33"));
        assert_eq!(e.root_method(&a13), RootMethod::AdbRoot);
        assert_eq!(e.root_method(&c), RootMethod::Magisk);
    }

    #[test]
    fn create_and_delete_write_avd_files() {
        let dir = tempfile::tempdir().unwrap();
        let e = GoogleEngine::new(Paths::new(dir.path()));
        let c = cfg();
        e.create(&c).unwrap();
        let ini = fs::read_to_string(e.avd_dir(&c.id).join("config.ini")).unwrap();
        assert_eq!(ini_value(&ini, "AvdId"), Some("Game_3f2a"));
        let ptr = fs::read_to_string(dir.path().join("avd/Game_3f2a.ini")).unwrap();
        assert!(ptr.contains("target=android-34"));
        assert!(ptr.contains(&format!("path={}", e.avd_dir(&c.id).display())));
        // Not ready: nothing installed.
        assert!(e.check_ready(&c).is_err());
        e.delete(&c).unwrap();
        assert!(!dir.path().join("avd/Game_3f2a.ini").exists());
    }

    #[test]
    fn image_options_filter_and_sort() {
        let xml = r#"<sdk:sdk-repository xmlns:sdk="x">
          <channel id="channel-0">stable</channel>
          <remotePackage path="system-images;android-34;google_apis_playstore;x86_64"><revision><major>14</major></revision><uses-license ref="android-sdk-license"/><channelRef ref="channel-0"/><archives><archive><complete><size>1500</size><checksum>a</checksum><url>a.zip</url></complete></archive></archives></remotePackage>
          <remotePackage path="system-images;android-34;google_apis_playstore;x86_64"><revision><major>12</major></revision><channelRef ref="channel-0"/><archives><archive><complete><size>1400</size><checksum>b</checksum><url>b.zip</url></complete></archive></archives></remotePackage>
          <remotePackage path="system-images;android-35;google_apis;x86_64"><revision><major>9</major></revision><channelRef ref="channel-0"/><archives><archive><complete><size>1700</size><checksum>c</checksum><url>c.zip</url></complete></archive></archives></remotePackage>
          <remotePackage path="system-images;android-34;google_apis;x86_64"><revision><major>9</major></revision><channelRef ref="channel-0"/><archives><archive><complete><size>1600</size><checksum>d</checksum><url>d.zip</url></complete></archive></archives></remotePackage>
          <remotePackage path="system-images;android-29;google_apis;x86_64"><revision><major>9</major></revision><channelRef ref="channel-0"/><archives><archive><complete><size>1</size><checksum>e</checksum><url>e.zip</url></complete></archive></archives></remotePackage>
          <remotePackage path="system-images;android-36;google_apis_playstore_ps16k;x86_64"><revision><major>1</major></revision><channelRef ref="channel-0"/><archives><archive><complete><size>1</size><checksum>f</checksum><url>f.zip</url></complete></archive></archives></remotePackage>
          <remotePackage path="system-images;android-35;google_apis;arm64-v8a"><revision><major>1</major></revision><channelRef ref="channel-0"/><archives><archive><complete><size>1</size><checksum>g</checksum><url>g.zip</url></complete></archive></archives></remotePackage>
        </sdk:sdk-repository>"#;
        let m = parse_manifest(xml).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let opts = image_options(dir.path(), &[&m]);
        let paths: Vec<_> = opts.iter().map(|o| (o.api, o.play_store)).collect();
        assert_eq!(paths, [(35, false), (34, true), (34, false)]);
        let play = &opts[1];
        assert_eq!(play.size, 1500); // newest revision wins
        assert_eq!(play.license.as_deref(), Some("android-sdk-license"));
        assert_eq!(play.android_version, "14");
        assert!(play.recommended);
        assert!(!play.installed);
    }
}
