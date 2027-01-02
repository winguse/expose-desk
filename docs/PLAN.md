# Plan

Update the status in the same commit as the work. "Done" means that the check passed. "Built" means that the code and automatic tests are complete, but the check needs a live test.

| # | Milestone | Check | Status |
|---|---|---|---|
| M0 | Repo, specs, AI setup | Files committed | Done |
| M1 | Tunnel, HTTP, handshake, viewer login page | Test with a real `expose-server`: page loads and login works. Wrong password fails. `lsof` shows no listening TCP or UDP socket. | Done, with a local server. `wss://`, multi-domain mode and a real browser: not tested |
| M2 | H.264 video, rate control, mouse, keyboard | Control the Mac from a browser. At a 5 Mbps limit, video delay stays below 500 ms. | Built |
| M3 | App window, menu bar, CLI, settings, Keychain, app bundle | All commands in `spec/app.md` work. Permissions belong to expose-desk. | Built |
| M4 | Touch and soft keyboard, clipboard, display selection, stay awake | Tested on a phone | Built |
| M5 | System audio, file transfer in both directions | File hashes are equal. Video continues during a transfer. | Built |
| M6 | HEVC, 120 fps, virtual display | Works, with H.264 fallback | Built |
| M7 | HDR | A test picture with known brightness has the same values in the browser. | Built. The values are correct in Chrome and WebKit on a Mac. A real session and a phone: not tested |
| M9 | Direct connection and adaptive quality | The dot flashes, and the delay is lower than through the tunnel. A failed direct connection goes back to the tunnel. | Built |
| M10 | Local HTTP/HTTPS/mTLS, external static viewer, GitHub Pages site | Local `127.0.0.1` HTTP, LAN HTTPS with ephemeral Name-Constrained CA + discarded key, optional mTLS (`.p12` / `.mobileconfig`), `#ws=` fragment viewer, 4-tab window, CI orphan `gh-pages` | Done (live iOS trust tested; mTLS & GitHub Pages deployment pending release) |
| M11 | Screen-off trackpad mode & Sidecar workflow | Turn video off in control mode; view-only virtual display as cross-device Sidecar without Apple ID | Built |
| M8 | Release: signing, notarization, size and resource report | Clean install on a second Mac | Not started |

## Work split

`src/proto.rs` and the interfaces between modules come first. After that, these parts can run in parallel, because they own different files:

| Part | Files |
|---|---|
| Network | `src/tunnel.rs`, `src/direct.rs`, `src/local.rs`, `src/http.rs`, `src/crypto.rs`, `src/session.rs` |
| Media | `src/media/`, `src/display.rs` |
| Input and data | `src/input.rs`, `src/clipboard.rs`, `src/files.rs`, `src/power.rs` |
| Viewer | `web/` |
| App | `src/main.rs`, `src/app/`, `src/cli.rs`, `src/control.rs`, `src/config.rs`, bundle script |

One person or agent does the integration, and owns `Cargo.toml`, `src/lib.rs`, `src/proto.rs` and the specs.

## Open points for the live test

- Direct connection: across the internet through NAT, on a phone, the local network permission of macOS, and a change of network.
- Two pointers: the video contains the Mac pointer, and a mouse user also sees the local one.
- A static screen must become sharp in about one second after fast motion.
- Android: a word possibly reaches the Mac only when it is complete.
- Bars: tested only in Chromium with simulated devices and a simulated Mac. Test the handle in full screen in Safari, Chrome and Firefox on a desktop. Test on an iPhone: safe areas, keyboard, rotation, paste, Fit screen between the bars, and the button for all apps.
- Access and view mode: clients list, revoke, take control, two viewers, and the extended display (position, removal after disconnect) on a real Mac. Only the access and login rules have automatic tests.
- Curtain mode at login, with a locked and an unlocked Mac. The Dock button, Fn Delete, Home, End, Page Up and Page Down on a real Mac.
- Fit screen: mirroring of one display and of all displays (double tap), phone rotation, and restore after disconnect. The automatic test `fits_one_display_and_restores` is ignored, because it changes the real displays.
- Extra displays (prototype): full screen on all screens in Chrome, input in all windows, reconnect, restore. Drag of a Mac window between screens, and the arrangement of the displays.
- Curtain mode: cover, block of local input, Esc for 3 seconds with a countdown, backlight, external displays in standby, state after disconnect. Only the event rules have automatic tests.
- App strip: Cmd+Tab from the keyboard of the viewer. In full screen the page asks the browser for all keys, but if a Mac browser gets Cmd+Tab is not known. Option+Tab always works.
- Three-finger gestures: iOS also uses three fingers for undo and copy in text fields. Test it on an iPhone with the keyboard open.
- Scan QR code: tested in Chrome with a simulated camera. Not tested with a real phone.
- Active window fills the display: with Fit screen, rotation, tabs, and restore after disconnect.
- Window menu: move, split, hide, close and quit on a real Mac, also with two displays, tabs and terminals.
- After Fit screen, macOS can leave windows smaller or in a different position.
- `CGDisplayBounds` after a change of the display arrangement.
