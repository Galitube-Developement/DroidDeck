//! scrcpy server: download, launch arguments and the wire protocol.
//!
//! DroidDeck shows phone screens with the scrcpy server (Apache-2.0, by
//! Genymobile). The server is a small Java program pushed to the phone; it
//! streams H.264 over an adb tunnel and accepts input events back. We only use
//! the server, never the scrcpy client, so this module carries our own copy of
//! the protocol for the pinned version (see `develop.md` in the scrcpy repo).

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// The server version. It must match exactly, the server refuses others.
pub const SERVER_VERSION: &str = "5.0.1";
pub const SERVER_SHA256: &str = "764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536";
pub const SERVER_URL: &str =
    "https://github.com/Genymobile/scrcpy/releases/download/v5.0.1/scrcpy-server-v5.0.1";
/// Where the server lives on the phone.
pub const DEVICE_PATH: &str = "/data/local/tmp/droiddeck-scrcpy.jar";

/// Local file name of the cached server.
pub fn server_file(downloads: &Path) -> PathBuf {
    downloads.join(format!("scrcpy-server-v{SERVER_VERSION}"))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Return the cached server, downloading and checking it first if needed.
pub async fn fetch_server(client: &reqwest::Client, downloads: &Path) -> Result<PathBuf, String> {
    let file = server_file(downloads);
    if let Ok(bytes) = fs::read(&file) {
        if sha256_hex(&bytes) == SERVER_SHA256 {
            return Ok(file);
        }
    }
    let bytes = client
        .get(SERVER_URL)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not download the screen server: {e}"))?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    if sha256_hex(&bytes) != SERVER_SHA256 {
        return Err("The downloaded screen server failed its checksum".into());
    }
    fs::create_dir_all(downloads).map_err(|e| e.to_string())?;
    let part = file.with_extension("part");
    fs::write(&part, &bytes).map_err(|e| e.to_string())?;
    fs::rename(&part, &file).map_err(|e| e.to_string())?;
    Ok(file)
}

/// Stream settings.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamOptions {
    /// Longest side in pixels, 0 = native.
    pub max_size: u32,
    pub bit_rate: u32,
    pub max_fps: u32,
    pub control: bool,
    pub show_touches: bool,
    pub stay_awake: bool,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self { max_size: 1280, bit_rate: 6_000_000, max_fps: 60, control: true, show_touches: false, stay_awake: false }
    }
}

/// The abstract socket name for a session id; one per stream, so several
/// streams to one phone never collide.
pub fn socket_name(scid: u32) -> String {
    format!("scrcpy_{scid:08x}")
}

/// `adb forward` target for a session.
pub fn forward_remote(scid: u32) -> String {
    format!("localabstract:{}", socket_name(scid))
}

/// The shell command (after `adb shell`) that starts the server.
pub fn server_command(scid: u32, o: &StreamOptions) -> Vec<String> {
    let mut v: Vec<String> = vec![
        format!("CLASSPATH={DEVICE_PATH}"),
        "app_process".into(),
        "/".into(),
        "com.genymobile.scrcpy.Server".into(),
        SERVER_VERSION.into(),
        format!("scid={scid:08x}"),
        "log_level=info".into(),
        "tunnel_forward=true".into(),
        "audio=false".into(),
        "video_codec=h264".into(),
        format!("max_size={}", o.max_size),
        format!("video_bit_rate={}", o.bit_rate),
        format!("max_fps={}", o.max_fps),
        format!("control={}", o.control),
        // Keep the phone as it is when the stream ends.
        "cleanup=false".into(),
        "power_on=false".into(),
        // We never read the control socket, so the phone must not send on it.
        "clipboard_autosync=false".into(),
    ];
    if o.show_touches {
        v.push("show_touches=true".into());
    }
    if o.stay_awake {
        v.push("stay_awake=true".into());
    }
    v
}

// ---- Device to client -------------------------------------------------------

/// Length of the device name block sent first on the first socket.
pub const DEVICE_META_LEN: usize = 64;

/// The device name from the 64-byte, NUL-padded meta block.
pub fn parse_device_name(buf: &[u8; DEVICE_META_LEN]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(DEVICE_META_LEN);
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
    Av1,
}

