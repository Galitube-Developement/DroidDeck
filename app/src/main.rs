// DroidDeck native app: Slint UI over droiddeck-core.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod decoder;
mod screen;
mod screens;

use droiddeck_core::engine::google::{self, ImageOption, ImageRef, SCREEN_PRESETS};
use droiddeck_core::instances::{InstanceConfig, InstanceUpdate, NewInstance};
use droiddeck_core::manager::{InstanceView, State};
use droiddeck_core::root::{self, RootMethod};
use droiddeck_core::{prereq, sdk, Manager, Paths};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Name, image, (width, height, dpi), cores, RAM in MB.
type FormValues = (String, String, (u32, u32, u32), u32, u32);
use std::time::Duration;

const IMAGE_TAGS: &[&str] = &["google_apis_playstore", "google_apis"];
const CORE_CHOICES: &[u32] = &[1, 2, 4, 6, 8, 12, 16];
const RAM_CHOICES: &[u32] = &[2048, 3072, 4096, 6144, 8192, 12288, 16384];

/// What the Google manifests told us.
#[derive(Clone, Default)]
struct Catalog {
    images: Vec<ImageOption>,
    components: Vec<sdk::ComponentStatus>,
    /// License id → text, from every manifest.
    licenses: HashMap<String, String>,
    tools_ready: bool,
}

/// Choices behind the dialog combo boxes, by index.
#[derive(Default)]
struct Form {
    images: Vec<String>,
    screens: Vec<(u32, u32, u32)>,
    cores: Vec<u32>,
    rams: Vec<u32>,
    /// Instance being edited (settings dialog).
    editing: Option<InstanceConfig>,
}

type Action = Box<dyn FnOnce(&Arc<Ctx>) + Send>;

struct Ctx {
    paths: Paths,
    manager: Arc<Manager>,
    http: sdk::HttpClient,
    rt: tokio::runtime::Runtime,
    ui: slint::Weak<AppWindow>,
    manifests: Mutex<HashMap<String, sdk::Manifest>>,
    catalog: Mutex<Option<Catalog>>,
    phones: Mutex<Vec<InstanceView>>,
    /// Phone id → what it is busy with ("" = generic).
    busy: Mutex<HashMap<String, String>>,
    form: Mutex<Form>,
    /// Licenses still to ask about, and what to do once all are accepted.
    license_queue: Mutex<Vec<(String, String)>>,
    pending: Mutex<Option<Action>>,
    dropped: Mutex<Vec<PathBuf>>,
    targets_apks: Mutex<Vec<PathBuf>>,
    polling: AtomicBool,
    setup_loaded: AtomicBool,
    snack_gen: AtomicU64,
    screens: screens::Screens,
}

fn fmt_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{} MB", mb.round() as u64)
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn strings(v: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    model(v.into_iter().map(SharedString::from).collect())
}

fn image_label(img: &ImageOption) -> String {
    format!(
        "Android {} · {}{}{}",
        img.android_version,
        if img.play_store { "Google Play" } else { "Google APIs" },
        if img.installed { String::new() } else { format!(" · {} download", fmt_size(img.size)) },
        if img.recommended { " (recommended)" } else { "" }
    )
}

fn android_of(image: &str) -> (String, bool) {
    match ImageRef::parse(image) {
        Some(r) => (google::android_version(r.api), r.play_store()),
        None => ("?".into(), false),
    }
}

impl Ctx {
    /// Run `f` on the UI thread.
    fn ui(&self, f: impl FnOnce(&AppWindow) + Send + 'static) {
        let _ = self.ui.upgrade_in_event_loop(move |w| f(&w));
    }

    fn snack(self: &Arc<Self>, msg: impl Into<String>) {
        let msg: SharedString = msg.into().into();
        let gen = self.snack_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        self.ui(move |w| {
            w.set_snack(msg);
            w.set_snack_visible(true);
            let weak = w.as_weak();
            slint::Timer::single_shot(Duration::from_secs(6), move || {
                if me.snack_gen.load(Ordering::SeqCst) == gen {
                    if let Some(w) = weak.upgrade() {
                        w.set_snack_visible(false);
                    }
                }
            });
        });
    }

    /// Run blocking work on a thread.
    fn bg(self: &Arc<Self>, f: impl FnOnce(&Arc<Ctx>) + Send + 'static) {
        let me = self.clone();
        std::thread::spawn(move || f(&me));
    }

    fn set_busy(self: &Arc<Self>, id: &str, label: Option<&str>) {
        {
            let mut b = self.busy.lock().unwrap();
            match label {
                Some(l) => b.insert(id.to_string(), l.to_string()),
                None => b.remove(id),
            };
        }
        self.push_phones();
    }

    // ---------- Manifests and catalog ----------

    fn manifest(&self, url: &str, refresh: bool) -> Result<sdk::Manifest, String> {
        if !refresh {
            if let Some(m) = self.manifests.lock().unwrap().get(url) {
                return Ok(m.clone());
            }
        }
        let m = self.rt.block_on(sdk::fetch_manifest(&self.http, url))?;
        self.manifests.lock().unwrap().insert(url.to_string(), m.clone());
        Ok(m)
    }

    fn load_catalog(self: &Arc<Self>, refresh: bool) -> Result<Catalog, String> {
        let main = self.manifest(&sdk::repo::main_manifest_url(), refresh)?;
        let mut imgs = Vec::new();
        for tag in IMAGE_TAGS {
            imgs.push(self.manifest(&sdk::repo::sysimg_manifest_url(tag), refresh)?);
        }
        let root = self.paths.sdk_root();
        let refs: Vec<&sdk::Manifest> = imgs.iter().collect();
        let mut licenses = HashMap::new();
        for m in std::iter::once(&main).chain(imgs.iter()) {
            for (id, text) in &m.licenses {
                licenses.entry(id.clone()).or_insert_with(|| text.clone());
            }
        }
        let components = sdk::status(&root, &main, sdk::BASE_COMPONENTS);
        let tools_ready = components.iter().all(|c| c.installed.is_some());
        let cat = Catalog { images: google::image_options(&root, &refs), components, licenses, tools_ready };
        *self.catalog.lock().unwrap() = Some(cat.clone());
        self.push_catalog(&cat);
        Ok(cat)
    }

