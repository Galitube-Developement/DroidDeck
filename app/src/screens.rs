//! The Screens page: one live stream per running phone, plus input.

use super::*;
use crate::screen::{Event, Sink, Stream};
use droiddeck_core::scrcpy::{self, keycode, Action, Control, Position, StreamOptions, POINTER_FINGER};
use slint::platform::Key;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// A stream the Screens page shows.
pub struct Live {
    stream: Stream,
    name: String,
    serial: String,
    /// Tells this stream apart from a later one for the same phone.
    gen: u64,
    touching: AtomicBool,
}

static STREAM_GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub struct Screens {
    pub active: AtomicBool,
    pub live: Mutex<HashMap<String, Live>>,
    /// Phones whose stream failed, with the message; not retried until the
    /// page is opened again or the phone restarts.
    pub failed: Mutex<HashMap<String, String>>,
    server: Mutex<Option<PathBuf>>,
}

fn update_row(w: &AppWindow, id: &str, f: impl FnOnce(&mut ScreenItem)) {
    let m = w.get_screens();
    for i in 0..m.row_count() {
        if let Some(mut r) = m.row_data(i) {
            if r.id == id {
                f(&mut r);
                m.set_row_data(i, r);
                return;
            }
        }
    }
}

impl Ctx {
    /// The page was opened or left.
    pub fn screens_page(self: &Arc<Self>, open: bool) {
        self.screens.active.store(open, Ordering::SeqCst);
        if open {
            self.screens.failed.lock().unwrap().clear();
            self.bg(|c| c.sync_screens());
        } else {
            for (_, l) in self.screens.live.lock().unwrap().drain() {
                l.stream.stop();
            }
            self.ui(|w| w.set_screens(model(Vec::new())));
        }
    }

    /// Match the streams to the running phones. Called after every poll.
    pub fn sync_screens(self: &Arc<Self>) {
        if !self.screens.active.load(Ordering::SeqCst) {
            return;
        }
        let running: Vec<(String, String, String)> = self
            .phones
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.state == State::Running)
            .filter_map(|p| Some((p.config.id.clone(), p.config.name.clone(), p.serial.clone()?)))
            .collect();

        // Stop streams of phones that stopped (or changed serial).
        {
            let mut live = self.screens.live.lock().unwrap();
            live.retain(|id, l| {
                let keep = running.iter().any(|(rid, _, serial)| rid == id && *serial == l.serial);
                if !keep {
                    l.stream.stop();
                }
                keep
            });
            self.screens.failed.lock().unwrap().retain(|id, _| running.iter().any(|(rid, ..)| rid == id));
        }

