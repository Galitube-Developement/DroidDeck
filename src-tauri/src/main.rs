// Thin Tauri layer: every command delegates to droiddeck-core.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use droiddeck_core::{prereq, sdk, Paths};
use serde::Serialize;
use std::process::Command;
use tauri::{Emitter, State};
use tokio::sync::Mutex;

struct AppState {
    paths: Paths,
    http: sdk::HttpClient,
    manifest: Mutex<Option<sdk::Manifest>>,
}

type CmdResult<T> = Result<T, String>;

#[tauri::command]
async fn prereq_check(state: State<'_, AppState>) -> CmdResult<prereq::Report> {
    let drive = state.paths.drive_letter().unwrap_or('C');
    tokio::task::spawn_blocking(move || prereq::run(drive))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn enable_whpx() -> CmdResult<()> {
    let (prog, args) = prereq::enable_whpx_command();
    let mut cmd = Command::new(prog);
    cmd.args(args);
    prereq::hide_console(&mut cmd);
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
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

async fn manifest(state: &AppState, refresh: bool) -> CmdResult<sdk::Manifest> {
    let mut guard = state.manifest.lock().await;
    if refresh || guard.is_none() {
        *guard = Some(sdk::fetch_manifest(&state.http, &sdk::repo::main_manifest_url()).await?);
    }
    Ok(guard.clone().unwrap())
}

#[tauri::command]
async fn sdk_status(state: State<'_, AppState>, refresh: Option<bool>) -> CmdResult<SdkView> {
    let m = manifest(&state, refresh.unwrap_or(false)).await?;
    let root = state.paths.sdk_root();
    let components = sdk::status(&root, &m, sdk::BASE_COMPONENTS);
    let mut ids: Vec<String> = components.iter().filter_map(|c| c.license.clone()).collect();
    ids.sort();
    ids.dedup();
    let licenses = ids
        .into_iter()
        .filter_map(|id| {
            let text = m.license_text(&id)?.to_string();
            let accepted = sdk::install::is_license_accepted(&root, &id, &text);
            Some(LicenseView { id, text, accepted })
        })
        .collect();
    Ok(SdkView { sdk_root: root.display().to_string(), components, licenses })
}

#[tauri::command]
async fn sdk_accept_license(state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let m = manifest(&state, false).await?;
    let text = m.license_text(&id).ok_or_else(|| format!("unknown license {id}"))?;
    sdk::install::accept_license(&state.paths.sdk_root(), &id, text).map_err(|e| e.to_string())
}

/// Install every base component that is missing or outdated. Progress goes
/// out as `sdk-progress` events.
#[tauri::command]
async fn sdk_install(app: tauri::AppHandle, state: State<'_, AppState>) -> CmdResult<()> {
    let m = manifest(&state, false).await?;
    let root = state.paths.sdk_root();
    let base = sdk::repo::base_of(&sdk::repo::main_manifest_url()).to_string();
    for c in sdk::status(&root, &m, sdk::BASE_COMPONENTS) {
        if !c.update_available {
            continue;
        }
        let pkg = m.latest_stable(&c.path).ok_or_else(|| format!("{} not found", c.path))?;
        let license = pkg.license.as_deref().and_then(|id| m.license_text(id));
        let mut last_pct = u64::MAX;
        sdk::install::install(&state.http, &root, &state.paths.downloads(), &base, pkg, license, |p| {
            // Throttle to whole percents so the UI isn't flooded.
            let pct = (p.downloaded * 100).checked_div(p.total).unwrap_or(0);
            if pct != last_pct || p.phase != sdk::Phase::Downloading {
                last_pct = pct;
                let _ = app.emit("sdk-progress", &p);
            }
        })
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn main() {
    let paths = Paths::from_env().expect("LOCALAPPDATA is not set");
    tauri::Builder::default()
        .manage(AppState { paths, http: sdk::http_client(), manifest: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![
            prereq_check,
            enable_whpx,
            sdk_status,
            sdk_accept_license,
            sdk_install
        ])
        .run(tauri::generate_context!())
        .expect("error while running DroidDeck");
}
