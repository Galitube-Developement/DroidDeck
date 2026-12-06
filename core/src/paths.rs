use std::path::{Path, PathBuf};

/// Where DroidDeck keeps its files. Built from a base directory so tests can use
/// a temp folder; on Windows the app passes `%LOCALAPPDATA%\DroidDeck`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub base: PathBuf,
}

impl Paths {
    pub fn new(base: impl Into<PathBuf>) -> Self {
        Self { base: base.into() }
    }

    /// Default location: `%LOCALAPPDATA%\DroidDeck` (large files, not roaming).
    pub fn from_env() -> Option<Self> {
        std::env::var_os("LOCALAPPDATA").map(|d| Self::new(PathBuf::from(d).join("DroidDeck")))
    }

    /// Android SDK root (platform-tools, emulator, system-images, licenses).
    pub fn sdk_root(&self) -> PathBuf {
        self.base.join("sdk")
    }

    /// Per-instance folders live here (`instances/<id>/config.json`).
    pub fn instances(&self) -> PathBuf {
        self.base.join("instances")
    }

    /// DroidDeck's private `ANDROID_AVD_HOME` (holds `<id>.ini` pointers).
    pub fn avd_home(&self) -> PathBuf {
        self.base.join("avd")
    }

    /// Temporary downloads.
    pub fn downloads(&self) -> PathBuf {
        self.base.join("downloads")
    }

    /// Drive letter of the base directory, used for the free-disk check.
    pub fn drive_letter(&self) -> Option<char> {
        drive_letter(&self.base)
    }
}

pub fn drive_letter(p: &Path) -> Option<char> {
    let s = p.to_str()?;
    let mut chars = s.chars();
    let c = chars.next()?;
    (c.is_ascii_alphabetic() && chars.next() == Some(':')).then(|| c.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let p = Paths::new(r"C:\Users\x\AppData\Local\DroidDeck");
        assert!(p.sdk_root().ends_with("sdk"));
        assert!(p.instances().ends_with("instances"));
        assert_eq!(p.drive_letter(), Some('C'));
    }

    #[test]
    fn drive_letter_parsing() {
        assert_eq!(drive_letter(Path::new("d:/x")), Some('D'));
        assert_eq!(drive_letter(Path::new("/tmp/x")), None);
        assert_eq!(drive_letter(Path::new("")), None);
    }
}
