//! Root toggle.
//!
//! * **Google APIs images** are userdebug builds: `adb root` restarts adbd as
//!   root. Root on = DroidDeck runs `adb root` after each boot.
//! * **Google Play images** are user builds, so root needs Magisk. The phone's
//!   ramdisk is patched *inside the running emulator* with Magisk's own
//!   `magiskboot` (the rootAVD approach, following Magisk's `boot_patch.sh`),
//!   pulled back to `instances/<id>/root/ramdisk-magisk.img`, and the phone is
//!   booted with `-ramdisk <that file>`. Root off = boot without it. The shared
//!   system image is never changed.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RootMethod {
    AdbRoot,
    Magisk,
}

/// Which root method an image needs.
pub fn method_for_image(image_path: &str) -> RootMethod {
    if image_path.split(';').nth(2) == Some("google_apis_playstore") {
        RootMethod::Magisk
    } else {
        RootMethod::AdbRoot
    }
}

/// Per-instance root files.
pub fn root_dir(instance_dir: &Path) -> PathBuf {
    instance_dir.join("root")
}

pub fn patched_ramdisk(instance_dir: &Path) -> PathBuf {
    root_dir(instance_dir).join("ramdisk-magisk.img")
}

pub const MAGISK_PACKAGE: &str = "com.topjohnwu.magisk";
pub const MAGISK_RELEASE_API: &str = "https://api.github.com/repos/topjohnwu/Magisk/releases/latest";

/// Folder on the phone where the patch runs (the shell user can execute here).
pub const DEVICE_DIR: &str = "/data/local/tmp/droiddeck-root";

/// Binaries the patch needs, as `(path inside the APK, name on the device)`.
pub const MAGISK_BINARIES: &[(&str, &str)] = &[
    ("lib/x86_64/libmagiskboot.so", "magiskboot"),
    ("lib/x86_64/libmagiskinit.so", "magiskinit"),
    ("lib/x86_64/libmagisk.so", "magisk"),
    ("lib/x86_64/libinit-ld.so", "init-ld"),
];

/// From GitHub's "latest release" JSON: `(tag, download URL)` of the
/// `Magisk-v*.apk` asset (not `app-debug.apk`).
pub fn parse_magisk_release(json: &str) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let tag = v["tag_name"].as_str()?.to_string();
    let url = v["assets"].as_array()?.iter().find_map(|a| {
        let name = a["name"].as_str()?;
        (name.starts_with("Magisk-") && name.ends_with(".apk")).then(|| a["browser_download_url"].as_str())?
    })?;
    Some((tag, url.to_string()))
}

