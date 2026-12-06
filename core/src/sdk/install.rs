//! Download, verify and unpack SDK packages into the SDK root, the same layout
//! `sdkmanager` uses, so the emulator and Android Studio recognise it.

use super::repo::{Archive, Package};
use futures_util::StreamExt;
use serde::Serialize;
use sha1::{Digest, Sha1};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("file error: {0}")]
    Io(#[from] io::Error),
    #[error("bad archive: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("checksum mismatch for {file}: expected {expected}, got {actual}")]
    Checksum { file: String, expected: String, actual: String },
    #[error("{0} has no download for Windows x64")]
    NoArchive(String),
    #[error("license {0} has not been accepted")]
    LicenseNotAccepted(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Downloading,
    Extracting,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub path: String,
    pub phase: Phase,
    pub downloaded: u64,
    pub total: u64,
}

/// `system-images;android-35;google_apis;x86_64` →
/// `<sdk>/system-images/android-35/google_apis/x86_64`.
pub fn install_dir(sdk_root: &Path, sdk_path: &str) -> PathBuf {
    sdk_path.split(';').fold(sdk_root.to_path_buf(), |p, seg| p.join(seg))
}

/// Read `Pkg.Revision` from a package's `source.properties`.
pub fn parse_source_revision(props: &str) -> Option<String> {
    props.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "Pkg.Revision").then(|| v.trim().to_string())
    })
}

/// Installed revision of a package, if any.
pub fn installed_revision(sdk_root: &Path, sdk_path: &str) -> Option<String> {
    let props = fs::read_to_string(install_dir(sdk_root, sdk_path).join("source.properties")).ok()?;
    parse_source_revision(&props)
}

/// Hash stored in `<sdk>/licenses/<id>` once a license is accepted. This is
/// the format `sdkmanager` writes, so the tools agree on what was accepted.
pub fn license_hash(text: &str) -> String {
    hex::encode(Sha1::digest(text.as_bytes()))
}

pub fn license_file(sdk_root: &Path, id: &str) -> PathBuf {
    sdk_root.join("licenses").join(id)
}

pub fn is_license_accepted(sdk_root: &Path, id: &str, text: &str) -> bool {
    let h = license_hash(text);
    fs::read_to_string(license_file(sdk_root, id))
        .map(|s| s.lines().any(|l| l.trim() == h))
        .unwrap_or(false)
}

/// Record that the user accepted a license (called only after they click
/// Accept in the UI).
pub fn accept_license(sdk_root: &Path, id: &str, text: &str) -> io::Result<()> {
    if is_license_accepted(sdk_root, id, text) {
        return Ok(());
    }
    let f = license_file(sdk_root, id);
    fs::create_dir_all(f.parent().unwrap())?;
    let mut existing = fs::read_to_string(&f).unwrap_or_default();
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(&license_hash(text));
    existing.push('\n');
    fs::write(f, existing)
}

/// Unpack `zip_path` into `dest`, dropping the archive's single top-level
/// folder (`platform-tools/adb.exe` → `<dest>/adb.exe`). Entries that would
/// escape `dest` are rejected.
pub fn extract_stripped(zip_path: &Path, dest: &Path) -> Result<(), InstallError> {
    let mut zip = zip::ZipArchive::new(fs::File::open(zip_path)?)?;
    fs::create_dir_all(dest)?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            return Err(InstallError::Zip(zip::result::ZipError::InvalidArchive(
                "entry path escapes the archive".into(),
            )));
        };
        let stripped: PathBuf = rel.components().skip(1).collect();
        if stripped.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(&stripped);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut f = fs::File::create(&out)?;
            io::copy(&mut entry, &mut f)?;
        }
    }
    Ok(())
}

/// Download `url` to `dest`, checking size and SHA-1. Writes to `dest.part`
/// first so an interrupted download never looks complete.
pub async fn download(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    archive: &Archive,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), InstallError> {
    if let Some(p) = dest.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
    let part = dest.with_extension("part");
    let resp = client.get(url).send().await?.error_for_status()?;
    let total = resp.content_length().unwrap_or(archive.size);
    let mut file = tokio::fs::File::create(&part).await?;
    let mut hasher = Sha1::new();
    let mut done = 0u64;
    let mut stream = resp.bytes_stream();
    on_progress(0, total);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        on_progress(done, total);
    }
    file.flush().await?;
    drop(file);
    let actual = hex::encode(hasher.finalize());
    if actual != archive.sha1 {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(InstallError::Checksum {
            file: archive.url.clone(),
            expected: archive.sha1.clone(),
            actual,
        });
    }
    tokio::fs::rename(&part, dest).await?;
    Ok(())
}

