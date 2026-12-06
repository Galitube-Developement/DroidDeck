//! A live screen: runs the scrcpy server on a phone, decodes its video and
//! sends input back.

use crate::decoder::Decoder;
use droiddeck_core::adb;
use droiddeck_core::prereq::hide_console;
use droiddeck_core::scrcpy::{self, Codec, Control, Packet, StreamOptions, VideoReader};
use droiddeck_core::yuv::nv12_to_rgba;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub enum Event {
    /// A decoded picture.
    Frame(SharedPixelBuffer<Rgba8Pixel>),
    /// Progress text while connecting.
    Status(String),
    /// The stream ended; the text says why if it was an error.
    Ended(Option<String>),
}

pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    control: Mutex<Option<TcpStream>>,
    video: Mutex<Option<TcpStream>>,
    server: Mutex<Option<Child>>,
    /// Current frame size, for touch coordinates.
    width: AtomicU32,
    height: AtomicU32,
}

/// A running stream. Dropping it does not stop it; call [`Stream::stop`].
#[derive(Clone)]
pub struct Stream {
    shared: Arc<Shared>,
}

impl Stream {
    pub fn start(adb: PathBuf, serial: String, server: PathBuf, opts: StreamOptions, sink: Sink) -> Stream {
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        std::thread::spawn(move || {
            let mut port = None;
            let r = run(&adb, &serial, &server, &opts, &s, &sink, &mut port);
            let stopped = s.stop.load(Ordering::SeqCst);
            cleanup(&adb, &serial, port, &s);
            sink(Event::Ended(if stopped { None } else { Some(r.err().unwrap_or_else(|| "The screen stream ended".into())) }));
        });
        Stream { shared }
    }

    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for sock in [&self.shared.video, &self.shared.control] {
            if let Some(s) = sock.lock().unwrap().as_ref() {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
        if let Some(c) = self.shared.server.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }

    pub fn frame_size(&self) -> (u32, u32) {
        (self.shared.width.load(Ordering::Relaxed), self.shared.height.load(Ordering::Relaxed))
    }

    pub fn send(&self, msgs: &[Control]) {
        let mut g = self.shared.control.lock().unwrap();
        if let Some(sock) = g.as_mut() {
            let bytes: Vec<u8> = msgs.iter().flat_map(|m| m.to_bytes()).collect();
            if sock.write_all(&bytes).is_err() {
                *g = None;
            }
        }
    }
}

fn cleanup(adb: &std::path::Path, serial: &str, port: Option<u16>, s: &Shared) {
    if let Some(mut c) = s.server.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    if let Some(p) = port {
        let _ = adb::run(adb, &adb::args_forward_remove(serial, p), Duration::from_secs(5));
    }
}

fn free_port() -> Result<u16, String> {
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    Ok(l.local_addr().map_err(|e| e.to_string())?.port())
}

fn connect(port: u16) -> std::io::Result<TcpStream> {
    let s = TcpStream::connect(("127.0.0.1", port))?;
    s.set_nodelay(true)?;
    Ok(s)
}

#[allow(clippy::too_many_arguments)]
fn run(
    adb_exe: &std::path::Path,
    serial: &str,
    server: &std::path::Path,
    opts: &StreamOptions,
    s: &Shared,
    sink: &Sink,
    port_out: &mut Option<u16>,
) -> Result<(), String> {
    let t = Duration::from_secs(30);
    sink(Event::Status("Starting screen…".into()));
    adb::run_all(adb_exe, &adb::args_push(serial, &server.to_string_lossy(), scrcpy::DEVICE_PATH), t)
        .map_err(|e| format!("Could not copy the screen server: {e}"))?;

    let scid = rand_scid();
    let port = free_port()?;
    adb::run_all(adb_exe, &adb::args_forward(serial, port, &scrcpy::forward_remote(scid)), t)
        .map_err(|e| format!("adb forward failed: {e}"))?;
    *port_out = Some(port);

    let cmd = scrcpy::server_command(scid, opts);
    let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
    let mut c = Command::new(adb_exe);
    c.args(adb::args_shell(serial, &refs)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    hide_console(&mut c);
    let mut child = c.spawn().map_err(|e| format!("Could not start the screen server: {e}"))?;
    let log = Arc::new(Mutex::new(String::new()));
    if let Some(mut err) = child.stderr.take() {
        let log = log.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut l = log.lock().unwrap();
                l.push_str(&String::from_utf8_lossy(&buf[..n]));
                if l.len() > 4000 {
                    let cut = l.len() - 2000;
                    let cut = (cut..l.len()).find(|&i| l.is_char_boundary(i)).unwrap_or(0);
                    l.drain(..cut);
                }
            }
        });
    }
    *s.server.lock().unwrap() = Some(child);

    // The adb forward accepts at once; the server is ready when it sends the dummy byte.
    let deadline = Instant::now() + Duration::from_secs(15);
    let video = loop {
        if s.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(c) = s.server.lock().unwrap().as_mut() {
            if let Ok(Some(_)) = c.try_wait() {
                let l = log.lock().unwrap();
                return Err(format!("The screen server stopped. {}", last_line(&l)));
            }
        }
        if let Ok(mut v) = connect(port) {
            v.set_read_timeout(Some(Duration::from_secs(2))).ok();
            let mut b = [0u8; 1];
            if v.read_exact(&mut b).is_ok() {
                v.set_read_timeout(None).ok();
                break v;
            }
        }
        if Instant::now() > deadline {
            return Err(format!("The screen server did not answer. {}", last_line(&log.lock().unwrap())));
        }
        std::thread::sleep(Duration::from_millis(150));
    };
    *s.video.lock().unwrap() = video.try_clone().ok();
    if opts.control {
        let c = connect(port).map_err(|e| format!("Could not open the control channel: {e}"))?;
        *s.control.lock().unwrap() = Some(c);
    }
    if s.stop.load(Ordering::SeqCst) {
        return Ok(());
    }

    let (mut reader, _name, codec) =
        VideoReader::open(std::io::BufReader::with_capacity(1 << 16, video)).map_err(|e| e.to_string())?;
    if codec != Some(Codec::H264) {
        return Err("The phone sent an unsupported video format".into());
    }
    let mut decoder: Option<Decoder> = None;
    loop {
        let packet = match reader.next_packet() {
            Ok(p) => p,
            Err(_) if s.stop.load(Ordering::SeqCst) => return Ok(()),
            Err(e) => return Err(format!("Screen connection lost: {e}")),
        };
        match packet {
            Packet::Session { width, height } => {
                s.width.store(width, Ordering::Relaxed);
                s.height.store(height, Ordering::Relaxed);
                match decoder.as_mut() {
                    Some(d) => d.set_display(width, height),
                    None => {
                        decoder = Some(
                            Decoder::new(width, height)
                                .map_err(|e| format!("Windows could not start the H.264 decoder: {e}"))?,
                        )
                    }
                }
            }
            Packet::Frame { data, pts, .. } => {
                let Some(d) = decoder.as_mut() else { continue };
                let mut on_frame = |f: &droiddeck_core::yuv::Nv12, m| {
                    let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(f.width as u32, f.height as u32);
                    nv12_to_rgba(f, m, px.make_mut_bytes());
                    sink(Event::Frame(px));
                };
                d.decode(&data, pts, &mut on_frame).map_err(|e| format!("Video decoding failed: {e}"))?;
            }
        }
    }
}

fn last_line(log: &str) -> String {
    log.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string()
}

/// A random 31-bit session id (scrcpy wants it positive).
fn rand_scid() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(Instant::now().elapsed().as_nanos());
    (h.finish() as u32) & 0x7fff_ffff
}
