//! Session messages. Must agree with `spec/protocol.md` and `web/proto.js`.

pub const VERSION: u8 = 2;
pub const MAX_VIEWER_RECORD: usize = 1 << 20;
pub const MAX_HOST_RECORD: usize = 8 << 20;
pub const MAX_CLIPBOARD: usize = 512 << 10;
pub const MAX_FILE_CHUNK: usize = 64 << 10;

pub const CODEC_H264: u8 = 1;
pub const CODEC_HEVC: u8 = 2;
/// 10 bits, Display P3 with the PQ curve, 100 nits = SDR white. The colour tags say sRGB.
pub const CODEC_HEVC_HDR: u8 = 4;

pub const AUDIO_OPUS: u8 = 1;
pub const AUDIO_AAC: u8 = 2;

pub const NOTICE_INFO: u8 = 1;
pub const NOTICE_ERROR: u8 = 2;
pub const NOTICE_PERMISSION: u8 = 3;

pub const CLOSE_PROTOCOL: u16 = 4000;
pub const CLOSE_PASSWORD: u16 = 4001;
/// The access of this client was revoked, or it expired.
pub const CLOSE_REVOKED: u16 = 4005;
pub const CLOSE_REPLACED: u16 = 4002;
pub const CLOSE_BY_HOST: u16 = 4003;
/// The direct connection failed. The viewer connects again.
pub const CLOSE_DIRECT_LOST: u16 = 4004;

#[derive(Debug, Clone, PartialEq)]
pub struct StreamRequest {
    pub display: u32,
    pub max_w: u16,
    pub max_h: u16,
    pub fps: u8,
    pub codecs: u8,
    pub max_kbps: u32,
    pub audio: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub id: u32,
    pub w: u16,
    pub h: u16,
    pub main: bool,
    pub is_virtual: bool,
    /// Made by FitDisplay.
    pub fit: bool,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub id: u32,
    /// The process.
    pub app: i32,
    pub front: bool,
    pub title: String,
}

