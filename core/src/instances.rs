//! Instance registry: one folder per phone under `instances/<id>/`, with the
//! DroidDeck settings in `config.json`.

use crate::engine::EngineKind;
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceConfig {
    /// Folder name and AVD name: ASCII letters, digits and `_` only.
    pub id: String,
    /// Name shown in the UI.
    pub name: String,
    #[serde(default)]
    pub engine: EngineKind,
    /// SDK path of the system image, e.g. `system-images;android-34;google_apis_playstore;x86_64`.
    pub image: String,
    pub cores: u32,
    pub ram_mb: u32,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    /// Root toggle (applied in M2).
    #[serde(default)]
    pub root: bool,
    /// Seconds since the Unix epoch.
    #[serde(default)]
    pub created: u64,
}

/// What the create wizard sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewInstance {
    pub name: String,
    #[serde(default)]
    pub engine: EngineKind,
    pub image: String,
    pub cores: u32,
    pub ram_mb: u32,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

impl NewInstance {
    pub fn validate(&self) -> Result<()> {
        let bad = |m: &str| Err(Error::Invalid(m.into()));
        if self.name.trim().is_empty() {
            return bad("Give the phone a name.");
        }
        if self.name.chars().count() > 40 {
            return bad("The name can be at most 40 characters.");
        }
        if !(1..=16).contains(&self.cores) {
            return bad("CPU cores must be between 1 and 16.");
        }
        if !(1024..=32768).contains(&self.ram_mb) {
            return bad("Memory must be between 1 GB and 32 GB.");
        }
        if !(320..=3840).contains(&self.width) || !(320..=3840).contains(&self.height) {
            return bad("Resolution must be between 320 and 3840 pixels per side.");
        }
        if !(120..=640).contains(&self.dpi) {
            return bad("DPI must be between 120 and 640.");
        }
        if !self.image.starts_with("system-images;") {
            return bad("Pick an Android version.");
        }
        Ok(())
    }
}

/// `"My Game Phone!"` + suffix → `"My_Game_Phone_3f2a"`. Keeps AVD names
/// readable in the emulator's own window title.
pub fn make_id(name: &str, suffix: &str) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('_') && !slug.is_empty() {
            slug.push('_');
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_end_matches('_');
    if slug.is_empty() {
        format!("Phone_{suffix}")
    } else {
        format!("{slug}_{suffix}")
    }
}

/// Short pseudo-random hex suffix (no extra crates needed).
pub fn random_suffix() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    format!("{:04x}", h.finish() & 0xffff)
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub struct Registry {
    root: PathBuf,
}

impl Registry {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn config_path(&self, id: &str) -> PathBuf {
        self.dir(id).join("config.json")
    }

    /// All instances, oldest first. Unreadable folders are skipped.
    pub fn list(&self) -> Vec<InstanceConfig> {
        let Ok(rd) = fs::read_dir(&self.root) else { return vec![] };
        let mut v: Vec<InstanceConfig> = rd
            .flatten()
            .filter_map(|e| fs::read_to_string(e.path().join("config.json")).ok())
            .filter_map(|s| serde_json::from_str(&s).ok())
            .collect();
        v.sort_by(|a, b| a.created.cmp(&b.created).then(a.name.cmp(&b.name)));
        v
    }

    pub fn get(&self, id: &str) -> Result<InstanceConfig> {
        let s = fs::read_to_string(self.config_path(id)).map_err(|_| Error::NotFound(id.into()))?;
        Ok(serde_json::from_str(&s)?)
    }

    pub fn exists(&self, id: &str) -> bool {
        self.config_path(id).exists()
    }

    /// Write `config.json` atomically (temp file + rename).
    pub fn save(&self, cfg: &InstanceConfig) -> Result<()> {
        let dir = self.dir(&cfg.id);
        fs::create_dir_all(&dir)?;
        write_atomic(&self.config_path(&cfg.id), serde_json::to_string_pretty(cfg)?.as_bytes())?;
        Ok(())
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let dir = self.dir(id);
        if dir.exists() {
            fs::remove_dir_all(dir)?;
        }
        Ok(())
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample(id: &str, created: u64) -> InstanceConfig {
        InstanceConfig {
            id: id.into(),
            name: format!("Phone {id}"),
            engine: EngineKind::Google,
            image: "system-images;android-34;google_apis_playstore;x86_64".into(),
            cores: 4,
            ram_mb: 4096,
            width: 1080,
            height: 1920,
            dpi: 420,
            root: false,
            created,
        }
    }

    #[test]
    fn ids_are_safe_and_readable() {
        assert_eq!(make_id("My Game Phone!", "3f2a"), "My_Game_Phone_3f2a");
        assert_eq!(make_id("  ", "0001"), "Phone_0001");
        assert_eq!(make_id("Ünïcode 😀 test", "aa"), "n_code_test_aa");
        assert!(make_id(&"x".repeat(100), "ff").len() <= 27);
        assert_eq!(random_suffix().len(), 4);
    }

    #[test]
    fn registry_roundtrip_sorted_by_creation() {
        let dir = tempfile::tempdir().unwrap();
        let r = Registry::new(dir.path());
        assert!(r.list().is_empty());
        r.save(&sample("B", 20)).unwrap();
        r.save(&sample("A", 10)).unwrap();
        fs::create_dir_all(dir.path().join("junk")).unwrap(); // no config.json: ignored
        let ids: Vec<_> = r.list().into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["A", "B"]);
        assert_eq!(r.get("A").unwrap().ram_mb, 4096);
        assert!(matches!(r.get("zzz"), Err(Error::NotFound(_))));
        r.remove("A").unwrap();
        assert!(!r.exists("A"));
        assert_eq!(r.list().len(), 1);
    }

    #[test]
    fn config_json_is_camel_case_and_tolerates_missing_fields() {
        let v = serde_json::to_value(sample("X", 1)).unwrap();
        assert_eq!(v["ramMb"], 4096);
        assert_eq!(v["engine"], "google");
        let old = r#"{"id":"X","name":"X","image":"system-images;android-34;google_apis;x86_64","cores":2,"ramMb":2048,"width":720,"height":1280,"dpi":320}"#;
        let c: InstanceConfig = serde_json::from_str(old).unwrap();
        assert_eq!(c.engine, EngineKind::Google);
        assert!(!c.root);
    }

    #[test]
    fn validation() {
        let ok = NewInstance {
            name: "Game".into(),
            engine: EngineKind::Google,
            image: "system-images;android-34;google_apis;x86_64".into(),
            cores: 4,
            ram_mb: 4096,
            width: 1080,
            height: 1920,
            dpi: 420,
        };
        assert!(ok.validate().is_ok());
        assert!(NewInstance { name: " ".into(), ..ok.clone() }.validate().is_err());
        assert!(NewInstance { cores: 0, ..ok.clone() }.validate().is_err());
        assert!(NewInstance { ram_mb: 512, ..ok.clone() }.validate().is_err());
        assert!(NewInstance { dpi: 1000, ..ok.clone() }.validate().is_err());
        assert!(NewInstance { image: "x".into(), ..ok }.validate().is_err());
    }
}
