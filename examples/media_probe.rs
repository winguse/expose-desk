//! Captures the screen for 5 seconds and prints statistics.
//!
//!     cargo run --example media_probe -- [h264|hevc] [display id] [file]
//!
//! Needs the Screen Recording permission. `file` gets the video as an `.h264` or `.hevc` stream.

use expose_desk::{
    display,
    media::{Gate, Stream},
    proto::{HostMsg, StreamRequest, CODEC_H264, CODEC_HEVC},
};
use std::{fs::File, io::Write, sync::Arc, time::Duration};
use tokio::{sync::mpsc, time};

const START: [u8; 4] = [0, 0, 0, 1];

/// The parameter sets of an `avcC` or `hvcC`, with start codes.
fn parameter_sets(codec: u8, d: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // avcC: SPS count, SPS list, PPS count, PPS list. hvcC: array count, then type, count and list for each.
    let (mut at, arrays) = if codec == CODEC_H264 {
        (5, 2)
    } else {
        (23, d[22])
    };
    for _ in 0..arrays {
        let count = if codec == CODEC_H264 {
            at += 1;
            d[at - 1] & 0x1f
        } else {
            at += 3;
            d[at - 1]
        };
        for _ in 0..count {
            let len = usize::from(u16::from_be_bytes([d[at], d[at + 1]]));
            out.extend(START);
            out.extend(&d[at + 2..at + 2 + len]);
            at += 2 + len;
        }
    }
    out
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    for d in display::list() {
        println!("{d:?}");
    }
    let mut args = std::env::args().skip(1);
    let codecs = match args.next().as_deref() {
        Some("h264") => CODEC_H264,
        _ => CODEC_HEVC,
    };
    let request = StreamRequest {
        display: args.next().map_or(0, |id| id.parse().expect("display id")),
        max_w: 3840,
        max_h: 2160,
        fps: 60,
        codecs,
        max_kbps: 20_000,
        audio: true,
    };
    let mut file = args.next().map(|path| File::create(path).expect("file"));

    let (out, mut messages) = mpsc::channel(64);
    let gate = Arc::new(Gate::default());
    let _stream = match Stream::start(&request, out, gate) {
        Ok(stream) => stream,
        Err(e) => return println!("{e}"),
    };
    let (mut frames, mut keys, mut video, mut sounds, mut audio) = (0, 0, 0, 0, 0);
    let mut sets = Vec::new();
    let end = time::Instant::now() + Duration::from_secs(5);
    while let Ok(Some(msg)) = time::timeout_at(end, messages.recv()).await {
        match msg {
            HostMsg::VideoConfig {
                codec,
                w,
                h,
                description,
                ..
            } => {
                println!("video: codec {codec}, {w}x{h}");
                sets = parameter_sets(codec, &description);
            }
            HostMsg::VideoFrame { key, data, .. } => {
                frames += 1;
                keys += u32::from(key);
                video += data.len();
                if let Some(file) = &mut file {
                    if key {
                        file.write_all(&sets).expect("write");
                    }
                    let mut rest = &data[..];
                    while let Some((len, tail)) = rest.split_first_chunk::<4>() {
                        let (nal, tail) = tail.split_at(u32::from_be_bytes(*len) as usize);
                        file.write_all(&START).expect("write");
                        file.write_all(nal).expect("write");
                        rest = tail;
                    }
                }
            }
            HostMsg::AudioFrame { data, .. } => {
                sounds += 1;
                audio += data.len();
            }
            msg => println!("{msg:?}"),
        }
    }
    let kbps = |bytes: usize| bytes * 8 / 5000;
    println!(
        "{} fps, {} kbit/s, {keys} keyframes",
        frames / 5,
        kbps(video)
    );
    println!("{sounds} audio packets, {} kbit/s", kbps(audio));
}