/// Messages that both sides can send.
#[derive(Debug, Clone, PartialEq)]
pub enum Common {
    Clipboard(String),
    FileBegin { id: u32, size: u64, name: String },
    FileChunk { id: u32, data: Vec<u8> },
    FileEnd { id: u32 },
    FileCancel { id: u32 },
    FileAck { id: u32, received: u64 },
    Ping(u64),
    Pong(u64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum End {
    /// As Cmd+W, so only the active tab if the window has tabs.
    Close,
    Hide,
    Quit,
}

/// One half of a display.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Half {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ViewerMsg {
    StreamRequest(StreamRequest),
    FrameAck {
        frame: u32,
        decode_queue: u8,
    },
    KeyframeRequest,
    PointerMove {
        x: u16,
        y: u16,
    },
    PointerButton {
        button: u8,
        down: bool,
        clicks: u8,
        x: u16,
        y: u16,
    },
    Scroll {
        dx: i16,
        dy: i16,
        /// 0 = none, 1 to 3 = a finger starts, moves, ends, 4 to 6 = the glide after it.
        phase: u8,
    },
    Key {
        keycode: u16,
        down: bool,
    },
    Text(String),
    ReleaseAll,
    /// For the next pointer messages, until the left button goes up.
    Pen {
        pressure: u16,
        tilt_x: i16,
        tilt_y: i16,
    },
    Pinch {
        /// Change of the scale, 10000 = 100 %.
        amount: i16,
        /// 1 = starts, 2 = moves, 3 = ends.
        phase: u8,
    },
    FileRequest,
    VirtualDisplayAdd {
        w: u16,
        h: u16,
        fps: u8,
        hidpi: bool,
        /// It stays until somebody removes it.
        keep: bool,
    },
    Privacy {
        on: bool,
    },
    /// `w` = 0 removes it.
    FitDisplay {
        display: u32,
        w: u16,
        h: u16,
        fps: u8,
        all: bool,
    },
    VirtualDisplayRemove {
        display: u32,
    },
    /// 0 = off, 1 = the streamed display, 2 = all displays.
    WatchWindows {
        mode: u8,
    },
    ActivateWindow {
        window: u32,
    },
    /// Moves a window to a display (0 = keep its display), or to one half of it.
    PlaceWindow {
        window: u32,
        display: u32,
        half: Option<Half>,
    },
    /// Closes a window, or hides or quits its app.
    EndWindow {
        window: u32,
        end: End,
    },
    /// Opens the list of all apps.
    ShowApps,
    /// The active window fills the streamed display.
    FillWindows {
        on: bool,
    },
    /// A stream or pointer message for an extra display. `display` = 0 in StreamRequest stops its stream.
    Extra {
        stream: u8,
        message: Box<ViewerMsg>,
    },
    /// The id and the origin in points of virtual displays. The main display is at 0, 0.
    ArrangeDisplays(Vec<(u32, i32, i32)>),
    /// The viewer made a one-time code.
    AddCode(String),
    /// Takes control, or goes to view mode.
    SetControl {
        on: bool,
    },
    /// The size of the screen of this viewer in points, for a display that the Mac makes for it.
    ScreenSize {
        w: u16,
        h: u16,
        fps: u8,
    },
    /// For a direct connection. `stun`: `host:port` of the STUN servers with a space between them, or empty.
    RtcOffer {
        stun: String,
        sdp: String,
    },
    /// The last message of this side through the tunnel.
    Direct,
    Common(Common),
}

/// Values of the first video stream, for the details of the status indicator.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    /// The bitrate for the encoder now, and its limit.
    pub kbps: u32,
    pub max_kbps: u32,
    /// Minimum time from sending a frame to its FrameAck. 0 = not known.
    pub min_rtt_us: u32,
    /// Bytes of the frames without FrameAck.
    pub in_flight: u32,
    /// Images that were not encoded in the last second.
    pub skipped: u16,
    /// Addresses of the direct connection as the Mac sees them, or empty.
    pub mac: String,
    pub viewer: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HostMsg {
    /// VideoConfig or VideoFrame of an extra display.
    Extra {
        stream: u8,
        message: Box<HostMsg>,
    },
    /// After each login, and after each change of the rights. `secret` is for the next logins.
    Access {
        may_control: bool,
        controls: bool,
        /// The viewer keeps the secret after the browser tab closes.
        keep: bool,
        secret: String,
    },
    RtcAnswer {
        sdp: String,
    },
    Stats(Stats),
    /// The last message of this side through the tunnel, except Ping.
    Direct,
    Displays(Vec<Display>),
    VideoConfig {
        codec: u8,
        display: u32,
        w: u16,
        h: u16,
        fps: u8,
        description: Vec<u8>,
    },
    VideoFrame {
        frame: u32,
        time: u64,
        key: bool,
        data: Vec<u8>,
    },
    AudioConfig {
        codec: u8,
        rate: u32,
        channels: u8,
        description: Vec<u8>,
    },
    AudioFrame {
        time: u64,
        data: Vec<u8>,
    },
    Privacy {
        on: bool,
    },
    Windows(Vec<Window>),
    /// Size and hot spot in points. The image has 2 pixels for each point.
    Cursor {
        w: u16,
        h: u16,
        x: u16,
        y: u16,
        png: Vec<u8>,
    },
    /// The active window is on this display now.
    ActiveDisplay {
        display: u32,
    },
    AppIcon {
        app: i32,
        name: String,
        png: Vec<u8>,
    },
    Notice {
        code: u8,
        text: String,
    },
    Common(Common),
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, tail) = self.0.split_first_chunk::<N>()?;
        self.0 = tail;
        Some(*head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.bytes().map(u8::from_be_bytes)
    }
    fn bool(&mut self) -> Option<bool> {
        self.u8().map(|v| v != 0)
    }
    fn u16(&mut self) -> Option<u16> {
        self.bytes().map(u16::from_be_bytes)
    }
    fn i16(&mut self) -> Option<i16> {
        self.bytes().map(i16::from_be_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.bytes().map(u32::from_be_bytes)
    }
    fn i32(&mut self) -> Option<i32> {
        self.bytes().map(i32::from_be_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.bytes().map(u64::from_be_bytes)
    }
    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
    /// The length in one byte, then the text.
    fn short(&mut self) -> Option<String> {
        let len = self.u8()?.into();
        let (text, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Reader(text).text()
    }
    fn text(&mut self) -> Option<String> {
        std::str::from_utf8(self.rest()).ok().map(str::to_owned)
    }
}

/// `Ok(None)` is an unknown type, which the caller ignores. `Err(())` is an invalid body.
#[allow(clippy::result_unit_err)]
pub fn decode_viewer(msg: &[u8]) -> Result<Option<ViewerMsg>, ()> {
    let mut r = Reader(msg);
    let kind = r.u8().ok_or(())?;
    if !matches!(kind, 0x10..=0x13 | 0x20..=0x27 | 0x30 | 0x40..=0x44 | 0x46 | 0x50..=0x5b | 0x60..=0x63 | 0x65..=0x66)
    {
        return Ok(None);
    }
    let msg = decode_known(kind, &mut r).ok_or(())?;
    if r.0.is_empty() {
        Ok(Some(msg))
    } else {
        Err(())
    }
}

fn decode_known(kind: u8, r: &mut Reader) -> Option<ViewerMsg> {
    use ViewerMsg::*;
    Some(match kind {
        0x10 => StreamRequest(self::StreamRequest {
            display: r.u32()?,
            max_w: r.u16()?,
            max_h: r.u16()?,
            fps: r.u8()?,
            codecs: r.u8()?,
            max_kbps: r.u32()?,
            audio: r.bool()?,
        }),
        0x11 => FrameAck {
            frame: r.u32()?,
            decode_queue: r.u8()?,
        },
        0x12 => KeyframeRequest,
        // Not 0x13 again, so the depth is limited.
        0x13 if matches!(r.0.get(1), Some(0x10..=0x12 | 0x20 | 0x21)) => {
            let (stream, kind) = (r.u8()?, r.u8()?);
            let message = Box::new(decode_known(kind, r)?);
            Extra { stream, message }
        }
        0x20 => PointerMove {
            x: r.u16()?,
            y: r.u16()?,
        },
        0x21 => PointerButton {
            button: r.u8()?,
            down: r.bool()?,
            clicks: r.u8()?,
            x: r.u16()?,
            y: r.u16()?,
        },
        0x22 => Scroll {
            dx: r.i16()?,
            dy: r.i16()?,
            phase: r.u8().filter(|&phase| phase <= 6)?,
        },
        0x23 => Key {
            keycode: r.u16()?,
            down: r.bool()?,
        },
        0x24 => Text(r.text()?),
        0x25 => ReleaseAll,
        0x26 => Pen {
            pressure: r.u16()?,
            tilt_x: r.i16()?,
            tilt_y: r.i16()?,
        },
        0x27 => Pinch {
            amount: r.i16()?,
            phase: r.u8().filter(|phase| (1..=3).contains(phase))?,
        },
        0x46 => FileRequest,
        0x50 => VirtualDisplayAdd {
            w: r.u16()?,
            h: r.u16()?,
            fps: r.u8()?,
            hidpi: r.bool()?,
            keep: r.bool()?,
        },
        0x53 => Privacy { on: r.bool()? },
        0x52 => FitDisplay {
            display: r.u32()?,
            w: r.u16()?,
            h: r.u16()?,
            fps: r.u8()?,
            all: r.bool()?,
        },
        0x51 => VirtualDisplayRemove { display: r.u32()? },
        0x54 => WatchWindows { mode: r.u8()? },
        0x65 => SetControl { on: r.bool()? },
        0x66 => ScreenSize {
            w: r.u16()?,
            h: r.u16()?,
            fps: r.u8()?,
        },
        0x55 => ActivateWindow { window: r.u32()? },
        // 128 bits as base64url. A short code would be weak.
        0x58 => {
            let mut list = Vec::new();
            while !r.0.is_empty() {
                list.push((r.u32()?, r.i32()?, r.i32()?));
            }
            ArrangeDisplays(list)
        }
        0x57 => FillWindows { on: r.bool()? },
        0x59 => ShowApps,
        0x5b => EndWindow {
            window: r.u32()?,
            end: match r.u8()? {
                1 => End::Close,
                2 => End::Hide,
                3 => End::Quit,
                _ => return None,
            },
        },
        0x5a => PlaceWindow {
            window: r.u32()?,
            display: r.u32()?,
            half: match r.u8()? {
                0 => None,
                1 => Some(Half::Left),
                2 => Some(Half::Right),
                3 => Some(Half::Top),
                4 => Some(Half::Bottom),
                _ => return None,
            },
        },
        0x56 if r.0.len() == 22 => AddCode(r.text()?),
        0x30 if r.0.len() <= MAX_CLIPBOARD => Common(self::Common::Clipboard(r.text()?)),
        0x40 => Common(self::Common::FileBegin {
            id: r.u32()?,
            size: r.u64()?,
            name: r.text()?,
        }),
        0x41 if r.0.len() <= 4 + MAX_FILE_CHUNK => Common(self::Common::FileChunk {
            id: r.u32()?,
            data: r.rest().to_vec(),
        }),
        0x42 => Common(self::Common::FileEnd { id: r.u32()? }),
        0x43 => Common(self::Common::FileCancel { id: r.u32()? }),
        0x44 => Common(self::Common::FileAck {
            id: r.u32()?,
            received: r.u64()?,
        }),
        0x60 => Common(self::Common::Ping(r.u64()?)),
        0x61 => Common(self::Common::Pong(r.u64()?)),
        0x62 => RtcOffer {
            stun: r.short()?,
            sdp: r.text()?,
        },
        0x63 => Direct,
        _ => return None,
    })
}

macro_rules! put {
    ($kind:expr $(, $part:expr)*) => {{
        let mut out: Vec<u8> = vec![$kind];
        $(out.extend_from_slice($part.as_ref());)*
        out
    }};
}

/// The length in one byte, then the text. Cuts a long text.
fn put_short(out: &mut Vec<u8>, text: &str) {
    let mut n = text.len().min(255);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    out.push(n as u8);
    out.extend_from_slice(&text.as_bytes()[..n]);
}

impl HostMsg {
    pub fn is_video(&self) -> bool {
        use HostMsg::*;
        matches!(self, Extra { .. } | VideoConfig { .. } | VideoFrame { .. })
    }

    pub fn encode(&self) -> Vec<u8> {
        match self {
            HostMsg::Extra { stream, message } => put!(0x8B, [*stream], message.encode()),
            HostMsg::RtcAnswer { sdp } => put!(0x8C, sdp),
            HostMsg::Direct => vec![0x63],
            HostMsg::Stats(s) => {
                let mut out = put!(
                    0x8D,
                    s.kbps.to_be_bytes(),
                    s.max_kbps.to_be_bytes(),
                    s.min_rtt_us.to_be_bytes(),
                    s.in_flight.to_be_bytes(),
                    s.skipped.to_be_bytes()
                );
                put_short(&mut out, &s.mac);
                put_short(&mut out, &s.viewer);
                out
            }
            HostMsg::Displays(list) => {
                let mut out = vec![0x80, list.len() as u8];
                for d in list {
                    out.extend_from_slice(&d.id.to_be_bytes());
                    out.extend_from_slice(&d.w.to_be_bytes());
                    out.extend_from_slice(&d.h.to_be_bytes());
                    out.push(d.main as u8 | (d.is_virtual as u8) << 1 | (d.fit as u8) << 2);
                    put_short(&mut out, &d.name);
                }
                out
            }
            HostMsg::Windows(list) => {
                let mut out = vec![0x87, list.len() as u8];
                for w in list {
                    out.extend_from_slice(&w.id.to_be_bytes());
                    out.extend_from_slice(&w.app.to_be_bytes());
                    out.push(w.front as u8);
                    put_short(&mut out, &w.title);
                }
                out
            }
            HostMsg::Cursor { w, h, x, y, png } => put!(
                0x8A,
                w.to_be_bytes(),
                h.to_be_bytes(),
                x.to_be_bytes(),
                y.to_be_bytes(),
                png
            ),
            HostMsg::ActiveDisplay { display } => put!(0x89, display.to_be_bytes()),
            HostMsg::AppIcon { app, name, png } => {
                let mut out = put!(0x88, app.to_be_bytes());
                put_short(&mut out, name);
                out.extend_from_slice(png);
                out
            }
            HostMsg::VideoConfig {
                codec,
                display,
                w,
                h,
                fps,
                description,
            } => put!(
                0x81,
                [*codec],
                display.to_be_bytes(),
                w.to_be_bytes(),
                h.to_be_bytes(),
                [*fps],
                description
            ),
            HostMsg::VideoFrame {
                frame,
                time,
                key,
                data,
            } => {
                put!(
                    0x82,
                    frame.to_be_bytes(),
                    time.to_be_bytes(),
                    [*key as u8],
                    data
                )
            }
            HostMsg::AudioConfig {
                codec,
                rate,
                channels,
                description,
            } => {
                put!(0x83, [*codec], rate.to_be_bytes(), [*channels], description)
            }
            HostMsg::AudioFrame { time, data } => put!(0x84, time.to_be_bytes(), data),
            HostMsg::Privacy { on } => put!(0x85, [*on as u8]),
            HostMsg::Access {
                may_control,
                controls,
                keep,
                secret,
            } => {
                let flags =
                    u8::from(*may_control) | u8::from(*controls) << 1 | u8::from(*keep) << 2;
                put!(0x86, [flags], secret)
            }
            HostMsg::Notice { code, text } => put!(0x8F, [*code], text),
            HostMsg::Common(c) => match c {
                Common::Clipboard(text) => put!(0x30, text),
                Common::FileBegin { id, size, name } => {
                    put!(0x40, id.to_be_bytes(), size.to_be_bytes(), name)
                }
                Common::FileChunk { id, data } => put!(0x41, id.to_be_bytes(), data),
                Common::FileEnd { id } => put!(0x42, id.to_be_bytes()),
                Common::FileCancel { id } => put!(0x43, id.to_be_bytes()),
                Common::FileAck { id, received } => {
                    put!(0x44, id.to_be_bytes(), received.to_be_bytes())
                }
                Common::Ping(v) => put!(0x60, v.to_be_bytes()),
                Common::Pong(v) => put!(0x61, v.to_be_bytes()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_pointer_button() {
        assert_eq!(
            decode_viewer(&[0x21, 2, 1, 2, 0x01, 0x02, 0xff, 0xff]),
            Ok(Some(ViewerMsg::PointerButton {
                button: 2,
                down: true,
                clicks: 2,
                x: 0x0102,
                y: 0xffff
            }))
        );
    }

    #[test]
    fn decodes_pen() {
        assert_eq!(
            decode_viewer(&[0x26, 0x80, 0, 0xff, 0xff, 0, 2]),
            Ok(Some(ViewerMsg::Pen {
                pressure: 0x8000,
                tilt_x: -1,
                tilt_y: 2
            }))
        );
    }

    #[test]
    fn decodes_the_arrangement() {
        let mut message = vec![0x58, 0, 0, 0, 7, 0xff, 0xff, 0xff, 0xfe, 0, 0, 0, 3];
        let list = vec![(7, -2, 3)];
        assert_eq!(
            decode_viewer(&message),
            Ok(Some(ViewerMsg::ArrangeDisplays(list)))
        );
        message.push(0);
        assert_eq!(decode_viewer(&message), Err(()));
    }

    #[test]
    fn extra_display_messages() {
        let message = Box::new(ViewerMsg::KeyframeRequest);
        assert_eq!(
            decode_viewer(&[0x13, 2, 0x12]),
            Ok(Some(ViewerMsg::Extra { stream: 2, message }))
        );
        // Not in itself, and only for video and pointer.
        for bad in [
            &[0x13][..],
            &[0x13, 2, 0x13, 2, 0x12],
            &[0x13, 2, 0x25],
            &[0x13, 2, 0x12, 0],
        ] {
            assert_eq!(decode_viewer(bad), Err(()));
        }
        let config = HostMsg::VideoConfig {
            codec: 1,
            display: 2,
            w: 3,
            h: 4,
            fps: 5,
            description: vec![6],
        };
        let expected = [&[0x8B, 2][..], &config.encode()].concat();
        let message = Box::new(config);
        assert_eq!(HostMsg::Extra { stream: 2, message }.encode(), expected);
    }

    #[test]
    fn unknown_type_is_ignored_and_bad_body_is_an_error() {
        assert_eq!(decode_viewer(&[0x7f, 1, 2]), Ok(None));
        assert_eq!(decode_viewer(&[]), Err(()));
        assert_eq!(decode_viewer(&[0x20, 0]), Err(()));
        assert_eq!(decode_viewer(&[0x12, 0]), Err(()));
        assert_eq!(decode_viewer(&[0x24, 0xff]), Err(()));
    }

    #[test]
    fn encodes_displays() {
        let msg = HostMsg::Displays(vec![Display {
            id: 1,
            w: 1920,
            h: 1080,
            main: true,
            is_virtual: true,
            fit: true,
            name: "A".into(),
        }]);
        assert_eq!(
            msg.encode(),
            [0x80, 1, 0, 0, 0, 1, 0x07, 0x80, 0x04, 0x38, 7, 1, b'A']
        );
    }

    #[test]
    fn window_messages() {
        let title = "é".repeat(200);
        let windows = HostMsg::Windows(vec![Window {
            id: 1,
            app: 2,
            front: true,
            title: title.clone(),
        }]);
        let mut expected = vec![0x87, 1, 0, 0, 0, 1, 0, 0, 0, 2, 1, 254];
        expected.extend_from_slice(&title.as_bytes()[..254]);
        assert_eq!(windows.encode(), expected);
        let icon = HostMsg::AppIcon {
            app: 2,
            name: "A".into(),
            png: vec![7, 8],
        };
        assert_eq!(icon.encode(), [0x88, 0, 0, 0, 2, 1, b'A', 7, 8]);
        assert_eq!(
            decode_viewer(&[0x55, 0, 0, 0, 9]),
            Ok(Some(ViewerMsg::ActivateWindow { window: 9 }))
        );
        assert_eq!(
            decode_viewer(&[0x57, 1]),
            Ok(Some(ViewerMsg::FillWindows { on: true }))
        );
        assert_eq!(decode_viewer(&[0x59]), Ok(Some(ViewerMsg::ShowApps)));
        let control = ViewerMsg::SetControl { on: false };
        assert_eq!(decode_viewer(&[0x65, 0]), Ok(Some(control)));
        let screen = ViewerMsg::ScreenSize {
            w: 800,
            h: 600,
            fps: 60,
        };
        assert_eq!(decode_viewer(&[0x66, 3, 32, 2, 88, 60]), Ok(Some(screen)));
        let place = |half| ViewerMsg::PlaceWindow {
            window: 9,
            display: 3,
            half,
        };
        let message = |half| [0x5a, 0, 0, 0, 9, 0, 0, 0, 3, half];
        assert_eq!(decode_viewer(&message(0)), Ok(Some(place(None))));
        let bottom = Some(place(Some(Half::Bottom)));
        assert_eq!(decode_viewer(&message(4)), Ok(bottom));
        assert_eq!(decode_viewer(&message(5)), Err(()));
        let end = |end| [0x5b, 0, 0, 0, 9, end];
        let quit = ViewerMsg::EndWindow {
            window: 9,
            end: End::Quit,
        };
        assert_eq!(decode_viewer(&end(3)), Ok(Some(quit)));
        assert_eq!(decode_viewer(&end(0)), Err(()));
        let code = "abcdefghijklmnopqrstuv";
        assert_eq!(
            decode_viewer(format!("\x56{code}").as_bytes()),
            Ok(Some(ViewerMsg::AddCode(code.into())))
        );
        assert_eq!(decode_viewer(b"\x56short"), Err(()));
        assert_eq!(
            HostMsg::ActiveDisplay { display: 3 }.encode(),
            [0x89, 0, 0, 0, 3]
        );
        let (w, h, x, y, png) = (32, 33, 4, 5, vec![7]);
        assert_eq!(
            HostMsg::Cursor { w, h, x, y, png }.encode(),
            [0x8A, 0, 32, 0, 33, 0, 4, 0, 5, 7]
        );
    }

    #[test]
    fn decodes_pinch() {
        let want = ViewerMsg::Pinch {
            amount: -2,
            phase: 2,
        };
        assert_eq!(decode_viewer(&[0x27, 0xff, 0xfe, 2]), Ok(Some(want)));
        assert_eq!(decode_viewer(&[0x27, 0, 0, 0]), Err(()));
        assert_eq!(decode_viewer(&[0x27, 0, 0, 4]), Err(()));
    }

    #[test]
    fn encodes_stats() {
        let stats = Stats {
            kbps: 1,
            max_kbps: 2,
            min_rtt_us: 3,
            in_flight: 4,
            skipped: 5,
            mac: "a".into(),
            viewer: "bc".into(),
        };
        assert_eq!(
            HostMsg::Stats(stats).encode(),
            b"\x8D\0\0\0\x01\0\0\0\x02\0\0\0\x03\0\0\0\x04\0\x05\x01a\x02bc"
        );
    }

    #[test]
    fn direct_connection_messages() {
        let sdp = "v=0".to_string();
        let offer = decode_viewer(&[b"\x62\x03a:1", sdp.as_bytes()].concat());
        let want = ViewerMsg::RtcOffer {
            stun: "a:1".into(),
            sdp: sdp.clone(),
        };
        assert_eq!(offer, Ok(Some(want)));
        assert_eq!(decode_viewer(&[0x62, 2, b'a']), Err(()));
        assert_eq!(decode_viewer(&[0x63]), Ok(Some(ViewerMsg::Direct)));
        assert_eq!(HostMsg::Direct.encode(), [0x63]);
        assert_eq!(HostMsg::RtcAnswer { sdp }.encode(), b"\x8Cv=0");
    }

    #[test]
    fn common_messages_match_in_both_directions() {
        for c in [
            Common::Clipboard("hé".into()),
            Common::FileBegin {
                id: 1,
                size: 2,
                name: "a.txt".into(),
            },
            Common::FileChunk {
                id: 1,
                data: vec![1, 2, 3],
            },
            Common::FileAck { id: 1, received: 9 },
            Common::Ping(7),
        ] {
            let bytes = HostMsg::Common(c.clone()).encode();
            assert_eq!(decode_viewer(&bytes), Ok(Some(ViewerMsg::Common(c))));
        }
    }
}
