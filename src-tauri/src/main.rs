// Thin Tauri layer: every command delegates to droiddeck-core.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use droiddeck_core::engine::google::{self, ImageOption, SCREEN_PRESETS};
use droiddeck_core::instances::{InstanceConfig, NewInstance};
use droiddeck_core::manager::InstanceView;
use droiddeck_core::{prereq, sdk, Manager, Paths};
use serde::Serialize;
use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;
use tauri::{Emitter, State};
use tokio::sync::Mutex;

/// Image tags DroidDeck offers.
const IMAGE_TAGS: &[&str] = &["google_apis_playstore", "google_apis"];

struct AppState {
    paths: Paths,
    http: sdk::HttpClient,
    /// Parsed manifests by URL.
    manifests: Mutex<HashMap<String, sdk::Manifest>>,
    manager: Arc<Manager>,
    /// One download at a time.
    install_lock: Mutex<()>,
}

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

async fn manifest(state: &AppState, url: &str, refresh: bool) -> CmdResult<sdk::Manifest> {
    let mut cache = state.manifests.lock().await;
    if refresh || !cache.contains_key(url) {
        let m = sdk::fetch_manifest(&state.http, url).await?;
        cache.insert(url.to_string(), m);
    }
    Ok(cache[url].clone())
}

/// Run blocking manager work off the async runtime.
async fn blocking<T: Send + 'static>(
    state: &AppState,
    f: impl FnOnce(&Manager) -> droiddeck_core::Result<T> + Send + 'static,
) -> CmdResult<T> {
    let m = state.manager.clone();
    tokio::task::spawn_blocking(move || f(&m)).await.map_err(err)?.map_err(err)
}

// ---------- Setup ----------

#[tauri::command]
async fn prereq_check(state: State<'_, AppState>) -> CmdResult<prereq::Report> {
    let drive = state.paths.drive_letter().unwrap_or('C');
    tokio::task::spawn_blocking(move || prereq::run(drive)).await.map_err(err)?.map_err(err)
}

