//! Android SDK pieces (platform-tools, emulator, system images), installed
//! straight from Google's repository manifests on the user's PC. Nothing is
//! redistributed, and no Java or `sdkmanager` is needed.

pub mod install;
pub mod repo;

pub use install::{InstallError, Phase, Progress};
pub use repo::{Manifest, Package};

use serde::Serialize;
use std::path::Path;

/// SDK packages that M0 installs. System images come with M1.
pub const BASE_COMPONENTS: &[&str] = &["platform-tools", "emulator"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentStatus {
    pub path: String,
    pub display_name: String,
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub size: u64,
    pub license: Option<String>,
    pub update_available: bool,
}

/// Compare what is on disk with the newest stable version in the manifest.
pub fn status(sdk_root: &Path, manifest: &Manifest, paths: &[&str]) -> Vec<ComponentStatus> {
    paths
        .iter()
        .map(|&path| {
            let pkg = manifest.latest_stable(path);
            let installed = install::installed_revision(sdk_root, path);
            let latest = pkg.map(|p| p.revision.to_string());
            ComponentStatus {
                path: path.to_string(),
                display_name: pkg.map(|p| p.display_name.clone()).unwrap_or_else(|| path.to_string()),
                update_available: match (&installed, &latest) {
                    (None, Some(_)) => true,
                    (Some(i), Some(l)) => normalize(i) != normalize(l),
                    _ => false,
                },
                installed,
                latest,
                size: pkg.and_then(|p| p.windows_archive()).map(|a| a.size).unwrap_or(0),
                license: pkg.and_then(|p| p.license.clone()),
            }
        })
        .collect()
}

/// `source.properties` writes `37.0.3` or `36.6.11`, sometimes `30.0` for
/// `30.0.0`: compare as three numbers.
fn normalize(v: &str) -> (u32, u32, u32) {
    let mut it = v.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).map(|n| n.parse().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0))
}

pub async fn fetch_manifest(client: &reqwest::Client, url: &str) -> Result<Manifest, String> {
    let xml = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    repo::parse_manifest(&xml).map_err(|e| e.to_string())
}

pub type HttpClient = reqwest::Client;

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("DroidDeck/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("http client")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn status_reports_missing_and_outdated() {
        let m = repo::parse_manifest(repo::FIXTURE).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("emulator")).unwrap();
        fs::write(root.join("emulator/source.properties"), "Pkg.Revision=36.6.11\n").unwrap();

        let s = status(root, &m, BASE_COMPONENTS);
        assert_eq!(s[0].path, "platform-tools");
        assert_eq!(s[0].installed, None);
        assert_eq!(s[0].latest.as_deref(), Some("37.0.3"));
        assert!(s[0].update_available);
        assert_eq!(s[0].size, 8188601);
        assert_eq!(s[0].license.as_deref(), Some("android-sdk-license"));

        assert_eq!(s[1].installed.as_deref(), Some("36.6.11"));
        assert!(!s[1].update_available);
    }

    #[test]
    fn version_normalization() {
        assert_eq!(normalize("30.0"), (30, 0, 0));
        assert_eq!(normalize("36.6.11"), (36, 6, 11));
        assert_eq!(normalize("37.0.0 rc2"), (37, 0, 0));
    }
}