/// Download the latest Magisk APK into `dir` once and reuse it afterwards.
pub async fn fetch_magisk(client: &reqwest::Client, dir: &Path) -> std::result::Result<PathBuf, String> {
    let apk = dir.join("Magisk.apk");
    if apk.exists() {
        return Ok(apk);
    }
    let json = client
        .get(MAGISK_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not look up Magisk: {e}"))?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    let (_tag, url) = parse_magisk_release(&json).ok_or("No Magisk APK in the latest release")?;
    let bytes = client
        .get(&url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not download Magisk: {e}"))?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let part = apk.with_extension("part");
    fs::write(&part, &bytes).map_err(|e| e.to_string())?;
    // Must be a readable APK with the binaries we need.
    extract_magisk_binaries(&part, &dir.join("check")).map_err(|e| e.to_string())?;
    let _ = fs::remove_dir_all(dir.join("check"));
    fs::rename(&part, &apk).map_err(|e| e.to_string())?;
    Ok(apk)
}

/// Copy the x86_64 Magisk binaries out of the APK into `out`.
pub fn extract_magisk_binaries(apk: &Path, out: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(fs::File::open(apk)?)
        .map_err(|e| Error::Engine(format!("Magisk APK is unreadable: {e}")))?;
    fs::create_dir_all(out)?;
    for (inner, name) in MAGISK_BINARIES {
        let mut entry = zip
            .by_name(inner)
            .map_err(|_| Error::Engine(format!("Magisk APK has no {inner}; this Magisk version is not supported")))?;
        let mut f = fs::File::create(out.join(name))?;
        io::copy(&mut entry, &mut f)?;
    }
    Ok(())
}

/// Shell script run on the phone (as the shell user) in [`DEVICE_DIR`], next
/// to `ramdisk.img` and the binaries. Mirrors Magisk's `boot_patch.sh`
/// ramdisk section for a bare ramdisk. Prints `DD_RESULT=ok` at the end, or
/// `DD_RESULT=<reason>` on failure.
pub fn patch_script() -> String {
    format!(
        r#"cd {DEVICE_DIR} || {{ echo DD_RESULT=nodir; exit 1; }}
chmod 0755 magiskboot magiskinit magisk init-ld
rm -f ramdisk.cpio ramdisk.cpio.orig config *.xz ramdisk-magisk.img
FMT=$(./magiskboot decompress ramdisk.img ramdisk.cpio 2>&1 | sed -n 's/.*Detected format: \[\(.*\)\].*/\1/p')
[ -f ramdisk.cpio ] || {{ echo DD_RESULT=decompress; exit 1; }}
./magiskboot cpio ramdisk.cpio test
case $? in
  0) cp -f ramdisk.cpio ramdisk.cpio.orig ;;
  1) ./magiskboot cpio ramdisk.cpio restore; cp -f ramdisk.cpio ramdisk.cpio.orig ;;
  *) echo DD_RESULT=unsupported; exit 1 ;;
esac
./magiskboot compress=xz magisk magisk.xz || {{ echo DD_RESULT=xz; exit 1; }}
./magiskboot compress=xz init-ld init-ld.xz || {{ echo DD_RESULT=xz; exit 1; }}
printf 'KEEPVERITY=true\nKEEPFORCEENCRYPT=true\nRECOVERYMODE=false\nVENDORBOOT=false\n' > config
./magiskboot cpio ramdisk.cpio \
  "add 0750 init magiskinit" \
  "mkdir 0750 overlay.d" \
  "mkdir 0750 overlay.d/sbin" \
  "add 0644 overlay.d/sbin/magisk.xz magisk.xz" \
  "add 0644 overlay.d/sbin/init-ld.xz init-ld.xz" \
  "patch" \
  "backup ramdisk.cpio.orig" \
  "mkdir 000 .backup" \
  "add 000 .backup/.magisk config" || {{ echo DD_RESULT=patch; exit 1; }}
if [ -n "$FMT" ] && [ "$FMT" != "raw" ]; then
  ./magiskboot compress=$FMT ramdisk.cpio ramdisk-magisk.img || {{ echo DD_RESULT=compress; exit 1; }}
else
  cp -f ramdisk.cpio ramdisk-magisk.img
fi
echo DD_FORMAT=$FMT
echo DD_RESULT=ok
"#
    )
}

/// Read the script's result line.
pub fn parse_patch_result(out: &str) -> std::result::Result<(), String> {
    match out.lines().rev().find_map(|l| l.trim().strip_prefix("DD_RESULT=")) {
        Some("ok") => Ok(()),
        Some(reason) => Err(format!("Magisk patch failed at step: {reason}")),
        None => Err("Magisk patch gave no result".into()),
    }
}

