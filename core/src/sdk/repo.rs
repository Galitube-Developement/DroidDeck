//! Parser for Google's SDK repository manifests (`repository2-3.xml`,
//! `sys-img/<tag>/sys-img2-3.xml`). Installing straight from these manifests
//! means users need no Java and no `sdkmanager`.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

pub const REPO_BASE: &str = "https://dl.google.com/android/repository/";

/// Main manifest: platform-tools, emulator, cmdline-tools, ...
pub fn main_manifest_url() -> String {
    format!("{REPO_BASE}repository2-3.xml")
}

/// System-image manifest for a tag such as `google_apis` or `google_apis_playstore`.
pub fn sysimg_manifest_url(tag: &str) -> String {
    format!("{REPO_BASE}sys-img/{tag}/sys-img2-3.xml")
}

/// Base URL that archive file names in a manifest are relative to.
pub fn base_of(manifest_url: &str) -> &str {
    manifest_url.rsplit_once('/').map(|(b, _)| b).unwrap_or(manifest_url)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub major: u32,
    pub minor: u32,
    pub micro: u32,
    /// Preview number; `None` for final releases (which sort above previews).
    pub preview: Option<u32>,
}

impl Ord for Revision {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.major, self.minor, self.micro)
            .cmp(&(o.major, o.minor, o.micro))
            .then_with(|| match (self.preview, o.preview) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(&b),
            })
    }
}
impl PartialOrd for Revision {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl std::fmt::Display for Revision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.micro)?;
        if let Some(p) = self.preview {
            write!(f, " rc{p}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Archive {
    pub url: String,
    pub size: u64,
    pub sha1: String,
    pub host_os: Option<String>,
    pub host_arch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    /// SDK path, e.g. `platform-tools` or `system-images;android-35;google_apis;x86_64`.
    pub path: String,
    pub display_name: String,
    pub revision: Revision,
    /// Channel name: `stable`, `beta`, `dev` or `canary`.
    pub channel: String,
    pub license: Option<String>,
    pub archives: Vec<Archive>,
    pub api_level: Option<u32>,
    pub abi: Option<String>,
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub packages: Vec<Package>,
    /// `(id, text)` for each license the manifest declares.
    pub licenses: Vec<(String, String)>,
}

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("invalid XML: {0}")]
    Xml(#[from] roxmltree::Error),
}

fn child<'a>(n: roxmltree::Node<'a, 'a>, name: &str) -> Option<roxmltree::Node<'a, 'a>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn text_of(n: roxmltree::Node, name: &str) -> Option<String> {
    child(n, name).and_then(|c| c.text()).map(|t| t.trim().to_string())
}

fn num_of(n: roxmltree::Node, name: &str) -> Option<u32> {
    text_of(n, name).and_then(|t| t.parse().ok())
}