/// Download and install one package. `base_url` is the manifest's folder
/// (see [`super::repo::base_of`]). The license must already be accepted.
pub async fn install(
    client: &reqwest::Client,
    sdk_root: &Path,
    downloads: &Path,
    base_url: &str,
    pkg: &Package,
    license_text: Option<&str>,
    mut on_progress: impl FnMut(Progress),
) -> Result<(), InstallError> {
    if let (Some(id), Some(text)) = (&pkg.license, license_text) {
        if !is_license_accepted(sdk_root, id, text) {
            return Err(InstallError::LicenseNotAccepted(id.clone()));
        }
    }
    let archive = pkg.windows_archive().ok_or_else(|| InstallError::NoArchive(pkg.path.clone()))?;
    let url = format!("{}/{}", base_url.trim_end_matches('/'), archive.url);
    let zip_path = downloads.join(&archive.url);

    let path = pkg.path.clone();
    let mut report = |phase, downloaded, total| {
        on_progress(Progress { path: path.clone(), phase, downloaded, total })
    };

    download(client, &url, &zip_path, archive, |d, t| report(Phase::Downloading, d, t)).await?;
    report(Phase::Extracting, archive.size, archive.size);

    let target = install_dir(sdk_root, &pkg.path);
    let zip_clone = zip_path.clone();
    tokio::task::spawn_blocking(move || replace_with_zip(&zip_clone, &target))
        .await
        .map_err(|e| io::Error::other(e.to_string()))??;
    let _ = tokio::fs::remove_file(&zip_path).await;

    report(Phase::Done, archive.size, archive.size);
    Ok(())
}

/// Extract next to the target, then swap it in, so a failed extract leaves
/// the previous install untouched.
fn replace_with_zip(zip_path: &Path, target: &Path) -> Result<(), InstallError> {
    let staging = target.with_extension("installing");
    let old = target.with_extension("old");
    let _ = fs::remove_dir_all(&staging);
    let _ = fs::remove_dir_all(&old);
    extract_stripped(zip_path, &staging)?;
    if target.exists() {
        fs::rename(target, &old)?;
    }
    fs::rename(&staging, target)?;
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip(path: &Path, entries: &[(&str, &str)]) {
        let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, body) in entries {
            if name.ends_with('/') {
                w.add_directory(*name, opts).unwrap();
            } else {
                w.start_file(*name, opts).unwrap();
                w.write_all(body.as_bytes()).unwrap();
            }
        }
        w.finish().unwrap();
    }

    #[test]
    fn install_dir_follows_sdk_layout() {
        let root = Path::new("sdk");
        assert_eq!(install_dir(root, "platform-tools"), Path::new("sdk/platform-tools"));
        assert_eq!(
            install_dir(root, "system-images;android-35;google_apis;x86_64"),
            Path::new("sdk/system-images/android-35/google_apis/x86_64")
        );
    }

    #[test]
    fn source_properties_revision() {
        let p = "Pkg.Desc=Android SDK Platform-Tools\nPkg.Revision=37.0.3\r\nPkg.Path=platform-tools\n";
        assert_eq!(parse_source_revision(p).as_deref(), Some("37.0.3"));
        assert_eq!(parse_source_revision("nothing"), None);
    }

    #[test]
    fn license_accept_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(!is_license_accepted(root, "android-sdk-license", "text A"));
        accept_license(root, "android-sdk-license", "text A").unwrap();
        accept_license(root, "android-sdk-license", "text A").unwrap(); // idempotent
        accept_license(root, "android-sdk-license", "text B").unwrap();
        assert!(is_license_accepted(root, "android-sdk-license", "text A"));
        assert!(is_license_accepted(root, "android-sdk-license", "text B"));
        let body = fs::read_to_string(license_file(root, "android-sdk-license")).unwrap();
        assert_eq!(body.lines().count(), 2);
        assert_eq!(license_hash("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn extract_strips_top_folder() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("pt.zip");
        make_zip(
            &z,
            &[
                ("platform-tools/", ""),
                ("platform-tools/adb.exe", "adb"),
                ("platform-tools/source.properties", "Pkg.Revision=37.0.3\n"),
                ("platform-tools/lib/x.dll", "x"),
            ],
        );
        let out = dir.path().join("sdk/platform-tools");
        extract_stripped(&z, &out).unwrap();
        assert_eq!(fs::read_to_string(out.join("adb.exe")).unwrap(), "adb");
        assert_eq!(fs::read_to_string(out.join("lib/x.dll")).unwrap(), "x");
        assert_eq!(installed_revision(&dir.path().join("sdk"), "platform-tools").as_deref(), Some("37.0.3"));
    }

    #[test]
    fn extract_rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("evil.zip");
        make_zip(&z, &[("../../evil.txt", "boom")]);
        assert!(extract_stripped(&z, &dir.path().join("out")).is_err());
        assert!(!dir.path().join("evil.txt").exists());
    }

    #[test]
    fn replace_swaps_in_new_version() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("emulator");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("stale.txt"), "old").unwrap();
        let z = dir.path().join("emu.zip");
        make_zip(&z, &[("emulator/emulator.exe", "new")]);
        replace_with_zip(&z, &target).unwrap();
        assert_eq!(fs::read_to_string(target.join("emulator.exe")).unwrap(), "new");
        assert!(!target.join("stale.txt").exists());
        assert!(!dir.path().join("emulator.old").exists());
    }
}