/// `adb install` prints `Success` or `Failure [INSTALL_FAILED_…: details]`.
pub fn parse_install_result(out: &str) -> std::result::Result<(), String> {
    if out.lines().any(|l| l.trim() == "Success") {
        return Ok(());
    }
    let reason = out
        .lines()
        .find_map(|l| {
            let l = l.trim();
            let i = l.find("Failure [")?;
            Some(l[i + 9..].trim_end_matches(']').to_string())
        })
        .or_else(|| out.lines().rev().map(str::trim).find(|l| !l.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "no output from adb".into());
    Err(friendly_install_error(&reason))
}

fn friendly_install_error(reason: &str) -> String {
    let hint = if reason.contains("INSTALL_FAILED_NO_MATCHING_ABIS") {
        " The app has no build for this phone's CPU."
    } else if reason.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE") {
        " An app with the same name but a different signature is already installed; uninstall it first."
    } else if reason.contains("INSTALL_FAILED_OLDER_SDK") {
        " The app needs a newer Android version."
    } else if reason.contains("INSTALL_FAILED_INSUFFICIENT_STORAGE") {
        " The phone is out of storage."
    } else if reason.contains("INSTALL_PARSE_FAILED") {
        " The file is not a valid APK (split APKs are not supported yet)."
    } else {
        ""
    };
    format!("{reason}.{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn method_depends_on_image_tag() {
        assert_eq!(method_for_image("system-images;android-34;google_apis_playstore;x86_64"), RootMethod::Magisk);
        assert_eq!(method_for_image("system-images;android-34;google_apis;x86_64"), RootMethod::AdbRoot);
    }

    #[test]
    fn picks_release_apk_not_debug() {
        let json = r#"{"tag_name":"v31.1","assets":[
            {"name":"app-debug.apk","browser_download_url":"https://x/app-debug.apk"},
            {"name":"Magisk-v31.1.apk","browser_download_url":"https://x/Magisk-v31.1.apk"}]}"#;
        assert_eq!(
            parse_magisk_release(json),
            Some(("v31.1".into(), "https://x/Magisk-v31.1.apk".into()))
        );
        assert_eq!(parse_magisk_release(r#"{"tag_name":"v1","assets":[]}"#), None);
        assert_eq!(parse_magisk_release("not json"), None);
    }

    #[test]
    fn extracts_binaries_and_reports_missing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let apk = dir.path().join("m.apk");
        let mut w = zip::ZipWriter::new(fs::File::create(&apk).unwrap());
        for (inner, _) in MAGISK_BINARIES {
            w.start_file(*inner, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(inner.as_bytes()).unwrap();
        }
        w.finish().unwrap();
        extract_magisk_binaries(&apk, &dir.path().join("out")).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("out/magiskboot")).unwrap(), "lib/x86_64/libmagiskboot.so");

        let bad = dir.path().join("bad.apk");
        let mut w = zip::ZipWriter::new(fs::File::create(&bad).unwrap());
        w.start_file("x", zip::write::SimpleFileOptions::default()).unwrap();
        w.finish().unwrap();
        assert!(extract_magisk_binaries(&bad, &dir.path().join("out2")).is_err());
    }

    #[test]
    fn script_follows_boot_patch_sh() {
        let s = patch_script();
        assert!(s.contains(DEVICE_DIR));
        assert!(s.contains(r#""add 0750 init magiskinit""#));
        assert!(s.contains(r#""add 0644 overlay.d/sbin/init-ld.xz init-ld.xz""#));
        assert!(s.contains(r#""backup ramdisk.cpio.orig""#));
        assert!(s.contains("compress=$FMT ramdisk.cpio ramdisk-magisk.img"));
        assert!(s.trim_end().ends_with("echo DD_RESULT=ok"));
        assert!(!s.contains('\r'));
    }

    #[test]
    fn patch_result() {
        assert!(parse_patch_result("Detected format: [lz4_legacy]\nDD_FORMAT=lz4_legacy\nDD_RESULT=ok\n").is_ok());
        assert_eq!(parse_patch_result("DD_RESULT=patch").unwrap_err(), "Magisk patch failed at step: patch");
        assert!(parse_patch_result("").is_err());
    }

    #[test]
    fn install_result() {
        assert!(parse_install_result("Performing Streamed Install\nSuccess\n").is_ok());
        let e = parse_install_result("Performing Streamed Install\nadb: failed to install x.apk: Failure [INSTALL_FAILED_NO_MATCHING_ABIS: Failed to extract native libraries, res=-113]\n").unwrap_err();
        assert!(e.starts_with("INSTALL_FAILED_NO_MATCHING_ABIS"), "{e}");
        assert!(e.contains("CPU"));
        assert_eq!(parse_install_result("adb: device offline\n").unwrap_err(), "adb: device offline.");
    }
}