    fn push_catalog(self: &Arc<Self>, cat: &Catalog) {
        let todo: Vec<&sdk::ComponentStatus> = cat.components.iter().filter(|c| c.update_available).collect();
        let total: u64 = todo.iter().map(|c| c.size).sum();
        let summary = if todo.is_empty() {
            "Everything is installed and up to date.".to_string()
        } else {
            format!("{} to install or update ({} download).", todo.len(), fmt_size(total))
        };
        let label = if todo.iter().any(|c| c.installed.is_some()) { "Update" } else { "Install" };
        let comps: Vec<ComponentItem> = cat
            .components
            .iter()
            .map(|c| ComponentItem {
                name: c.display_name.clone().into(),
                detail: match (&c.installed, c.update_available) {
                    (Some(i), true) => format!("{i} → {}", c.latest.clone().unwrap_or_default()),
                    (Some(i), false) => i.clone(),
                    (None, _) => format!("Not installed · {}", fmt_size(c.size)),
                }
                .into(),
                needed: c.update_available,
            })
            .collect();
        let (ready, enabled) = (cat.tools_ready, !todo.is_empty());
        let root = format!("Installed to {}", self.paths.sdk_root().display());
        self.ui(move |w| {
            w.set_components(model(comps));
            w.set_sdk_summary(summary.into());
            w.set_sdk_install_label(label.into());
            w.set_sdk_install_enabled(enabled);
            w.set_sdk_root(root.into());
            w.set_tools_ready(ready);
        });
    }

    // ---------- Licenses ----------

    /// Ask for each license not accepted yet, then run `then`.
    fn with_licenses(self: &Arc<Self>, ids: Vec<String>, then: Action) {
        let cat = self.catalog.lock().unwrap().clone().unwrap_or_default();
        let root = self.paths.sdk_root();
        let mut queue: Vec<(String, String)> = Vec::new();
        for id in ids {
            if queue.iter().any(|(q, _)| *q == id) {
                continue;
            }
            if let Some(text) = cat.licenses.get(&id) {
                if !sdk::install::is_license_accepted(&root, &id, text) {
                    queue.push((id, text.clone()));
                }
            }
        }
        if queue.is_empty() {
            return then(self);
        }
        let first = queue[0].1.clone();
        *self.license_queue.lock().unwrap() = queue;
        *self.pending.lock().unwrap() = Some(then);
        self.ui(move |w| {
            w.set_license_text(first.into());
            w.set_dialog("license".into());
        });
    }

    fn license_answer(self: &Arc<Self>, yes: bool) {
        if !yes {
            self.license_queue.lock().unwrap().clear();
            self.pending.lock().unwrap().take();
            self.ui(|w| w.set_dialog("".into()));
            return self.snack("Google's files can't be downloaded without accepting the license.");
        }
        let next = {
            let mut q = self.license_queue.lock().unwrap();
            if !q.is_empty() {
                let (id, text) = q.remove(0);
                if let Err(e) = sdk::install::accept_license(&self.paths.sdk_root(), &id, &text) {
                    self.snack(format!("Could not save the license: {e}"));
                }
            }
            q.first().map(|(_, t)| t.clone())
        };
        match next {
            Some(text) => self.ui(move |w| w.set_license_text(text.into())),
            None => {
                self.ui(|w| w.set_dialog("".into()));
                if let Some(action) = self.pending.lock().unwrap().take() {
                    self.bg(move |c| action(c));
                }
            }
        }
    }

    // ---------- Downloads ----------

    fn progress(self: &Arc<Self>, label: String, value: f32) {
        self.ui(move |w| {
            w.set_progress_label(label.into());
            w.set_progress_value(value);
        });
    }

    fn install_package(self: &Arc<Self>, manifest_url: &str, path: &str, name: &str) -> Result<(), String> {
        let m = self.manifest(manifest_url, false)?;
        let pkg = m.latest_stable(path).ok_or_else(|| format!("{path} not found"))?;
        let license = pkg.license.as_deref().and_then(|id| m.license_text(id));
        let mut last = u64::MAX;
        let me = self.clone();
        let name = name.to_string();
        self.rt
            .block_on(sdk::install::install(
                &self.http,
                &self.paths.sdk_root(),
                &self.paths.downloads(),
                sdk::repo::base_of(manifest_url),
                pkg,
                license,
                |p| {
                    let pct = (p.downloaded * 100).checked_div(p.total).unwrap_or(0);
                    match p.phase {
                        sdk::Phase::Downloading if pct != last => {
                            last = pct;
                            me.progress(format!("Downloading {name} · {pct}% of {}", fmt_size(p.total)), pct as f32 / 100.0);
                        }
                        sdk::Phase::Extracting => me.progress(format!("Unpacking {name}…"), 1.0),
                        _ => {}
                    }
                },
            ))
            .map_err(|e| e.to_string())
    }

    fn install_tools(self: &Arc<Self>) {
        let Some(cat) = self.catalog.lock().unwrap().clone() else { return };
        let ids = cat.components.iter().filter(|c| c.update_available).filter_map(|c| c.license.clone()).collect();
        self.with_licenses(
            ids,
            Box::new(|c: &Arc<Ctx>| {
                c.ui(|w| w.set_sdk_installing(true));
                let url = sdk::repo::main_manifest_url();
                let comps = c.catalog.lock().unwrap().clone().unwrap_or_default().components;
                let mut result = Ok(());
                for comp in comps.iter().filter(|x| x.update_available) {
                    result = c.install_package(&url, &comp.path, &comp.display_name);
                    if result.is_err() {
                        break;
                    }
                }
                c.ui(|w| w.set_sdk_installing(false));
                match result {
                    Ok(()) => c.snack("Android tools installed. You can create phones now."),
                    Err(e) => c.snack(e),
                }
                let _ = c.load_catalog(false);
            }),
        );
    }

    // ---------- System check ----------