pub fn parse_codec(buf: [u8; 4]) -> Option<Codec> {
    match u32::from_be_bytes(buf) {
        0x6832_3634 => Some(Codec::H264),
        0x6832_3635 => Some(Codec::H265),
        0x0061_7631 => Some(Codec::Av1),
        _ => None,
    }
}

pub const PACKET_HEADER_LEN: usize = 12;

/// A 12-byte header on the video socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Header {
    /// A new capture session (first frame, rotation, resize). No payload.
    Session { width: u32, height: u32 },
    /// A media packet; `size` payload bytes follow.
    Media { config: bool, key_frame: bool, pts: u64, size: u32 },
}

pub fn parse_header(b: &[u8; PACKET_HEADER_LEN]) -> Header {
    if b[0] & 0x80 != 0 {
        let width = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        let height = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
        return Header::Session { width, height };
    }
    let flags = u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let size = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
    Header::Media {
        config: flags & (1 << 62) != 0,
        key_frame: flags & (1 << 61) != 0,
        pts: flags & ((1 << 61) - 1),
        size,
    }
}

/// A video packet ready for the decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Packet {
    /// Frames that follow have this size.
    Session { width: u32, height: u32 },
    /// Annex-B H.264 data. Config data (SPS/PPS) is merged into the next frame.
    Frame { data: Vec<u8>, key_frame: bool, pts: u64 },
}

/// Reads the video socket: the preamble once, then packets.
pub struct VideoReader<R> {
    r: R,
    config: Option<Vec<u8>>,
}

impl<R: std::io::Read> VideoReader<R> {
    /// Read the 64-byte device name and the codec id. The dummy byte of a
    /// forward tunnel must already have been read.
    pub fn open(mut r: R) -> std::io::Result<(Self, String, Option<Codec>)> {
        let mut meta = [0u8; DEVICE_META_LEN];
        r.read_exact(&mut meta)?;
        let mut codec = [0u8; 4];
        r.read_exact(&mut codec)?;
        Ok((Self { r, config: None }, parse_device_name(&meta), parse_codec(codec)))
    }

    pub fn next_packet(&mut self) -> std::io::Result<Packet> {
        loop {
            let mut h = [0u8; PACKET_HEADER_LEN];
            self.r.read_exact(&mut h)?;
            match parse_header(&h) {
                Header::Session { width, height } => return Ok(Packet::Session { width, height }),
                Header::Media { config, key_frame, pts, size } => {
                    if size > 64 << 20 {
                        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "video packet too large"));
                    }
                    let mut data = vec![0u8; size as usize];
                    self.r.read_exact(&mut data)?;
                    if config {
                        self.config = Some(data);
                        continue;
                    }
                    if let Some(mut c) = self.config.take() {
                        c.extend_from_slice(&data);
                        data = c;
                    }
                    return Ok(Packet::Frame { data, key_frame, pts });
                }
            }
        }
    }
}

// ---- Client to device -------------------------------------------------------

/// Android `KeyEvent` codes we send.
pub mod keycode {
    pub const HOME: u32 = 3;
    pub const BACK: u32 = 4;
    pub const DPAD_UP: u32 = 19;
    pub const DPAD_DOWN: u32 = 20;
    pub const DPAD_LEFT: u32 = 21;
    pub const DPAD_RIGHT: u32 = 22;
    pub const VOLUME_UP: u32 = 24;
    pub const VOLUME_DOWN: u32 = 25;
    pub const POWER: u32 = 26;
    pub const TAB: u32 = 61;
    pub const ENTER: u32 = 66;
    pub const DEL: u32 = 67;
    pub const ESCAPE: u32 = 111;
    pub const FORWARD_DEL: u32 = 112;
    pub const MOVE_HOME: u32 = 122;
    pub const MOVE_END: u32 = 123;
    pub const APP_SWITCH: u32 = 187;
}

/// Key and touch actions (Android `KeyEvent` / `MotionEvent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Down = 0,
    Up = 1,
    Move = 2,
}

/// Pointer id that makes the server inject a plain finger touch.
pub const POINTER_FINGER: u64 = u64::MAX - 1; // -2

/// Most text the server takes in one message.
pub const TEXT_MAX: usize = 300;

