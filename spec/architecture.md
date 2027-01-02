# Architecture

```
browser ──HTTPS/WSS──► reverse proxy ► expose-server ══tunnel WS══► expose-desk
                                                                     tunnel  (expose frames)
                                                                     http    (static page, /ws)
                                                                     session (encryption, login)
                                                                     media / input / clipboard / files
browser ◄──────────── WebRTC data channels over UDP, if possible ───────────► direct
```

One process, one binary, one crate. The QR code reader of the viewer is a separate small crate.

## Modules

| Path | Responsibility |
|---|---|
| `src/main.rs` | Select app or CLI mode |
| `src/tunnel.rs` | expose-client protocol, reconnect, one in-memory stream per `conn_id` |
| `src/http.rs` | Minimal HTTP/1.1: embedded static files and upgrade of `/ws` (with configurable viewer `Origin`) |
| `src/local.rs` | Optional local HTTP/HTTPS/mTLS listener, ephemeral Name-Constrained CA + leaf cert generation, `.crt`/`.mobileconfig` export, per-client encrypted `.p12` cert store |
| `src/direct.rs` | Direct connection: UDP sockets, STUN, WebRTC data channels (`str0m`) |
| `src/crypto.rs` | Handshake, key derivation, record encryption |
| `src/proto.rs` | Message encode and decode. No I/O. |
| `src/access.rs` | One-time codes, client grants, expiry and revocation |
| `src/session.rs` | Login, several viewers and one controller, view mode, message dispatch, send priority, rate control |
| `src/media/` | `capture.rs` (ScreenCaptureKit), `video.rs` (VideoToolbox), `audio.rs`, `mute.rs` (sound output of the Mac) |
| `src/display.rs` | Display list, virtual displays. `access.rs` has the list of those that stay. |
| `src/windows.rs` | Windows and app icons of a display, bring a window to the front, move it to a display or a half, fill the display with the active window |
| `src/cursor.rs` | Image of the pointer, for curtain mode |
| `src/input.rs` | CGEvent mouse, scroll, keyboard, text |
| `src/monitor.rs` | Standby of external monitors over DDC/CI |
| `src/privacy.rs` | Curtain mode: black windows, block of local input |
| `src/clipboard.rs`, `src/files.rs`, `src/power.rs` | Clipboard text, file transfer, stay awake |
| `src/config.rs` | Settings file and Keychain |
| `src/control.rs`, `src/cli.rs` | Unix control socket, CLI |
| `src/app/` | AppKit menu bar item and window |
| `web/` | Viewer. Embedded with `include_bytes!`. |
| `web/direct.js` | Direct connection, browser side |
| `web/stats.js` | Details of the status indicator: values and graphs |
| `web/screens.js` | The windows for the extra displays |
| `web/keyboard.js` | The height above the iPhone keyboard, which iOS reports wrong after a rotation |
| `web/shortcuts.js` | The list of shortcuts, which the user can change |
| `qr/` | QR code reader for the viewer. `qr/build.sh` makes `web/qr.wasm` from it. The result is in git, so a normal build does not need the WebAssembly target. The browser loads it only for a scan. |

## Threads

- **Main:** AppKit only.
- **Network:** one tokio current-thread runtime for tunnel, HTTP, session, direct connection and control socket.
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
- The rules are the same for the tunnel and the direct connection. After a change to the direct one, measure again.
- Each 500 ms, set the bitrate, between 300 kbit/s and the viewer's limit:
  - Congestion = skips in two periods, or all frames of a period (at least 5) wait more than 80 ms in the network.
    Then use 90% of the data rate that arrived, but at least 50% and at most 85% of the old bitrate. Do not change it in the
    next period, so that the queue can become empty.
  - No congestion, and the video uses at least half of the bitrate: add 17%, or 5% in the first 5 s after a congestion.
  - The video uses less: add 2%.
  - Measure the minimum round-trip time again after 20 periods, because the route can change.
- If the bitrate is low for the size of the picture (below 3 Mbps for 4K, or 750 kbit/s for 1080p), encode it with 75% or
  50% of the width and height. Go back with a reserve of 50%. Only the encoder starts again, not the capture.
- When the screen stops changing, encode the last image 5 times again, so that it becomes sharp.
- Send priority: control, audio, video, then files. Send a file chunk only when no video waits.
- The host sends a `Ping` after each file chunk. At most half of the in-flight limit can be file data without `Pong`. This keeps the delay of video low.
- Capture and encoding run only while a viewer is logged in.