    fn run_checks(self: &Arc<Self>) {
        self.ui(|w| {
            w.set_checking(true);
            w.set_prereq_summary("Checking your PC…".into());
        });
        self.bg(|c| {
            let drive = c.paths.drive_letter().unwrap_or('C');
            match prereq::run(drive) {
                Ok(r) => {
                    let failed = r.checks.iter().filter(|x| x.status == prereq::Status::Fail).count();
                    let warned = r.checks.iter().filter(|x| x.status == prereq::Status::Warn).count();
                    let summary = if r.ready {
                        format!(
                            "Ready to run Android{}.{}",
                            if warned > 0 { format!(", with {warned} warning{}", if warned > 1 { "s" } else { "" }) } else { String::new() },
                            r.cpu_name.map(|n| format!(" {n}")).unwrap_or_default()
                        )
                    } else {
                        format!("{failed} problem{} to fix before phones can start.", if failed > 1 { "s" } else { "" })
                    };
                    let items: Vec<CheckItem> = r
                        .checks
                        .iter()
                        .map(|x| CheckItem {
                            title: x.title.into(),
                            detail: x.detail.clone().into(),
                            hint: x.hint.clone().unwrap_or_default().into(),
                            status: match x.status {
                                prereq::Status::Ok => "ok",
                                prereq::Status::Warn => "warn",
                                prereq::Status::Fail => "fail",
                            }
                            .into(),
                            fix: x.fix == Some(prereq::FixAction::EnableWhpx),
                        })
                        .collect();
                    c.ui(move |w| {
                        w.set_checks(model(items));
                        w.set_prereq_summary(summary.into());
                        w.set_checking(false);
                    });
                }
                Err(e) => {
                    c.ui(|w| {
                        w.set_prereq_summary("The check could not run.".into());
                        w.set_checking(false);
                    });
                    c.snack(e.to_string());
                }
            }
        });
    }

    // ---------- Phones ----------

    fn refresh(self: &Arc<Self>) {
        if self.polling.swap(true, Ordering::SeqCst) {
            return;
        }
        self.bg(|c| {
            let list = c.manager.list();
            *c.phones.lock().unwrap() = list;
            c.polling.store(false, Ordering::SeqCst);
            c.push_phones();
            c.sync_screens();
        });
    }

    fn push_phones(self: &Arc<Self>) {
        let phones = self.phones.lock().unwrap().clone();
        let busy = self.busy.lock().unwrap().clone();
        let running = phones.iter().filter(|p| p.state != State::Stopped).count();
        let summary = if phones.is_empty() {
            "Create a phone to get started.".to_string()
        } else {
            format!("{} phone{}, {running} running.", phones.len(), if phones.len() > 1 { "s" } else { "" })
        };
        let items: Vec<PhoneItem> = phones
            .iter()
            .map(|p| {
                let c = &p.config;
                let (android, play) = android_of(&c.image);
                let state = match p.state {
                    State::Stopped => "stopped",
                    State::Starting => "starting",
                    State::Booting => "booting",
                    State::Running => "running",
                    State::Stopping => "stopping",
                };
                let b = busy.get(&c.id);
                PhoneItem {
                    id: c.id.clone().into(),
                    name: c.name.clone().into(),
                    android: android.into(),
                    play,
                    specs: format!(
                        "{} cores · {} GB · {} × {}",
                        c.cores,
                        c.ram_mb as f32 / 1024.0,
                        c.width,
                        c.height
                    )
                    .into(),
                    state: state.into(),
                    state_label: (state[..1].to_uppercase() + &state[1..]).into(),
                    serial: p.serial.clone().unwrap_or_default().into(),
                    busy: b.is_some(),
                    busy_label: b.cloned().unwrap_or_default().into(),
                    root: c.root,
                    restart_needed: p.restart_needed,
                }
            })
            .collect();
        self.ui(move |w| {
            sync_phones(w, items);
            w.set_phones_summary(summary.into());
        });
    }

    fn view(&self, id: &str) -> Option<InstanceView> {
        self.phones.lock().unwrap().iter().find(|p| p.config.id == id).cloned()
    }

    /// Run a manager call for one phone with a busy label, then refresh.
    fn phone_job(self: &Arc<Self>, id: &str, label: &str, f: impl FnOnce(&Arc<Ctx>, &str) -> Result<String, String> + Send + 'static) {
        self.set_busy(id, Some(label));
        let id = id.to_string();
        self.bg(move |c| {
            match f(c, &id) {
                Ok(msg) if !msg.is_empty() => c.snack(msg),
                Ok(_) => {}
                Err(e) => c.snack(e),
            }
            c.set_busy(&id, None);
            c.refresh();
        });
    }

    // ---------- Dialog forms ----------

    fn fill_form(self: &Arc<Self>, cfg: Option<&InstanceConfig>) -> bool {
        let Some(cat) = self.catalog.lock().unwrap().clone() else {
            self.snack("Still loading the Android versions from Google…");
            return false;
        };
        let mut form = Form::default();
        let mut image_labels: Vec<String> = cat.images.iter().map(image_label).collect();
        form.images = cat.images.iter().map(|i| i.path.clone()).collect();
        if let Some(c) = cfg {
            if !form.images.contains(&c.image) {
                let (a, play) = android_of(&c.image);
                image_labels.push(format!("Android {a} · {}", if play { "Google Play" } else { "Google APIs" }));
                form.images.push(c.image.clone());
            }
        }
        let mut screen_labels: Vec<String> = SCREEN_PRESETS.iter().map(|p| p.0.to_string()).collect();
        form.screens = SCREEN_PRESETS.iter().map(|p| (p.1, p.2, p.3)).collect();
        if let Some(c) = cfg {
            if !form.screens.contains(&(c.width, c.height, c.dpi)) {
                screen_labels.push(format!("Custom · {} × {} · {} dpi", c.width, c.height, c.dpi));
                form.screens.push((c.width, c.height, c.dpi));
            }
        }
        let max = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(4);
        form.cores = CORE_CHOICES.iter().copied().filter(|n| *n <= max).collect();
        form.rams = RAM_CHOICES.to_vec();
        if let Some(c) = cfg {
            if !form.cores.contains(&c.cores) {
                form.cores.push(c.cores);
            }
            if !form.rams.contains(&c.ram_mb) {
                form.rams.push(c.ram_mb);
            }
        }
        let image_i = match cfg {
            Some(c) => form.images.iter().position(|p| *p == c.image),
            None => cat.images.iter().position(|i| i.recommended),
        }
        .unwrap_or(0) as i32;
        let screen_i = cfg.and_then(|c| form.screens.iter().position(|s| *s == (c.width, c.height, c.dpi))).unwrap_or(0) as i32;
        let cores_i = form.cores.iter().position(|n| *n == cfg.map_or(4, |c| c.cores)).unwrap_or(0) as i32;
        let ram_i = form.rams.iter().position(|n| *n == cfg.map_or(4096, |c| c.ram_mb)).unwrap_or(0) as i32;
        let core_labels: Vec<String> = form.cores.iter().map(|n| n.to_string()).collect();
        let ram_labels: Vec<String> =
            form.rams.iter().map(|mb| format!("{} GB", *mb as f32 / 1024.0)).collect();
        form.editing = cfg.cloned();
        *self.form.lock().unwrap() = form;
        self.ui(move |w| {
            w.set_image_labels(strings(image_labels));
            w.set_screen_labels(strings(screen_labels));
            w.set_core_labels(strings(core_labels));
            w.set_ram_labels(strings(ram_labels));
            w.set_f_image(image_i);
            w.set_f_screen(screen_i);
            w.set_f_cores(cores_i);
            w.set_f_ram(ram_i);
        });
        true
    }

