# Architecture

```
browser ──HTTPS/WSS──► reverse proxy ► expose-server ══tunnel WS══► expose-desk
                                                                     tunnel  (expose frames)
                                                                     http    (static page, /ws)
                                                                     session (encryption, login)
                                                                     media / input / clipboard / files
```

One process, one binary, one crate. The QR code reader of the viewer is a separate small crate.

## Modules

| Path | Responsibility |
|---|---|
| `src/main.rs` | Select app or CLI mode |
| `src/tunnel.rs` | expose-client protocol, reconnect, one in-memory stream per `conn_id` |
| `src/http.rs` | Minimal HTTP/1.1: embedded static files and upgrade of `/ws` |
| `src/crypto.rs` | Handshake, key derivation, record encryption |
| `src/proto.rs` | Message encode and decode. No I/O. |
| `src/session.rs` | Login, viewer replacement, message dispatch, send priority, rate control |
| `src/media/` | `capture.rs` (ScreenCaptureKit), `video.rs` (VideoToolbox), `audio.rs`, `mute.rs` (sound output of the Mac) |
| `src/display.rs` | Display list, virtual display |
| `src/windows.rs` | Windows and app icons of a display, bring a window to the front, fill the display with the active window |
| `src/cursor.rs` | Image of the pointer, for the privacy screen |
| `src/input.rs` | CGEvent mouse, scroll, keyboard, text |
| `src/monitor.rs` | Standby of external monitors over DDC/CI |
| `src/privacy.rs` | Privacy screen: black windows, block of local input |
| `src/clipboard.rs`, `src/files.rs`, `src/power.rs` | Clipboard text, file transfer, stay awake |
| `src/config.rs` | Settings file and Keychain |
| `src/control.rs`, `src/cli.rs` | Unix control socket, CLI |
| `src/app/` | AppKit menu bar item and window |
| `web/` | Viewer. Embedded with `include_bytes!`. |
| `web/screens.js` | The windows for the extra displays |
| `web/keyboard.js` | The height above the iPhone keyboard, which iOS reports wrong after a rotation |
| `web/shortcuts.js` | The list of shortcuts, which the user can change |
| `qr/` | QR code reader for the viewer. `qr/build.sh` makes `web/qr.wasm` from it. The result is in git, so a normal build does not need the WebAssembly target. The browser loads it only for a scan. |

## Threads

- **Main:** AppKit only.
- **Network:** one tokio current-thread runtime for tunnel, HTTP, session and control socket.
- **Media:** callback queues that macOS owns. They send encoded data to the network thread through bounded channels. They never block on the network.

## Tunnel rules

- Implements expose-rs `spec/protocol.md`, and also `WRITE_ERROR` (`0x05`), which is in the expose-rs code but not in its spec.
- On `OPEN`, make an in-memory stream and give it to `http`. Do not connect to a TCP upstream.
- Send at most 16 KiB for each `DATA` frame. Obey the 256-message credit limit. Send an `ACK` after each 64 messages consumed, and at close.
- The peer ACKs only in batches of 64. Never set the credit limit below 64, or the stream stops.
- Reconnect after 1 s, doubling to 60 s. Reset the delay after a connection that worked.
- Heartbeat: ping each 15 s. Close after 2 missed pongs.

## Rate control

The tunnel can hold about 4 MiB for each stream. That is seconds of old video, so the app sets its own limit.

- The viewer sends `FrameAck` for each video frame.
- In-flight limit = bitrate × (minimum round-trip time + 100 ms), and at least one frame.
- Above the limit: skip the captured frame **before** encoding.
- If skips continue: reduce the bitrate quickly. If there are none: increase it slowly, up to the viewer's limit.
- When the screen stops changing, encode the last image 5 times again, so that it becomes sharp.
- Send priority: control, audio, video, then files. Send a file chunk only when no video waits.
- The host sends a `Ping` after each file chunk. At most half of the in-flight limit can be file data without `Pong`. This keeps the delay of video low.
- Capture and encoding run only while a viewer is logged in.