/// A point on the phone screen, plus the frame size it refers to. The server
/// drops events whose frame size is not the current one (a rotation is under way).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
}

impl Position {
    fn write(&self, v: &mut Vec<u8>) {
        v.extend(self.x.to_be_bytes());
        v.extend(self.y.to_be_bytes());
        v.extend(self.width.to_be_bytes());
        v.extend(self.height.to_be_bytes());
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    Key { action: Action, keycode: u32, repeat: u32, meta: u32 },
    Text(String),
    Touch { action: Action, pointer: u64, pos: Position, pressure: f32 },
    /// Scroll amounts in wheel notches, [-16, 16].
    Scroll { pos: Position, h: f32, v: f32 },
    /// Back, or wake the screen if it is off.
    BackOrScreenOn { action: Action },
    ExpandNotifications,
    CollapsePanels,
    Rotate,
    /// Ask for a fresh key frame.
    ResetVideo,
}

fn u16fp(f: f32) -> u16 {
    ((f.clamp(0.0, 1.0) * 65536.0) as u32).min(0xffff) as u16
}

fn i16fp(f: f32) -> i16 {
    ((f.clamp(-1.0, 1.0) * 32768.0) as i32).clamp(-0x8000, 0x7fff) as i16
}

/// Cut `s` to at most `max` bytes on a char boundary.
fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl Control {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(32);
        match self {
            Control::Key { action, keycode, repeat, meta } => {
                v.push(0);
                v.push(*action as u8);
                v.extend(keycode.to_be_bytes());
                v.extend(repeat.to_be_bytes());
                v.extend(meta.to_be_bytes());
            }
            Control::Text(text) => {
                let t = truncate_utf8(text, TEXT_MAX);
                v.push(1);
                v.extend((t.len() as u32).to_be_bytes());
                v.extend(t.as_bytes());
            }
            Control::Touch { action, pointer, pos, pressure } => {
                v.push(2);
                v.push(*action as u8);
                v.extend(pointer.to_be_bytes());
                pos.write(&mut v);
                v.extend(u16fp(*pressure).to_be_bytes());
                v.extend(0u32.to_be_bytes()); // action button
                v.extend(0u32.to_be_bytes()); // buttons
            }
            Control::Scroll { pos, h, v: vs } => {
                v.push(3);
                pos.write(&mut v);
                v.extend(i16fp(h / 16.0).to_be_bytes());
                v.extend(i16fp(vs / 16.0).to_be_bytes());
                v.extend(0u32.to_be_bytes());
            }
            Control::BackOrScreenOn { action } => {
                v.push(4);
                v.push(*action as u8);
            }
            Control::ExpandNotifications => v.push(5),
            Control::CollapsePanels => v.push(7),
            Control::Rotate => v.push(11),
            Control::ResetVideo => v.push(17),
        }
        v
    }

    /// A key press: down then up.
    pub fn tap_key(keycode: u32) -> [Control; 2] {
        [
            Control::Key { action: Action::Down, keycode, repeat: 0, meta: 0 },
            Control::Key { action: Action::Up, keycode, repeat: 0, meta: 0 },
        ]
    }
}

/// Map a point in a view of `view_w`×`view_h` showing the frame scaled to fit
/// (letterboxed, centered) to frame pixels. `None` if it is outside the frame.
pub fn view_to_frame(x: f32, y: f32, view_w: f32, view_h: f32, frame_w: u32, frame_h: u32) -> Option<(i32, i32)> {
    if frame_w == 0 || frame_h == 0 || view_w <= 0.0 || view_h <= 0.0 {
        return None;
    }
    let scale = (view_w / frame_w as f32).min(view_h / frame_h as f32);
    let ox = (view_w - frame_w as f32 * scale) / 2.0;
    let oy = (view_h - frame_h as f32 * scale) / 2.0;
    let fx = ((x - ox) / scale).floor();
    let fy = ((y - oy) / scale).floor();
    if fx < 0.0 || fy < 0.0 || fx >= frame_w as f32 || fy >= frame_h as f32 {
        return None;
    }
    Some((fx as i32, fy as i32))
}