    fn image_note(self: &Arc<Self>, w: &AppWindow) -> String {
        let form = self.form.lock().unwrap();
        let Some(path) = form.images.get(w.get_f_image() as usize) else { return String::new() };
        if let Some(ed) = &form.editing {
            return if *path != ed.image {
                "Changing the Android version erases this phone's apps and data.".into()
            } else {
                String::new()
            };
        }
        let cat = self.catalog.lock().unwrap().clone().unwrap_or_default();
        match cat.images.iter().find(|i| i.path == *path) {
            Some(i) if !i.installed => format!(
                "Android {} is downloaded once ({}) and shared by every phone that uses it.",
                i.android_version,
                fmt_size(i.size)
            ),
            _ => String::new(),
        }
    }

    fn root_note(&self, cfg: &InstanceConfig, ready: bool) -> String {
        match root::method_for_image(&cfg.image) {
            RootMethod::AdbRoot => "Google APIs image: uses adb root. Switches right away while the phone runs.".into(),
            RootMethod::Magisk if ready => "Google Play image: uses Magisk. Applies when the phone restarts. Give apps (or Shell, for adb) root in the Magisk app's Superuser tab.".into(),
            RootMethod::Magisk => "Google Play image: turning this on downloads Magisk from GitHub, boots the phone once to patch it, then restarts it rooted (about 2 minutes). Magisk 31 has no pop-up: give apps (or Shell, for adb) root in the Magisk app's Superuser tab.".into(),
        }
    }

    /// Values of the create/settings form: name, image, (w, h, dpi), cores, RAM.
    fn read_form(&self, w: &AppWindow) -> Result<FormValues, String> {
        let form = self.form.lock().unwrap();
        let image = form.images.get(w.get_f_image() as usize).cloned().ok_or("Pick an Android version.")?;
        let screen = *form.screens.get(w.get_f_screen() as usize).ok_or("Pick a screen.")?;
        let cores = *form.cores.get(w.get_f_cores() as usize).ok_or("Pick the CPU cores.")?;
        let ram = *form.rams.get(w.get_f_ram() as usize).ok_or("Pick the memory.")?;
        Ok((w.get_f_name().to_string(), image, screen, cores, ram))
    }

    fn create_phone(self: &Arc<Self>, w: &AppWindow) {
        let (name, image, (width, height, dpi), cores, ram_mb) = match self.read_form(w) {
            Ok(v) => v,
            Err(e) => return self.snack(e),
        };
        let new = NewInstance { name, engine: Default::default(), image: image.clone(), cores, ram_mb, width, height, dpi };
        if let Err(e) = new.validate() {
            return self.snack(e.to_string());
        }
        let cat = self.catalog.lock().unwrap().clone().unwrap_or_default();
        let opt = cat.images.iter().find(|i| i.path == image).cloned();
        let ids = opt.as_ref().and_then(|o| o.license.clone()).into_iter().collect();
        self.with_licenses(
            ids,
            Box::new(move |c: &Arc<Ctx>| {
                c.ui(|w| {
                    w.set_dialog_busy(true);
                    w.set_progress_label("Creating…".into());
                    w.set_progress_value(0.0);
                });
                let result = (|| -> Result<InstanceConfig, String> {
                    if let Some(o) = opt.filter(|o| !o.installed) {
                        let tag = ImageRef::parse(&o.path).map(|r| r.tag).unwrap_or_default();
                        c.install_package(&sdk::repo::sysimg_manifest_url(&tag), &o.path, &format!("Android {}", o.android_version))?;
                        let _ = c.load_catalog(false);
                    }
                    c.manager.create(new).map_err(|e| e.to_string())
                })();
                c.ui(|w| w.set_dialog_busy(false));
                match result {
                    Ok(cfg) => {
                        c.ui(|w| w.set_dialog("".into()));
                        c.snack(format!("{} created. Press Start to boot it.", cfg.name));
                    }
                    Err(e) => c.snack(e),
                }
                c.refresh();
            }),
        );
    }

