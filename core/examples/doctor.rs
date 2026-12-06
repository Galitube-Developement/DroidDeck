//! `cargo run -p droiddeck-core --example doctor`: prints the system check and
//! the SDK status against Google's live manifest, without the UI.
use droiddeck_core::{prereq, sdk, Paths};

#[tokio::main]
async fn main() {
    let paths = Paths::from_env().unwrap_or_else(|| Paths::new("DroidDeck"));
    match prereq::run(paths.drive_letter().unwrap_or('C')) {
        Ok(r) => {
            println!("ready: {}  cpu: {:?}  os: {:?}", r.ready, r.cpu_name, r.os_caption);
            for c in r.checks {
                println!("  [{:?}] {}: {}", c.status, c.title, c.detail);
            }
        }
        Err(e) => println!("probe failed: {e}"),
    }
    let client = sdk::http_client();
    match sdk::fetch_manifest(&client, &sdk::repo::main_manifest_url()).await {
        Ok(m) => {
            println!("manifest: {} packages", m.packages.len());
            for c in sdk::status(&paths.sdk_root(), &m, sdk::BASE_COMPONENTS) {
                println!("  {} installed={:?} latest={:?} size={} update={}", c.path, c.installed, c.latest, c.size, c.update_available);
            }
            if let Some(p) = m.latest_stable("emulator") {
                println!("  emulator archive: {:?}", p.windows_archive().map(|a| &a.url));
            }
        }
        Err(e) => println!("manifest failed: {e}"),
    }

    // `--try-install <dir>`: test the download/verify/unpack pipeline for
    // platform-tools into a throwaway SDK root (license check skipped there).
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--try-install") {
        let root = std::path::PathBuf::from(&args[i + 1]);
        let m = sdk::fetch_manifest(&client, &sdk::repo::main_manifest_url()).await.unwrap();
        let pkg = m.latest_stable("platform-tools").unwrap();
        let url = sdk::repo::main_manifest_url();
        let base = sdk::repo::base_of(&url);
        let res = sdk::install::install(&client, &root, &root.join("downloads"), base, pkg, None, |p| {
            if p.phase != sdk::Phase::Downloading {
                println!("  {:?} {}", p.phase, p.path);
            }
        })
        .await;
        println!("install: {res:?}, installed now: {:?}", sdk::install::installed_revision(&root, "platform-tools"));
    }
}
