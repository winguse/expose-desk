# Plan

Update the status in the same commit as the work. "Done" means that the check passed.

| # | Milestone | Check | Status |
|---|---|---|---|
| M0 | Repo, specs, AI setup | Files committed | Done |
| M1 | Tunnel, HTTP, handshake, viewer login page | Test with a real `expose-server`: page loads and login works. Wrong password fails. `lsof` shows no listening TCP or UDP socket. | Not started |
| M2 | H.264 video, rate control, mouse, keyboard | Control the Mac from a browser. At a 5 Mbps limit, video delay stays below 500 ms. | Not started |
| M3 | App window, menu bar, CLI, settings, Keychain, app bundle | All commands in `spec/app.md` work. Permissions belong to expose-desk. | Not started |
| M4 | Touch and soft keyboard, clipboard, display selection, stay awake | Tested on a phone | Not started |
| M5 | System audio, file transfer in both directions | File hashes are equal. Video continues during a transfer. | Not started |
| M6 | HEVC, 120 fps, virtual display | Works, with H.264 fallback | Not started |
| M7 | HDR | First: a browser test that shows if HDR is possible. Then decide. | Not started |
| M8 | Release: signing, notarization, size and resource report | Clean install on a second Mac | Not started |

## Work split

`src/proto.rs` and the interfaces between modules come first. After that, these parts can run in parallel, because they own different files:

| Part | Files |
|---|---|
| Network | `src/tunnel.rs`, `src/http.rs`, `src/crypto.rs`, `src/session.rs` |
| Media | `src/media/`, `src/display.rs` |
| Input and data | `src/input.rs`, `src/clipboard.rs`, `src/files.rs`, `src/power.rs` |
| Viewer | `web/` |
| App | `src/main.rs`, `src/app/`, `src/cli.rs`, `src/control.rs`, `src/config.rs`, bundle script |

One person or agent does the integration, and owns `Cargo.toml`, `src/lib.rs`, `src/proto.rs` and the specs.