    fn save_settings(self: &Arc<Self>, w: &AppWindow) {
        let Some(old) = self.form.lock().unwrap().editing.clone() else { return };
        let (name, image, (width, height, dpi), cores, ram_mb) = match self.read_form(w) {
            Ok(v) => v,
            Err(e) => return self.snack(e),
        };
        let want_root = w.get_f_root();
        let (no_audio, cold_boot_next, headless) = (w.get_f_no_audio(), w.get_f_cold_boot(), w.get_f_headless());
        let upd = InstanceUpdate { name, image, cores, ram_mb, width, height, dpi, no_audio, headless, cold_boot_next };
        let changed = upd.apply(&old) != old;
        w.set_dialog("".into());
        let id = old.id.clone();
        self.phone_job(&id, "Saving", move |c, id| {
            let mut cfg = old.clone();
            if changed {
                cfg = c.manager.update(id, upd).map_err(|e| e.to_string())?;
            }
            if want_root == cfg.root {
                return Ok(String::new());
            }
            let ready = root::method_for_image(&cfg.image) == RootMethod::AdbRoot
                || root::patched_ramdisk(&c.paths.instances().join(id)).exists();
            if want_root && !ready {
                c.set_busy(id, Some("Getting Magisk"));
                let apk = c
                    .rt
                    .block_on(root::fetch_magisk(&c.http, &c.paths.downloads().join("magisk")))?;
                let me = c.clone();
                let idc = id.to_string();
                c.manager
                    .prepare_magisk_root(id, &apk, |step| me.set_busy(&idc, Some(step)))
                    .map_err(|e| format!("Root setup failed: {e}"))?;
                return Ok(format!("{} is rooted. In the Magisk app, give apps root in the Superuser tab. If it asks for additional setup, tap Cancel.", cfg.name));
            }
            let new = c.manager.set_root(id, want_root).map_err(|e| e.to_string())?;
            let running = c.view(id).is_some_and(|v| v.state != State::Stopped);
            Ok(match (root::method_for_image(&new.image), running) {
                (RootMethod::Magisk, true) => "Restart the phone to apply the root change.".into(),
                _ if want_root => "Root is on.".into(),
                _ => "Root is off.".into(),
            })
        });
    }

    // ---------- APKs ----------

    fn install_apks(self: &Arc<Self>, ids: Vec<String>, apks: Vec<PathBuf>) {
        self.bg(move |c| {
            let names: HashMap<String, String> =
                c.phones.lock().unwrap().iter().map(|p| (p.config.id.clone(), p.config.name.clone())).collect();
            let (mut ok, mut errors) = (0, Vec::new());
            for id in &ids {
                c.set_busy(id, Some("Installing"));
            }
            for id in &ids {
                for apk in &apks {
                    let file = apk.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    c.progress(format!("Installing {file} on {}…", names.get(id).cloned().unwrap_or_default()), 0.0);
                    match c.manager.install_apk(id, apk) {
                        Ok(()) => ok += 1,
                        Err(e) => errors.push(format!("{file} on {}: {e}", names.get(id).cloned().unwrap_or_default())),
                    }
                }
                c.set_busy(id, None);
            }
            c.ui(|w| {
                w.set_dialog_busy(false);
                if w.get_dialog() == "targets" {
                    w.set_dialog("".into());
                }
            });
            if errors.is_empty() {
                c.snack(format!("Installed {ok} app{}.", if ok == 1 { "" } else { "s" }));
            } else {
                c.snack(errors.join("\n"));
            }
        });
    }

    /// Files dropped on the window: install APKs on the running phone, or ask
    /// which ones when several run.
    fn handle_drop(self: &Arc<Self>) {
        let files: Vec<PathBuf> = std::mem::take(&mut *self.dropped.lock().unwrap());
        let apks: Vec<PathBuf> = files
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("apk")))
            .collect();
        if apks.is_empty() {
            return self.snack("Only .apk files can be installed.");
        }
        let running: Vec<(String, String)> = self
            .phones
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.state == State::Running)
            .map(|p| (p.config.id.clone(), p.config.name.clone()))
            .collect();
        match running.len() {
            0 => self.snack("Start a phone first, then drop the APK again."),
            1 => self.install_apks(vec![running[0].0.clone()], apks),
            _ => {
                let title = if apks.len() == 1 {
                    format!("Install {}", apks[0].file_name().unwrap_or_default().to_string_lossy())
                } else {
                    format!("Install {} apps", apks.len())
                };
                *self.targets_apks.lock().unwrap() = apks;
                let items: Vec<TargetItem> =
                    running.into_iter().map(|(id, name)| TargetItem { id: id.into(), name: name.into(), checked: true }).collect();
                self.ui(move |w| {
                    w.set_targets(model(items));
                    w.set_targets_title(title.into());
                    w.set_dialog("targets".into());
                });
            }
        }
    }
}