pub fn parse_manifest(xml: &str) -> Result<Manifest, ManifestError> {
    let doc = roxmltree::Document::parse(xml)?;
    let root = doc.root_element();

    let channels: Vec<(String, String)> = root
        .children()
        .filter(|c| c.is_element() && c.tag_name().name() == "channel")
        .filter_map(|c| Some((c.attribute("id")?.to_string(), c.text()?.trim().to_string())))
        .collect();
    let channel_name = |id: &str| {
        channels
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| id.to_string())
    };

    let licenses = root
        .children()
        .filter(|c| c.is_element() && c.tag_name().name() == "license")
        .filter_map(|c| Some((c.attribute("id")?.to_string(), c.text().unwrap_or("").to_string())))
        .collect();

    let mut packages = Vec::new();
    for p in root.children().filter(|c| c.is_element() && c.tag_name().name() == "remotePackage") {
        let Some(path) = p.attribute("path") else { continue };
        let revision = child(p, "revision")
            .map(|r| Revision {
                major: num_of(r, "major").unwrap_or(0),
                minor: num_of(r, "minor").unwrap_or(0),
                micro: num_of(r, "micro").unwrap_or(0),
                preview: num_of(r, "preview"),
            })
            .unwrap_or_default();
        let channel = child(p, "channelRef")
            .and_then(|c| c.attribute("ref"))
            .map(channel_name)
            .unwrap_or_else(|| "stable".into());
        let archives = child(p, "archives")
            .map(|a| {
                a.children()
                    .filter(|c| c.is_element() && c.tag_name().name() == "archive")
                    .filter_map(|arc| {
                        let complete = child(arc, "complete")?;
                        Some(Archive {
                            url: text_of(complete, "url")?,
                            size: text_of(complete, "size").and_then(|s| s.parse().ok()).unwrap_or(0),
                            sha1: text_of(complete, "checksum")?.to_ascii_lowercase(),
                            host_os: text_of(arc, "host-os"),
                            host_arch: text_of(arc, "host-arch"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let details = child(p, "type-details");
        packages.push(Package {
            path: path.to_string(),
            display_name: text_of(p, "display-name").unwrap_or_else(|| path.to_string()),
            revision,
            channel,
            license: child(p, "uses-license").and_then(|l| l.attribute("ref")).map(str::to_string),
            archives,
            api_level: details.and_then(|d| num_of(d, "api-level")),
            abi: details.and_then(|d| text_of(d, "abi")),
            tag: details.and_then(|d| child(d, "tag")).and_then(|t| text_of(t, "id")),
        });
    }
    Ok(Manifest { packages, licenses })
}

impl Manifest {
    /// Newest stable package with exactly this path.
    pub fn latest_stable(&self, path: &str) -> Option<&Package> {
        self.packages
            .iter()
            .filter(|p| p.path == path && p.channel == "stable")
            .max_by_key(|p| p.revision)
    }

    /// Stable x86_64 system images, newest API first.
    pub fn system_images(&self) -> Vec<&Package> {
        let mut v: Vec<&Package> = self
            .packages
            .iter()
            .filter(|p| p.path.starts_with("system-images;") && p.channel == "stable")
            .filter(|p| p.abi.as_deref() == Some("x86_64"))
            .collect();
        v.sort_by(|a, b| b.api_level.cmp(&a.api_level).then(b.revision.cmp(&a.revision)));
        v
    }

    pub fn license_text(&self, id: &str) -> Option<&str> {
        self.licenses.iter().find(|(i, _)| i == id).map(|(_, t)| t.as_str())
    }
}

impl Package {
    /// The archive for Windows x64. Archives without host-os (system images)
    /// match every host.
    pub fn windows_archive(&self) -> Option<&Archive> {
        let os_ok = |a: &&Archive| a.host_os.as_deref().is_none_or(|o| o == "windows");
        let arch_ok = |a: &&Archive| a.host_arch.as_deref().is_none_or(|h| h == "x64" || h == "x86_64");
        self.archives.iter().filter(os_ok).find(arch_ok)
    }
}

#[cfg(test)]
pub(crate) const FIXTURE: &str = r#"<?xml version='1.0' encoding='utf-8'?>
<sdk:sdk-repository xmlns:sdk="http://schemas.android.com/sdk/android/repo/repository2/03" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <license id="android-sdk-license" type="text">Terms and Conditions
Be nice.</license>
  <channel id="channel-0">stable</channel>
  <channel id="channel-2">dev</channel>
  <remotePackage path="platform-tools">
    <revision><major>37</major><minor>0</minor><micro>3</micro></revision>
    <display-name>Android SDK Platform-Tools</display-name>
    <uses-license ref="android-sdk-license"/>
    <channelRef ref="channel-0"/>
    <archives>
      <archive><complete><size>9571024</size><checksum type="sha1">E1579B288A7AE4E9BC28DEDEC6A154D78B3C04ED</checksum><url>platform-tools_r37.0.3-linux.zip</url></complete><host-os>linux</host-os></archive>
      <archive><complete><size>8188601</size><checksum type="sha1">7fea85bc18d0480bc81d3603952d666f49496e5a</checksum><url>platform-tools_r37.0.3-win.zip</url></complete><host-os>windows</host-os></archive>
    </archives>
  </remotePackage>
  <remotePackage path="emulator">
    <revision><major>37</major><minor>1</minor><micro>0</micro></revision>
    <display-name>Android Emulator</display-name>
    <channelRef ref="channel-2"/>
    <archives>
      <archive><complete><size>1</size><checksum>aa</checksum><url>emulator-dev.zip</url></complete><host-os>windows</host-os><host-arch>x64</host-arch></archive>
    </archives>
  </remotePackage>
  <remotePackage path="emulator">
    <revision><major>36</major><minor>6</minor><micro>11</micro></revision>
    <display-name>Android Emulator</display-name>
    <channelRef ref="channel-0"/>
    <archives>
      <archive><complete><size>2</size><checksum>bb</checksum><url>emulator_windows_aarch64.zip</url></complete><host-os>windows</host-os><host-arch>aarch64</host-arch></archive>
      <archive><complete><size>3</size><checksum>cc</checksum><url>emulator_windows_x64.zip</url></complete><host-os>windows</host-os><host-arch>x64</host-arch></archive>
    </archives>
  </remotePackage>
  <remotePackage path="emulator">
    <revision><major>35</major><minor>1</minor><micro>0</micro></revision>
    <display-name>Android Emulator</display-name>
    <channelRef ref="channel-0"/>
    <archives><archive><complete><size>4</size><checksum>dd</checksum><url>old.zip</url></complete><host-os>windows</host-os></archive></archives>
  </remotePackage>
  <remotePackage path="system-images;android-35;google_apis_playstore;x86_64">
    <type-details xsi:type="sys-img:sysImgDetailsType">
      <api-level>35</api-level>
      <tag><id>google_apis_playstore</id><display>Google Play</display></tag>
      <abi>x86_64</abi>
    </type-details>
    <revision><major>9</major></revision>
    <display-name>Google Play Intel x86_64 Atom System Image</display-name>
    <uses-license ref="android-sdk-license"/>
    <channelRef ref="channel-0"/>
    <archives><archive><complete><size>1762061559</size><checksum type="sha1">2f0054868e6aab3c098acd3decba17a82aed4176</checksum><url>x86_64-35_r09.zip</url></complete></archive></archives>
  </remotePackage>
  <remotePackage path="system-images;android-35;google_apis_playstore;arm64-v8a">
    <type-details><api-level>35</api-level><abi>arm64-v8a</abi></type-details>
    <revision><major>9</major></revision>
    <channelRef ref="channel-0"/>
    <archives><archive><complete><size>1</size><checksum>ee</checksum><url>arm.zip</url></complete></archive></archives>
  </remotePackage>
  <remotePackage path="system-images;android-33;google_apis_playstore;x86_64">
    <type-details><api-level>33</api-level><abi>x86_64</abi></type-details>
    <revision><major>7</major></revision>
    <channelRef ref="channel-0"/>
    <archives><archive><complete><size>1</size><checksum>ff</checksum><url>x86_64-33_r07.zip</url></complete></archive></archives>
  </remotePackage>
</sdk:sdk-repository>"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn m() -> Manifest {
        parse_manifest(FIXTURE).unwrap()
    }

    #[test]
    fn parses_packages_and_licenses() {
        let m = m();
        assert_eq!(m.packages.len(), 7);
        assert!(m.license_text("android-sdk-license").unwrap().contains("Be nice."));
        let pt = m.latest_stable("platform-tools").unwrap();
        assert_eq!(pt.revision.to_string(), "37.0.3");
        assert_eq!(pt.license.as_deref(), Some("android-sdk-license"));
        let win = pt.windows_archive().unwrap();
        assert_eq!(win.url, "platform-tools_r37.0.3-win.zip");
        assert_eq!(win.size, 8188601);
    }

    #[test]
    fn checksum_is_lowercased() {
        let m = m();
        let linux = &m.latest_stable("platform-tools").unwrap().archives[0];
        assert_eq!(linux.sha1, "e1579b288a7ae4e9bc28dedec6a154d78b3c04ed");
    }

    #[test]
    fn picks_newest_stable_emulator_and_x64_archive() {
        let m = m();
        let e = m.latest_stable("emulator").unwrap();
        assert_eq!(e.channel, "stable");
        assert_eq!(e.revision.to_string(), "36.6.11");
        assert_eq!(e.windows_archive().unwrap().url, "emulator_windows_x64.zip");
    }

    #[test]
    fn system_images_are_x86_64_newest_first() {
        let m = m();
        let imgs = m.system_images();
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[0].api_level, Some(35));
        assert_eq!(imgs[0].tag.as_deref(), Some("google_apis_playstore"));
        assert_eq!(imgs[1].api_level, Some(33));
        // System images have no host-os: any host matches.
        assert_eq!(imgs[0].windows_archive().unwrap().url, "x86_64-35_r09.zip");
    }

    #[test]
    fn revision_ordering_puts_previews_below_release() {
        let r = |a, b, c, p| Revision { major: a, minor: b, micro: c, preview: p };
        assert!(r(36, 6, 11, None) > r(36, 6, 11, Some(2)));
        assert!(r(36, 6, 11, Some(3)) > r(36, 6, 11, Some(2)));
        assert!(r(37, 0, 0, Some(1)) > r(36, 9, 9, None));
    }

    #[test]
    fn urls() {
        assert_eq!(base_of(&main_manifest_url()), "https://dl.google.com/android/repository");
        assert_eq!(
            base_of(&sysimg_manifest_url("google_apis")),
            "https://dl.google.com/android/repository/sys-img/google_apis"
        );
    }

    #[test]
    fn bad_xml_is_an_error() {
        assert!(parse_manifest("<not closed").is_err());
    }
}