#[tauri::command]
fn enable_whpx() -> CmdResult<()> {
    let (prog, args) = prereq::enable_whpx_command();
    let mut cmd = Command::new(prog);
    cmd.args(args);
    prereq::hide_console(&mut cmd);
    cmd.spawn().map(|_| ()).map_err(err)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LicenseView {
    id: String,
    text: String,
    accepted: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SdkView {
    sdk_root: String,
    components: Vec<sdk::ComponentStatus>,
    licenses: Vec<LicenseView>,
}

fn license_views(root: &std::path::Path, ids: impl IntoIterator<Item = String>, manifests: &[&sdk::Manifest]) -> Vec<LicenseView> {
    let mut ids: Vec<String> = ids.into_iter().collect();
    ids.sort();
    ids.dedup();
    ids.into_iter()
        .filter_map(|id| {
            let text = manifests.iter().find_map(|m| m.license_text(&id))?.to_string();
            let accepted = sdk::install::is_license_accepted(root, &id, &text);
            Some(LicenseView { id, text, accepted })
        })
        .collect()
}

#[tauri::command]
async fn sdk_status(state: State<'_, AppState>, refresh: Option<bool>) -> CmdResult<SdkView> {
    let m = manifest(&state, &sdk::repo::main_manifest_url(), refresh.unwrap_or(false)).await?;
    let root = state.paths.sdk_root();
    let components = sdk::status(&root, &m, sdk::BASE_COMPONENTS);
    let licenses = license_views(&root, components.iter().filter_map(|c| c.license.clone()), &[&m]);
    Ok(SdkView { sdk_root: root.display().to_string(), components, licenses })
}

#[tauri::command]
async fn sdk_accept_license(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let cache = state.manifests.lock().await;
    let text = cache.values().find_map(|m| m.license_text(&id)).ok_or_else(|| format!("unknown license {id}"))?;
    sdk::install::accept_license(&state.paths.sdk_root(), &id, text).map_err(err)
}

async fn install_package(
    app: &tauri::AppHandle,
    state: &AppState,
    manifest_url: &str,
    path: &str,
) -> CmdResult<()> {
    let m = manifest(state, manifest_url, false).await?;
    let pkg = m.latest_stable(path).ok_or_else(|| format!("{path} not found"))?;
    let license = pkg.license.as_deref().and_then(|id| m.license_text(id));
    let mut last_pct = u64::MAX;
    sdk::install::install(
        &state.http,
        &state.paths.sdk_root(),
        &state.paths.downloads(),
        sdk::repo::base_of(manifest_url),
        pkg,
        license,
        |p| {
            // Throttle to whole percents so the UI isn't flooded.
            let pct = (p.downloaded * 100).checked_div(p.total).unwrap_or(0);
            if pct != last_pct || p.phase != sdk::Phase::Downloading {
                last_pct = pct;
                let _ = app.emit("sdk-progress", &p);
            }
        },
    )
    .await
    .map_err(err)
}

/// Install every base component that is missing or outdated. Progress goes
/// out as `sdk-progress` events.
#[tauri::command]
async fn sdk_install(app: tauri::AppHandle, state: State<'_, AppState>) -> CmdResult<()> {
    let _guard = state.install_lock.lock().await;
    let url = sdk::repo::main_manifest_url();
    let m = manifest(&state, &url, false).await?;
    for c in sdk::status(&state.paths.sdk_root(), &m, sdk::BASE_COMPONENTS) {
        if c.update_available {
            install_package(&app, &state, &url, &c.path).await?;
        }
    }
    Ok(())
}

// ---------- Phones ----------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ScreenPreset {
    label: &'static str,
    width: u32,
    height: u32,
    dpi: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CatalogView {
    tools_ready: bool,
    images: Vec<ImageOption>,
    licenses: Vec<LicenseView>,
    presets: Vec<ScreenPreset>,
    /// Logical cores and RAM, to size the sliders.
    max_cores: u32,
}

#[tauri::command]
async fn image_catalog(state: State<'_, AppState>, refresh: Option<bool>) -> CmdResult<CatalogView> {
    let mut manifests = Vec::new();
    for tag in IMAGE_TAGS {
        manifests.push(manifest(&state, &sdk::repo::sysimg_manifest_url(tag), refresh.unwrap_or(false)).await?);
    }
    let refs: Vec<&sdk::Manifest> = manifests.iter().collect();
    let root = state.paths.sdk_root();
    let images = google::image_options(&root, &refs);
    let licenses = license_views(&root, images.iter().filter_map(|i| i.license.clone()), &refs);
    let tools_ready = ["platform-tools", "emulator"]
        .iter()
        .all(|p| sdk::install::installed_revision(&root, p).is_some());
    Ok(CatalogView {
        tools_ready,
        images,
        licenses,
        presets: SCREEN_PRESETS
            .iter()
            .map(|&(label, width, height, dpi)| ScreenPreset { label, width, height, dpi })
            .collect(),
        max_cores: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(4),
    })
}

#[tauri::command]
async fn image_install(app: tauri::AppHandle, state: State<'_, AppState>, path: String) -> CmdResult<()> {
    let _guard = state.install_lock.lock().await;
    if sdk::install::installed_revision(&state.paths.sdk_root(), &path).is_some() {
        return Ok(());
    }
    let image = google::ImageRef::parse(&path).ok_or_else(|| format!("unknown image {path}"))?;
    install_package(&app, &state, &sdk::repo::sysimg_manifest_url(&image.tag), &path).await
}

#[tauri::command]
async fn instances_list(state: State<'_, AppState>) -> CmdResult<Vec<InstanceView>> {
    blocking(&state, |m| Ok(m.list())).await
}

#[tauri::command]
async fn instance_create(state: State<'_, AppState>, new: NewInstance) -> CmdResult<InstanceConfig> {
    blocking(&state, move |m| m.create(new)).await
}

#[tauri::command]
async fn instance_start(state: State<'_, AppState>, id: String) -> CmdResult<u16> {
    blocking(&state, move |m| m.start(&id)).await
}

#[tauri::command]
async fn instance_stop(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    blocking(&state, move |m| m.stop(&id)).await
}

#[tauri::command]
async fn instance_delete(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    blocking(&state, move |m| m.delete(&id)).await
}

fn main() {
    let paths = Paths::from_env().expect("LOCALAPPDATA is not set");
    let manager = Arc::new(Manager::new(paths.clone()));
    tauri::Builder::default()
        .manage(AppState {
            paths,
            http: sdk::http_client(),
            manifests: Mutex::new(HashMap::new()),
            manager,
            install_lock: Mutex::new(()),
        })
        .invoke_handler(tauri::generate_handler![
            prereq_check,
            enable_whpx,
            sdk_status,
            sdk_accept_license,
            sdk_install,
            image_catalog,
            image_install,
            instances_list,
            instance_create,
            instance_start,
            instance_stop,
            instance_delete
        ])
        .run(tauri::generate_context!())
        .expect("error while running DroidDeck");
}