/// Update the phone cards in place. Replacing the whole model every poll
/// would rebuild every card, dropping hover, tooltips and clicks that land
/// mid-refresh.
fn sync_phones(w: &AppWindow, items: Vec<PhoneItem>) {
    let current = w.get_phones();
    let Some(vm) = current.as_any().downcast_ref::<VecModel<PhoneItem>>() else {
        w.set_phones(model(items));
        return;
    };
    let same_ids = vm.row_count() == items.len()
        && items.iter().enumerate().all(|(i, it)| vm.row_data(i).is_some_and(|r| r.id == it.id));
    if !same_ids {
        vm.set_vec(items);
        return;
    }
    for (i, it) in items.into_iter().enumerate() {
        if vm.row_data(i).as_ref() != Some(&it) {
            vm.set_row_data(i, it);
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let paths = Paths::from_env().expect("LOCALAPPDATA is not set");
    #[cfg(debug_assertions)]
    if let Some(serial) = std::env::var_os("DROIDDECK_STREAM_TEST") {
        stream_test(&paths, serial.to_string_lossy().into_owned());
        return Ok(());
    }
    let ui = AppWindow::new()?;
    let ctx = Arc::new(Ctx {
        manager: Arc::new(Manager::new(paths.clone())),
        paths,
        http: sdk::http_client(),
        rt: tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime"),
        ui: ui.as_weak(),
        manifests: Mutex::new(HashMap::new()),
        catalog: Mutex::new(None),
        phones: Mutex::new(Vec::new()),
        busy: Mutex::new(HashMap::new()),
        form: Mutex::new(Form::default()),
        license_queue: Mutex::new(Vec::new()),
        pending: Mutex::new(None),
        dropped: Mutex::new(Vec::new()),
        targets_apks: Mutex::new(Vec::new()),
        polling: AtomicBool::new(false),
        setup_loaded: AtomicBool::new(false),
        snack_gen: AtomicU64::new(0),
        screens: Default::default(),
    });

    // Navigation
    {
        let c = ctx.clone();
        ui.on_navigate(move |page| {
            c.ui({
                let page = page.clone();
                move |w| w.set_page(page)
            });
            if page == "setup" && !c.setup_loaded.swap(true, Ordering::SeqCst) {
                c.run_checks();
            }
            if page == "phones" {
                c.refresh();
            }
            let on_screens = page == "screens";
            if on_screens != c.screens.active.load(Ordering::SeqCst) {
                c.screens_page(on_screens);
            }
        });
    }

    // Setup
    {
        let c = ctx.clone();
        ui.on_recheck(move || c.run_checks());
        let c = ctx.clone();
        ui.on_enable_whpx(move || {
            let (prog, args) = prereq::enable_whpx_command();
            let mut cmd = std::process::Command::new(prog);
            cmd.args(args);
            prereq::hide_console(&mut cmd);
            match cmd.spawn() {
                Ok(_) => c.snack("Windows will ask for permission. Restart Windows when it finishes, then check again."),
                Err(e) => c.snack(e.to_string()),
            }
        });
        let c = ctx.clone();
        ui.on_install_tools(move || c.install_tools());
        let c = ctx.clone();
        ui.on_license_answer(move |yes| c.license_answer(yes));
    }

    // Phones
    {
        let c = ctx.clone();
        ui.on_new_phone(move || {
            let ready = c.catalog.lock().unwrap().as_ref().map(|x| x.tools_ready);
            if ready == Some(false) {
                c.snack("Install the Android tools first.");
                c.setup_loaded.store(true, Ordering::SeqCst);
                c.run_checks();
                return c.ui(|w| w.set_page("setup".into()));
            }
            if !c.fill_form(None) {
                return;
            }
            let n = c.phones.lock().unwrap().len() + 1;
            let me = c.clone();
            c.ui(move |w| {
                w.set_f_name(format!("Phone {n}").into());
                w.set_f_running(false);
                w.set_dialog_busy(false);
                w.set_dialog_note(me.image_note(w).into());
                w.set_dialog("create".into());
            });
        });

        let weak = ui.as_weak();
        let c = ctx.clone();
        ui.on_create_phone(move || {
            if let Some(w) = weak.upgrade() {
                c.create_phone(&w);
            }
        });

        let c = ctx.clone();
        ui.on_image_changed(move || {
            let me = c.clone();
            c.ui(move |w| w.set_dialog_note(me.image_note(w).into()));
        });

        let c = ctx.clone();
        ui.on_start(move |id| {
            c.phone_job(&id, "Starting", |c, id| c.manager.start(id).map(|_| String::new()).map_err(|e| e.to_string()))
        });
        let c = ctx.clone();
        ui.on_stop(move |id| c.phone_job(&id, "Stopping", |c, id| c.manager.stop(id).map(|_| String::new()).map_err(|e| e.to_string())));
        let c = ctx.clone();
        ui.on_restart(move |id| {
            c.phone_job(&id, "Restarting", |c, id| c.manager.restart(id).map(|_| String::new()).map_err(|e| e.to_string()))
        });

        let c = ctx.clone();
        ui.on_copy_serial(move |id| {
            let Some(serial) = c.view(&id).and_then(|v| v.serial) else { return };
            match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(serial.clone())) {
                Ok(()) => c.snack(format!("Copied {serial}")),
                Err(e) => c.snack(format!("Could not copy: {e}")),
            }
        });

        let c = ctx.clone();
        ui.on_ask_delete(move |id| {
            let Some(v) = c.view(&id) else { return };
            let name = v.config.name.clone();
            c.ui(move |w| {
                w.set_dialog_id(id);
                w.set_confirm_title(format!("Delete {name}?").into());
                w.set_confirm_text("Its apps and data are removed for good. This can't be undone.".into());
                w.set_confirm_button("Delete".into());
                w.set_confirm_action("delete".into());
                w.set_dialog("confirm".into());
            });
        });
        let weak = ui.as_weak();
        let c = ctx.clone();
        ui.on_ask_wipe(move || {
            let Some(w) = weak.upgrade() else { return };
            let Some(v) = c.view(&w.get_dialog_id()) else { return };
            if v.state != State::Stopped {
                return c.snack(format!("Stop {} before wiping its data.", v.config.name));
            }
            w.set_confirm_title(format!("Wipe data on {}?", v.config.name).into());
            w.set_confirm_text(
                "All apps, accounts and files on it are erased and it starts like new. Its settings stay. Unsaved changes in the settings dialog are dropped. This can't be undone."
                    .into(),
            );
            w.set_confirm_button("Wipe data".into());
            w.set_confirm_action("wipe".into());
            w.set_dialog("confirm".into());
        });
        let weak = ui.as_weak();
        let c = ctx.clone();
        ui.on_confirm_yes(move || {
            let Some(w) = weak.upgrade() else { return };
            let id = w.get_dialog_id().to_string();
            let action = w.get_confirm_action().to_string();
            w.set_dialog("".into());
            let name = c.view(&id).map(|v| v.config.name).unwrap_or_default();
            if action == "wipe" {
                c.phone_job(&id, "Wiping", move |c, id| {
                    c.manager
                        .wipe_data(id)
                        .map(|_| format!("{name} was reset. The next start takes a little longer."))
                        .map_err(|e| e.to_string())
                });
            } else {
                c.phone_job(&id, "Deleting", move |c, id| {
                    c.manager.delete(id).map(|_| format!("{name} deleted.")).map_err(|e| e.to_string())
                });
            }
        });

        let c = ctx.clone();
        ui.on_open_settings(move |id| {
            let Some(v) = c.view(&id) else { return };
            if !c.fill_form(Some(&v.config)) {
                return;
            }
            let note = c.root_note(&v.config, v.root_ready);
            let me = c.clone();
            c.ui(move |w| {
                w.set_dialog_id(id);
                w.set_f_name(v.config.name.clone().into());
                w.set_f_root(v.config.root);
                w.set_f_no_audio(v.config.no_audio);
                w.set_f_headless(v.config.headless);
                w.set_f_cold_boot(v.config.cold_boot_next);
                w.set_f_running(v.state != State::Stopped);
                w.set_f_root_note(note.into());
                w.set_dialog_busy(false);
                let mut n = me.image_note(w);
                if v.state != State::Stopped {
                    n = "Stop the phone to change its hardware or Android version.".into();
                }
                w.set_dialog_note(n.into());
                w.set_dialog("settings".into());
            });
        });
        ui.on_root_toggled(|_| {});
        let weak = ui.as_weak();
        let c = ctx.clone();
        ui.on_save_settings(move || {
            if let Some(w) = weak.upgrade() {
                c.save_settings(&w);
            }
        });

        let c = ctx.clone();
        ui.on_open_clone(move |id| {
            let Some(v) = c.view(&id) else { return };
            c.ui(move |w| {
                w.set_dialog_id(id);
                w.set_f_name(format!("{} copy", v.config.name).into());
                w.set_dialog_busy(false);
                w.set_dialog("clone".into());
            });
        });
        let weak = ui.as_weak();
        let c = ctx.clone();
        ui.on_do_clone(move || {
            let Some(w) = weak.upgrade() else { return };
            let (id, name) = (w.get_dialog_id().to_string(), w.get_f_name().to_string());
            w.set_dialog_busy(true);
            c.set_busy(&id, Some("Cloning"));
            c.bg(move |c| {
                let r = c.manager.clone_instance(&id, &name);
                c.set_busy(&id, None);
                c.ui(|w| {
                    w.set_dialog_busy(false);
                    w.set_dialog("".into());
                });
                match r {
                    Ok(cfg) => c.snack(format!("{} created with the same apps and data.", cfg.name)),
                    Err(e) => c.snack(e.to_string()),
                }
                c.refresh();
            });
        });

        let c = ctx.clone();
        ui.on_install_apk(move |id| {
            let id = id.to_string();
            c.bg(move |c| {
                let picked = rfd::FileDialog::new().add_filter("Android app", &["apk"]).set_title("Install APK").pick_files();
                if let Some(files) = picked {
                    c.install_apks(vec![id], files);
                }
            });
        });
        let weak = ui.as_weak();
        let c = ctx.clone();
        ui.on_install_targets(move || {
            let Some(w) = weak.upgrade() else { return };
            use slint::Model;
            let ids: Vec<String> =
                w.get_targets().iter().filter(|t| t.checked).map(|t| t.id.to_string()).collect();
            if ids.is_empty() {
                return c.snack("Pick at least one phone.");
            }
            w.set_dialog_busy(true);
            let apks = c.targets_apks.lock().unwrap().clone();
            c.install_apks(ids, apks);
        });

        let weak = ui.as_weak();
        ui.on_close_dialog(move || {
            if let Some(w) = weak.upgrade() {
                w.set_dialog("".into());
            }
        });
    }

    // Screens page input.
    {
        let c = ctx.clone();
        ui.on_screen_touch(move |id, kind, x, y, w, h| c.screen_touch(&id, kind, x, y, w, h));
        let c = ctx.clone();
        ui.on_screen_scroll(move |id, x, y, w, h, dx, dy| c.screen_scroll(&id, x, y, w, h, dx, dy));
        let c = ctx.clone();
        ui.on_screen_key(move |id, text, ctrl| c.screen_key(&id, &text, ctrl));
        let c = ctx.clone();
        ui.on_screen_nav(move |id, what| c.screen_nav(&id, &what));
    }

    // Files dropped on the window (APKs).
    {
        use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
        let c = ctx.clone();
        ui.window().on_winit_window_event(move |_, ev| {
            if let winit::event::WindowEvent::DroppedFile(path) = ev {
                let first = {
                    let mut d = c.dropped.lock().unwrap();
                    d.push(path.clone());
                    d.len() == 1
                };
                // Several files arrive as separate events: handle them together.
                if first {
                    let c2 = c.clone();
                    slint::Timer::single_shot(Duration::from_millis(250), move || c2.handle_drop());
                }
            }
            EventResult::Propagate
        });
    }

    // Poll phone states every 2 s.
    let poll = slint::Timer::default();
    {
        let c = ctx.clone();
        poll.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || c.refresh());
    }

    // Startup: phones, catalog; open Setup on a fresh install.
    ctx.refresh();
    ctx.bg(|c| match c.load_catalog(false) {
        Ok(cat) => {
            if !cat.tools_ready && c.manager.registry.list().is_empty() {
                c.setup_loaded.store(true, Ordering::SeqCst);
                c.run_checks();
                c.ui(|w| w.set_page("setup".into()));
            }
        }
        Err(e) => {
            c.ui(|w| w.set_sdk_summary("Could not reach Google's download server. Check your connection.".into()));
            c.snack(format!("Could not load the Android versions from Google: {e}"));
        }
    });

    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("DROIDDECK_SHOTS") {
        shots::start(&ui, ctx.clone(), PathBuf::from(dir));
    }

    ui.run()
}