        let to_start: Vec<_> = {
            let live = self.screens.live.lock().unwrap();
            let failed = self.screens.failed.lock().unwrap();
            running.iter().filter(|(id, ..)| !live.contains_key(id) && !failed.contains_key(id)).cloned().collect()
        };
        if !to_start.is_empty() {
            match self.scrcpy_server() {
                Ok(server) => {
                    for (id, name, serial) in to_start {
                        self.start_stream(&id, &name, &serial, &server);
                    }
                }
                Err(e) => {
                    let mut failed = self.screens.failed.lock().unwrap();
                    for (id, ..) in to_start {
                        failed.insert(id, e.clone());
                    }
                }
            }
        }
        self.push_screens();
    }

    fn scrcpy_server(&self) -> Result<PathBuf, String> {
        let mut g = self.screens.server.lock().unwrap();
        if let Some(p) = g.as_ref() {
            return Ok(p.clone());
        }
        let p = self.rt.block_on(scrcpy::fetch_server(&self.http, &self.paths.downloads()))?;
        *g = Some(p.clone());
        Ok(p)
    }

    fn start_stream(self: &Arc<Self>, id: &str, name: &str, serial: &str, server: &std::path::Path) {
        // Newest decoded frame not yet shown, and whether the UI was asked to show it.
        let slot: Arc<Mutex<Option<SharedPixelBuffer<Rgba8Pixel>>>> = Arc::default();
        let gen = STREAM_GEN.fetch_add(1, Ordering::SeqCst);
        let posted = Arc::new(AtomicBool::new(false));
        let weak = self.ui.clone();
        let me = Arc::downgrade(self);
        let (id_s, slot2) = (id.to_string(), slot);
        let sink: Sink = Arc::new(move |e| match e {
            Event::Frame(px) => {
                *slot2.lock().unwrap() = Some(px);
                // One pending UI update at a time; it always shows the newest frame.
                if !posted.swap(true, Ordering::SeqCst) {
                    let (id, slot, posted) = (id_s.clone(), slot2.clone(), posted.clone());
                    let _ = weak.upgrade_in_event_loop(move |w| {
                        posted.store(false, Ordering::SeqCst);
                        if let Some(px) = slot.lock().unwrap().take() {
                            update_row(&w, &id, |r| {
                                r.aspect = px.width() as f32 / px.height().max(1) as f32;
                                r.frame = Image::from_rgba8(px);
                                r.live = true;
                            });
                        }
                    });
                }
            }
            Event::Status(s) => {
                let id = id_s.clone();
                let _ = weak.upgrade_in_event_loop(move |w| update_row(&w, &id, |r| r.status = s.into()));
            }
            Event::Ended(err) => {
                let Some(c) = me.upgrade() else { return };
                {
                    let mut live = c.screens.live.lock().unwrap();
                    if live.get(&id_s).is_some_and(|l| l.gen == gen) {
                        live.remove(&id_s);
                    }
                }
                if let Some(e) = err {
                    c.screens.failed.lock().unwrap().insert(id_s.clone(), e);
                }
                c.push_screens();
            }
        });
        let adb = self.paths.sdk_root().join("platform-tools").join("adb.exe");
        let opts = StreamOptions { max_size: 1280, max_fps: 60, ..Default::default() };
        let stream = Stream::start(adb, serial.to_string(), server.to_path_buf(), opts, sink);
        self.screens.live.lock().unwrap().insert(
            id.to_string(),
            Live { stream, name: name.to_string(), serial: serial.to_string(), gen, touching: AtomicBool::new(false) },
        );
    }

    /// Rebuild the tile list, keeping the frames already shown.
    fn push_screens(self: &Arc<Self>) {
        let order: Vec<(String, String)> = self
            .phones
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.state == State::Running)
            .map(|p| (p.config.id.clone(), p.config.name.clone()))
            .collect();
        let live = self.screens.live.lock().unwrap();
        let failed = self.screens.failed.lock().unwrap().clone();
        let rows: Vec<(String, String, Option<String>)> = order
            .into_iter()
            .filter(|(id, _)| live.contains_key(id) || failed.contains_key(id))
            .map(|(id, name)| {
                let err = failed.get(&id).map(|e| format!("No screen: {e}"));
                (id, name, err)
            })
            .collect();
        drop(live);
        self.ui(move |w| {
            let m = w.get_screens();
            let old: HashMap<SharedString, ScreenItem> =
                (0..m.row_count()).filter_map(|i| m.row_data(i)).map(|r| (r.id.clone(), r)).collect();
            let items: Vec<ScreenItem> = rows
                .into_iter()
                .map(|(id, name, err)| {
                    let mut r = old.get(id.as_str()).cloned().unwrap_or_else(|| ScreenItem {
                        id: id.clone().into(),
                        status: "Connecting…".into(),
                        ..Default::default()
                    });
                    r.name = name.into();
                    if let Some(e) = err {
                        r.status = e.into();
                        r.live = false;
                    }
                    r
                })
                .collect();
            let same = m.row_count() == items.len()
                && items.iter().enumerate().all(|(i, it)| m.row_data(i).is_some_and(|r| r.id == it.id));
            if same {
                for (i, it) in items.into_iter().enumerate() {
                    if m.row_data(i).as_ref() != Some(&it) {
                        m.set_row_data(i, it);
                    }
                }
            } else {
                if !items.iter().any(|it| it.id == w.get_screens_focus()) {
                    w.set_screens_focus("".into());
                }
                w.set_screens(model(items));
            }
        });
    }

    fn with_stream(&self, id: &str, f: impl FnOnce(&Live)) {
        if let Some(l) = self.screens.live.lock().unwrap().get(id) {
            f(l);
        }
    }

    /// Frame size of a live stream (debug walkthrough uses it).
    #[cfg(debug_assertions)]
    pub fn screen_frame_size(&self, id: &str) -> (u32, u32) {
        self.screens.live.lock().unwrap().get(id).map(|l| l.stream.frame_size()).unwrap_or((0, 0))
    }

    pub fn screen_touch(&self, id: &str, kind: i32, x: f32, y: f32, vw: f32, vh: f32) {
        self.with_stream(id, |l| {
            let (fw, fh) = l.stream.frame_size();
            let action = match kind {
                0 => Action::Down,
                1 => Action::Up,
                _ => Action::Move,
            };
            let point = match action {
                Action::Down => scrcpy::view_to_frame(x, y, vw, vh, fw, fh),
                _ => {
                    if !l.touching.load(Ordering::SeqCst) {
                        return;
                    }
                    scrcpy::view_to_frame_clamped(x, y, vw, vh, fw, fh)
                }
            };
            let Some((px, py)) = point else { return };
            l.touching.store(action != Action::Up, Ordering::SeqCst);
            let pos = Position { x: px, y: py, width: fw as u16, height: fh as u16 };
            let pressure = if action == Action::Up { 0.0 } else { 1.0 };
            l.stream.send(&[Control::Touch { action, pointer: POINTER_FINGER, pos, pressure }]);
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn screen_scroll(&self, id: &str, x: f32, y: f32, vw: f32, vh: f32, dx: f32, dy: f32) {
        self.with_stream(id, |l| {
            let (fw, fh) = l.stream.frame_size();
            let Some((px, py)) = scrcpy::view_to_frame(x, y, vw, vh, fw, fh) else { return };
            let pos = Position { x: px, y: py, width: fw as u16, height: fh as u16 };
            // About 40 px per wheel notch.
            l.stream.send(&[Control::Scroll { pos, h: dx / 40.0, v: dy / 40.0 }]);
        });
    }

    pub fn screen_key(&self, id: &str, text: &str, ctrl: bool) {
        let key = |k: Key| char::from(k).to_string();
        let code = match text {
            "\u{8}" => Some(keycode::DEL),
            "\u{7f}" => Some(keycode::FORWARD_DEL),
            "\n" | "\r" => Some(keycode::ENTER),
            "\t" => Some(keycode::TAB),
            "\u{1b}" => Some(keycode::ESCAPE),
            t if t == key(Key::LeftArrow) => Some(keycode::DPAD_LEFT),
            t if t == key(Key::RightArrow) => Some(keycode::DPAD_RIGHT),
            t if t == key(Key::UpArrow) => Some(keycode::DPAD_UP),
            t if t == key(Key::DownArrow) => Some(keycode::DPAD_DOWN),
            t if t == key(Key::Home) => Some(keycode::MOVE_HOME),
            t if t == key(Key::End) => Some(keycode::MOVE_END),
            _ => None,
        };
        if let Some(code) = code {
            self.with_stream(id, |l| l.stream.send(&Control::tap_key(code)));
            return;
        }
        if ctrl {
            if text.eq_ignore_ascii_case("v") {
                let clip = arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default();
                self.screen_text(id, &clip);
            }
            return;
        }
        // Printable text only; other keys (F1, Shift, …) arrive as private-use or control chars.
        if text.chars().all(|c| !c.is_control() && !('\u{e000}'..='\u{f8ff}').contains(&c)) && !text.is_empty() {
            self.screen_text(id, text);
        }
    }

    fn screen_text(&self, id: &str, text: &str) {
        self.with_stream(id, |l| {
            let mut rest = text;
            while !rest.is_empty() {
                let mut end = rest.len().min(scrcpy::TEXT_MAX);
                while !rest.is_char_boundary(end) {
                    end -= 1;
                }
                l.stream.send(&[Control::Text(rest[..end].to_string())]);
                rest = &rest[end..];
            }
        });
    }

    pub fn screen_nav(self: &Arc<Self>, id: &str, what: &str) {
        let keys = |k| Control::tap_key(k).to_vec();
        let msgs = match what {
            "back" => vec![
                Control::BackOrScreenOn { action: Action::Down },
                Control::BackOrScreenOn { action: Action::Up },
            ],
            "home" => keys(keycode::HOME),
            "recents" => keys(keycode::APP_SWITCH),
            "rotate" => vec![Control::Rotate],
            "volume-up" => keys(keycode::VOLUME_UP),
            "volume-down" => keys(keycode::VOLUME_DOWN),
            "power" => keys(keycode::POWER),
            "screenshot" => {
                self.screenshot(id);
                return;
            }
            _ => return,
        };
        self.with_stream(id, |l| l.stream.send(&msgs));
    }

    fn screenshot(self: &Arc<Self>, id: &str) {
        let Some((name, serial)) = self.screens.live.lock().unwrap().get(id).map(|l| (l.name.clone(), l.serial.clone()))
        else {
            return;
        };
        self.bg(move |c| {
            let adb = c.paths.sdk_root().join("platform-tools").join("adb.exe");
            match take_screenshot(&adb, &serial, &name) {
                Ok(path) => c.snack(format!(
                    "Screenshot saved to {}",
                    path.parent().map(|p| p.display().to_string()).unwrap_or_default()
                )),
                Err(e) => c.snack(format!("Screenshot failed: {e}")),
            }
        });
    }
}

fn take_screenshot(adb: &std::path::Path, serial: &str, name: &str) -> Result<PathBuf, String> {
    let mut cmd = std::process::Command::new(adb);
    cmd.args(["-s", serial, "exec-out", "screencap", "-p"]);
    droiddeck_core::prereq::hide_console(&mut cmd);
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() || !out.stdout.starts_with(b"\x89PNG") {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let dir = pictures_dir().join("DroidDeck");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let path = dir.join(format!("{safe} {}.png", local_stamp()));
    std::fs::write(&path, &out.stdout).map_err(|e| e.to_string())?;
    Ok(path)
}

fn pictures_dir() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_Pictures, KF_FLAG_DEFAULT};
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None) {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("Pictures")
}

fn local_stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}