/// Like [`view_to_frame`], but a point outside the frame is moved to its edge.
/// For drags that leave the picture: the finger must still be lifted.
pub fn view_to_frame_clamped(x: f32, y: f32, view_w: f32, view_h: f32, frame_w: u32, frame_h: u32) -> Option<(i32, i32)> {
    if frame_w == 0 || frame_h == 0 || view_w <= 0.0 || view_h <= 0.0 {
        return None;
    }
    let scale = (view_w / frame_w as f32).min(view_h / frame_h as f32);
    let ox = (view_w - frame_w as f32 * scale) / 2.0;
    let oy = (view_h - frame_h as f32 * scale) / 2.0;
    let fx = ((x - ox) / scale).floor().clamp(0.0, frame_w as f32 - 1.0);
    let fy = ((y - oy) / scale).floor().clamp(0.0, frame_h as f32 - 1.0);
    Some((fx as i32, fy as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POS: Position = Position { x: 260, y: 1026, width: 1080, height: 1920 };

    #[test]
    fn command_has_version_scid_and_options() {
        let c = server_command(0x1234abcd, &StreamOptions::default());
        assert_eq!(c[0], format!("CLASSPATH={DEVICE_PATH}"));
        assert_eq!(c[4], SERVER_VERSION);
        assert!(c.contains(&"scid=1234abcd".to_string()));
        assert!(c.contains(&"tunnel_forward=true".to_string()));
        assert!(c.contains(&"max_size=1280".to_string()));
        assert!(c.contains(&"control=true".to_string()));
        assert!(!c.iter().any(|a| a.starts_with("show_touches")));
        assert_eq!(forward_remote(0xab), "localabstract:scrcpy_000000ab");
    }

    #[test]
    fn device_name_stops_at_nul() {
        let mut b = [0u8; 64];
        b[..7].copy_from_slice(b"Pixel 9");
        assert_eq!(parse_device_name(&b), "Pixel 9");
        assert_eq!(parse_device_name(&[b'a'; 64]).len(), 64);
    }

    #[test]
    fn codecs() {
        assert_eq!(parse_codec(*b"h264"), Some(Codec::H264));
        assert_eq!(parse_codec(*b"h265"), Some(Codec::H265));
        assert_eq!(parse_codec([0, b'a', b'v', b'1']), Some(Codec::Av1));
        assert_eq!(parse_codec(*b"opus"), None);
    }

    #[test]
    fn headers() {
        let mut b = [0u8; 12];
        b[0] = 0x80;
        b[4..8].copy_from_slice(&1080u32.to_be_bytes());
        b[8..12].copy_from_slice(&1920u32.to_be_bytes());
        assert_eq!(parse_header(&b), Header::Session { width: 1080, height: 1920 });

        let flags: u64 = (1 << 62) | 0;
        b[..8].copy_from_slice(&flags.to_be_bytes());
        b[8..].copy_from_slice(&29u32.to_be_bytes());
        assert_eq!(parse_header(&b), Header::Media { config: true, key_frame: false, pts: 0, size: 29 });

        let flags: u64 = (1 << 61) | 123_456;
        b[..8].copy_from_slice(&flags.to_be_bytes());
        b[8..].copy_from_slice(&5000u32.to_be_bytes());
        assert_eq!(parse_header(&b), Header::Media { config: false, key_frame: true, pts: 123_456, size: 5000 });
    }

    #[test]
    fn key_message() {
        let b = Control::Key { action: Action::Up, keycode: keycode::HOME, repeat: 5, meta: 0x41 }.to_bytes();
        assert_eq!(b, [0, 1, 0, 0, 0, 3, 0, 0, 0, 5, 0, 0, 0, 0x41]);
    }

    #[test]
    fn text_message_is_truncated_on_char_boundary() {
        assert_eq!(Control::Text("hello".into()).to_bytes(), [1, 0, 0, 0, 5, b'h', b'e', b'l', b'l', b'o']);
        let long = "é".repeat(200); // 400 bytes
        let b = Control::Text(long).to_bytes();
        assert_eq!(b.len(), 1 + 4 + 300);
        assert_eq!(u32::from_be_bytes([b[1], b[2], b[3], b[4]]), 300);
    }

    #[test]
    fn touch_message_matches_scrcpy() {
        let b = Control::Touch { action: Action::Down, pointer: 0x1234567887654321, pos: POS, pressure: 1.0 }.to_bytes();
        assert_eq!(
            b,
            [
                2, 0, 0x12, 0x34, 0x56, 0x78, 0x87, 0x65, 0x43, 0x21, 0, 0, 0x01, 0x04, 0, 0, 0x04, 0x02, 0x04, 0x38,
                0x07, 0x80, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(b.len(), 32);
        let up = Control::Touch { action: Action::Up, pointer: POINTER_FINGER, pos: POS, pressure: 0.0 }.to_bytes();
        assert_eq!(&up[2..10], &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe]);
        assert_eq!(&up[22..24], &[0, 0]);
    }

    #[test]
    fn scroll_message_matches_scrcpy() {
        let b = Control::Scroll { pos: POS, h: 16.0, v: -16.0 }.to_bytes();
        assert_eq!(b, [3, 0, 0, 0x01, 0x04, 0, 0, 0x04, 0x02, 0x04, 0x38, 0x07, 0x80, 0x7f, 0xff, 0x80, 0x00, 0, 0, 0, 0]);
    }

    #[test]
    fn small_messages() {
        assert_eq!(Control::BackOrScreenOn { action: Action::Down }.to_bytes(), [4, 0]);
        assert_eq!(Control::ExpandNotifications.to_bytes(), [5]);
        assert_eq!(Control::CollapsePanels.to_bytes(), [7]);
        assert_eq!(Control::Rotate.to_bytes(), [11]);
        assert_eq!(Control::ResetVideo.to_bytes(), [17]);
        let [d, u] = Control::tap_key(keycode::APP_SWITCH);
        assert_eq!(d.to_bytes()[1], 0);
        assert_eq!(u.to_bytes()[1], 1);
    }

    #[test]
    fn view_mapping_letterboxes() {
        // 1080x1920 frame in a 600x600 view: scale 0.3125, width 337.5, x offset 131.25.
        assert_eq!(view_to_frame(300.0, 300.0, 600.0, 600.0, 1080, 1920), Some((540, 960)));
        assert_eq!(view_to_frame(100.0, 300.0, 600.0, 600.0, 1080, 1920), None);
        assert_eq!(view_to_frame(131.25, 0.0, 600.0, 600.0, 1080, 1920), Some((0, 0)));
        assert_eq!(view_to_frame(1.0, 1.0, 0.0, 600.0, 1080, 1920), None);
        assert_eq!(view_to_frame_clamped(100.0, 900.0, 600.0, 600.0, 1080, 1920), Some((0, 1919)));
        assert_eq!(view_to_frame_clamped(300.0, 300.0, 600.0, 600.0, 1080, 1920), Some((540, 960)));
    }

    fn media(flags: u64, payload: &[u8]) -> Vec<u8> {
        let mut v = flags.to_be_bytes().to_vec();
        v.extend((payload.len() as u32).to_be_bytes());
        v.extend(payload);
        v
    }

    #[test]
    fn reader_merges_config_into_next_frame() {
        let mut s = b"Pixel".to_vec();
        s.resize(64, 0);
        s.extend(b"h264");
        s.extend([0x80, 0, 0, 0, 0, 0, 2, 0xd0, 0, 0, 5, 0]); // session 720x1280
        s.extend(media(1 << 62, &[0, 0, 0, 1, 0x67]));
        s.extend(media((1 << 61) | 7, &[0, 0, 0, 1, 0x65]));
        s.extend(media(8, &[0, 0, 0, 1, 0x41]));
        let (mut r, name, codec) = VideoReader::open(&s[..]).unwrap();
        assert_eq!((name.as_str(), codec), ("Pixel", Some(Codec::H264)));
        assert_eq!(r.next_packet().unwrap(), Packet::Session { width: 720, height: 1280 });
        assert_eq!(
            r.next_packet().unwrap(),
            Packet::Frame { data: vec![0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x65], key_frame: true, pts: 7 }
        );
        assert_eq!(r.next_packet().unwrap(), Packet::Frame { data: vec![0, 0, 0, 1, 0x41], key_frame: false, pts: 8 });
        assert!(r.next_packet().is_err());
    }

    #[test]
    fn checksum_helper() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }
}