/// Debug builds only: with `DROIDDECK_STREAM_TEST=<serial>`, stream that phone
/// for a few seconds, print frame stats and save one frame to the temp folder.
#[cfg(debug_assertions)]
fn stream_test(paths: &Paths, serial: String) {
    use droiddeck_core::scrcpy;
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(scrcpy::fetch_server(&sdk::http_client(), &paths.downloads())).expect("server");
    let adb = paths.sdk_root().join("platform-tools").join("adb.exe");
    let frames = Arc::new(AtomicU64::new(0));
    let f2 = frames.clone();
    let out = std::env::temp_dir().join("droiddeck-stream-test.bmp");
    let o2 = out.clone();
    let t0 = std::time::Instant::now();
    let sink: screen::Sink = Arc::new(move |e| match e {
        screen::Event::Frame(px) => {
            let n = f2.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                println!("first frame {}x{} after {:?}", px.width(), px.height(), t0.elapsed());
            }
            if n == 20 {
                let _ = std::fs::write(&o2, shots::bmp(px.width(), px.height(), px.as_bytes()));
            }
        }
        screen::Event::Status(s) => println!("status: {s}"),
        screen::Event::Ended(e) => println!("ended: {e:?}"),
    });
    let opts = scrcpy::StreamOptions { max_fps: 30, ..Default::default() };
    let st = screen::Stream::start(adb, serial, server, opts, sink);
    std::thread::sleep(Duration::from_secs(5));
    println!("frame size {:?}, frames so far {}", st.frame_size(), frames.load(Ordering::SeqCst));
    // Open the notification shade, then go home: both must change the picture.
    st.send(&[scrcpy::Control::ExpandNotifications]);
    std::thread::sleep(Duration::from_secs(2));
    st.send(&scrcpy::Control::tap_key(scrcpy::keycode::HOME));
    std::thread::sleep(Duration::from_secs(2));
    println!("frames after input {}", frames.load(Ordering::SeqCst));
    st.stop();
    std::thread::sleep(Duration::from_secs(1));
    println!("saved {}", out.display());
}

/// Debug builds only: with `DROIDDECK_SHOTS=<folder>`, walk through the main
/// screens and dialogs, save each as a BMP, then quit. Used to review the UI.
#[cfg(debug_assertions)]
mod shots {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    type Step = (&'static str, (f32, f32), u64, Box<dyn Fn(&AppWindow, &Arc<Ctx>)>);

    pub fn start(ui: &AppWindow, ctx: Arc<Ctx>, dir: PathBuf) {
        let _ = std::fs::create_dir_all(&dir);
        let first = move |c: &Arc<Ctx>| c.phones.lock().unwrap().first().map(|p| p.config.id.clone()).unwrap_or_default();
        let mut steps: Vec<Step> = vec![
            ("01-phones", (1280.0, 800.0), 4000, Box::new(|w, _| w.invoke_navigate("phones".into()))),
            ("02-phones-narrow", (800.0, 600.0), 1200, Box::new(|_, _| {})),
            ("03-phones-wide", (1900.0, 1000.0), 1200, Box::new(|_, _| {})),
            ("04-setup", (1280.0, 800.0), 9000, Box::new(|w, _| w.invoke_navigate("setup".into()))),
            ("05-create", (1280.0, 800.0), 2500, Box::new(|w, _| {
                w.invoke_navigate("phones".into());
                w.invoke_new_phone();
            })),
            ("06-settings", (1280.0, 800.0), 1500, Box::new(move |w, c| {
                w.invoke_close_dialog();
                w.invoke_open_settings(first(c).into());
            })),
            ("07-settings-small", (800.0, 600.0), 1200, Box::new(|_, _| {})),
            ("08-confirm-wipe", (1280.0, 800.0), 1200, Box::new(|w, _| w.invoke_ask_wipe())),
            ("09-clone", (1280.0, 800.0), 1200, Box::new(move |w, c| {
                w.invoke_close_dialog();
                w.invoke_open_clone(first(c).into());
            })),
            ("10-screens", (1280.0, 800.0), 8000, Box::new(|w, _| {
                w.invoke_close_dialog();
                w.invoke_navigate("screens".into());
            })),
            ("11-screens-narrow", (800.0, 600.0), 1500, Box::new(|_, _| {})),
            // Tap the search bar (frame coordinates, view = frame), then type.
            ("12-screens-tap", (1280.0, 800.0), 4000, Box::new(move |_, c| {
                let id = first(c);
                let (fw, fh) = c.screen_frame_size(&id);
                let (x, y, w, h) = (fw as f32 * 0.5, fh as f32 * 0.9, fw as f32, fh as f32);
                c.screen_touch(&id, 0, x, y, w, h);
                c.screen_touch(&id, 1, x, y, w, h);
            })),
            ("13-screens-typed", (1280.0, 800.0), 3000, Box::new(move |_, c| c.screen_key(&first(c), "droiddeck", false))),
            ("14-screens-home", (1280.0, 800.0), 2500, Box::new(move |_, c| c.screen_nav(&first(c), "home"))),
            ("15-screens-wide", (1900.0, 1000.0), 1500, Box::new(|_, _| {})),
            ("16-screens-shot", (1280.0, 800.0), 4000, Box::new(move |_, c| c.screen_nav(&first(c), "screenshot"))),
        ];
        // DROIDDECK_SHOTS_ONLY=screens: start the first phone and only shoot the Screens page.
        if std::env::var("DROIDDECK_SHOTS_ONLY").as_deref() == Ok("screens") {
            steps.retain(|s| s.0.contains("screens"));
            steps.insert(0, ("00-booting", (1280.0, 800.0), 75000, Box::new(move |w, c| w.invoke_start(first(c).into()))));
            steps.insert(0, ("00-loaded", (1280.0, 800.0), 3000, Box::new(|_, _| {})));
        }
        let queue = Rc::new(RefCell::new(VecDeque::from(steps)));
        next(ui.as_weak(), ctx, dir, queue);
    }

    fn next(weak: slint::Weak<AppWindow>, ctx: Arc<Ctx>, dir: PathBuf, queue: Rc<RefCell<VecDeque<Step>>>) {
        let Some(w) = weak.upgrade() else { return };
        let Some((name, (sw, sh), wait, act)) = queue.borrow_mut().pop_front() else {
            let _ = slint::quit_event_loop();
            return;
        };
        w.window().set_size(slint::LogicalSize::new(sw, sh));
        act(&w, &ctx);
        slint::Timer::single_shot(Duration::from_millis(wait), move || {
            if let Some(w) = weak.upgrade() {
                match w.window().take_snapshot() {
                    Ok(buf) => {
                        let _ = std::fs::write(dir.join(format!("{name}.bmp")), bmp(buf.width(), buf.height(), buf.as_bytes()));
                    }
                    Err(e) => eprintln!("snapshot {name}: {e}"),
                }
            }
            next(weak, ctx, dir, queue);
        });
    }

    /// 32-bit top-down BMP from RGBA bytes.
    pub fn bmp(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let size = 54 + rgba.len() as u32;
        let mut v = Vec::with_capacity(size as usize);
        v.extend_from_slice(b"BM");
        v.extend_from_slice(&size.to_le_bytes());
        v.extend_from_slice(&[0; 4]);
        v.extend_from_slice(&54u32.to_le_bytes());
        v.extend_from_slice(&40u32.to_le_bytes());
        v.extend_from_slice(&(w as i32).to_le_bytes());
        v.extend_from_slice(&(-(h as i32)).to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&32u16.to_le_bytes());
        v.extend_from_slice(&[0; 24]);
        for px in rgba.as_chunks::<4>().0 {
            v.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        v
    }
}
