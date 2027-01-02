# Session protocol, version 2

Runs on the WebSocket at `/ws`, and then also on a [direct connection](#direct-connection). Binary messages only. All integers are big-endian.
Text is UTF-8 and fills the rest of the message unless a length is given.

## Handshake

| Step | Direction | Content |
|---|---|---|
| 1 | viewer → host | `version u8 = 2`, `viewer_pub [65]` |
| 2 | host → viewer | `version u8 = 2`, `host_pub [65]` |
| 3 | viewer → host | encrypted: `viewer_proof [32]` |
| 4 | host → viewer | encrypted: `host_proof [32]` |

```
pub          = ephemeral P-256 key, uncompressed (0x04 || X || Y)
shared       = ECDH X coordinate, 32 bytes
th           = SHA-256(message1 || message2)
okm          = HKDF-SHA256(salt = th, ikm = shared, info = "expose-desk v1", length = 64)
key_v2h      = okm[0..32]
key_h2v      = okm[32..64]
viewer_proof = HMAC-SHA256(secret, "viewer" || th)
host_proof   = HMAC-SHA256(secret, "host" || th)
```

- `secret` is the text of a one-time code or of a grant: 128 random bits, base64url. The Mac makes it, except for AddCode. Thus a slow key derivation is not necessary. See "Access" in [security.md](security.md).
- The host tries the secret of each grant, then of each code, and uses the one that matched for `host_proof`. A code is used up.
- The host checks step 3 in constant time **before** it sends step 4. On failure it closes with code 4001.
- The viewer checks step 4 **before** it sends input or shows data. On failure it stops.
- After step 4, the host sends `Access`.
- `th` binds the proofs to both keys. An attacker in the middle has two different `th` values, so the proofs fail.

## Records

After step 2, each WebSocket message is one AES-256-GCM record: `ciphertext || tag[16]`, with no associated data.
Nonce = `0x00000000 || counter u64`. Each direction has its own key and counter, starting at 0. Steps 3 and 4 use counter 0.
Close the connection if decryption fails. Maximum record: 8 MiB host → viewer, 1 MiB viewer → host.

## Messages

Plaintext = `type u8` + body.

### Viewer → host

| Type | Name | Body |
|---|---|---|
| `0x10` | StreamRequest | `display u32` (0 = main), `max_w u16`, `max_h u16`, `fps u8`, `codecs u8`, `max_kbps u32`, `audio u8` |
| `0x11` | FrameAck | `frame u32`, `decode_queue u8` |
| `0x12` | KeyframeRequest | empty |
| `0x13` | Extra | `stream u8`, then one StreamRequest, FrameAck, KeyframeRequest, PointerMove or PointerButton for an extra display |
| `0x20` | PointerMove | `x u16`, `y u16` |
| `0x21` | PointerButton | `button u8` (0 left, 1 middle, 2 right), `down u8`, `clicks u8`, `x u16`, `y u16` |
| `0x22` | Scroll | `dx i16`, `dy i16`, in pixels, same sign as DOM `deltaX` and `deltaY`, `phase u8`: 0 = none (mouse wheel), 1 = a finger starts, 2 = moves, 3 = ends, 4 = the glide after it starts, 5 = continues, 6 = ends. Without a 3 or 6, ReleaseAll or a lost connection ends it. |
| `0x23` | Key | `keycode u16` (macOS virtual key code), `down u8`. For Caps Lock (`0x39`), `down` = Caps Lock is on. |
| `0x24` | Text | text to type |
| `0x25` | ReleaseAll | empty. Sent when the page loses focus. |
| `0x26` | Pen | `pressure u16`, `tilt_x i16`, `tilt_y i16` |
| `0x27` | Pinch | `amount i16`: change of the scale since the last message, 10000 = 100 %. `phase u8`: 1 = starts, 2 = moves, 3 = ends. Without a 3, ReleaseAll or a lost connection ends it. |
| `0x46` | FileRequest | empty. Asks for the files that are on the Mac clipboard. |
| `0x50` | VirtualDisplayAdd | `w u16`, `h u16`, `fps u8`, `hidpi u8`, `keep u8` |
| `0x51` | VirtualDisplayRemove | `display u32` |
| `0x53` | SetPrivacy | `on u8` |
| `0x54` | WatchWindows | `mode u8` (0 = off, 1 = the streamed display, 2 = all displays). The host sends `Windows` and `AppIcon` only while this is not 0. The viewer turns it on after login, because the bar always shows the apps. |
| `0x55` | ActivateWindow | `window u32`. Brings one window to the front. The host answers with `ActiveDisplay`, or with a Notice. |
| `0x56` | AddCode | text, 22 characters: a one-time code that the viewer made (128 random bits, base64url). Another browser can log in with it one time in the next 30 s, as with a QR code. |
| `0x57` | FillWindows | `on u8`. While it is on, the host makes the active window as large as the streamed display. |
| `0x59` | ShowApps | empty. Opens the list of all apps on the Mac: Apps (macOS 26), or Launchpad. |
| `0x5A` | PlaceWindow | `window u32`, `display u32` (0 = keep its display), `half u8` (0 = move only, 1 = left, 2 = right, 3 = top, 4 = bottom). The host answers as for ActivateWindow. |
| `0x5B` | EndWindow | `window u32`, `end u8` (1 = close, 2 = hide the app, 3 = quit the app). For 1 and 3, the host answers as for ActivateWindow. |
| `0x58` | ArrangeDisplays | for each display: `id u32`, `x i32`, `y i32` |
| `0x65` | SetControl | `on u8`. 1 takes the control, 0 goes to view mode. Ignored without the right to control: it also does not take the control from others. |
| `0x66` | ScreenSize | `w u16`, `h u16`, `fps u8`: the screen of the viewer in points. The Mac uses it if it makes a display for this viewer. Sent after each login, and in view mode after a change of the screen, the zoom or the frame rate. |
| `0x62` | RtcOffer | `stun_len u8`, `stun`, then the SDP offer. `stun` has the STUN servers for the Mac as `host:port`, with a space between them. The Mac uses the first one that answers. A TURN server can be in the list, because it also answers STUN. If it is empty, the Mac asks no server. |
| `0x52` | FitDisplay | `display u32`, `w u16`, `h u16`, `fps u8`, `all u8`. `w` = 0 removes it. |

- `x` and `y`: 0 to 65535 across the streamed display.
- `StreamRequest` with `fps = 0`, `max_w = 0`, `max_h = 0` (controller only) stops video capture and streaming while keeping mouse, trackpad, scroll, keyboard, text, and clipboard input active (screen-off trackpad & keyboard mode).
- Pen: pressure and tilt of a stylus. It applies to the next PointerMove and PointerButton messages, until the left button goes up. `pressure`: 0 to 65535. `tilt_x` and `tilt_y`: 32767 is 90 degrees, to the right and to the user.
- Caps Lock: send the state after login, after each change, and after ReleaseAll.
- Mac browsers do not report `keyup` for a key that is released while Command is down. The viewer sends these releases itself when Command goes up.
- VirtualDisplayAdd: `w` and `h` are points. With `hidpi` = 1, the display has 2 × 2 pixels for each point. With `keep` = 1, the display stays until somebody removes it, also after the session and a restart of the app. With `keep` = 0 (the screens of a double tap on "Fit screen"), it goes when the session ends.
- FitDisplay for a virtual display that stays, with `all` = 0 and `w` > 0: the display gets this size, and then follows the screen of this viewer. It keeps its id. No display mirrors it.
- FitDisplay, in all other cases: makes one HiDPI virtual display of `w` × `h` points (320 to 4096), or changes its size. Only `display` mirrors it, so it shows the windows of that display. The other displays do not change, but macOS can move them to close a gap. With `all` = 1, all displays mirror it, so the Mac has one desktop with all windows. If `all` changes, the host restores the old arrangement first. If there is one already and `display` is a different display of the list, the host restores the old one first. If `display` is not in the list, the host keeps the current one, or uses the main display. When the session ends, the host removes the virtual displays that do not stay and restores the arrangement and resolution of the others. It does this immediately if the viewer closes the WebSocket or the user of the Mac disconnects it, and after 30 s if the connection was lost, so that the viewer can connect again. The viewer sends FitDisplay after each login, with `w` = 0 if it does not want one. `Displays` does not contain displays that mirror another one.
- Extra: a prototype. The viewer selects the number `stream`. StreamRequest starts one more video stream without audio, and `display` = 0 stops it. At most 5 extra streams. All streams have separate frame numbers and rate control, and share `max_kbps` of the first one equally. Keys, text and scrolling have no display, so they use the normal messages.
- ArrangeDisplays: moves displays that VirtualDisplayAdd made, and ignores others. `x` and `y` are points from the top left corner of the main display.
- FillWindows: the window gets the display without the menu bar and the Dock, one time for each window and each size of the display. It does not change dialogs, windows with a fixed size, windows in macOS full screen and the window of expose-desk. With `on` = 0, the host gives the windows their old frames, but keeps them inside a fitted display. When the session ends, it does the same, with the same delay as for FitDisplay. The viewer sends FillWindows after each login, after FitDisplay.
- PlaceWindow: moves the window to the display and keeps its size, or makes it as large as one half of the display without the menu bar and the Dock. It also brings the window to the front. The host then does not give this window its old frame after FillWindows. The viewer sends FillWindows with `on` = 0 before a PlaceWindow with a half. Not for windows in macOS full screen and the window of expose-desk. A window that cannot have the size of the half gets its position, but stays on the display. While the host changes a frame, it turns off `AXEnhancedUserInterface` of the app, because macOS then animates the change and can stop before the end.
- EndWindow: close sends Cmd+W to the app after the window is in front, so it closes only the active tab if the window has tabs. The app can ask the user before it closes or quits. Not for the window of expose-desk.
- `codecs` bits: 1 = H.264, 2 = HEVC 8-bit, 4 = HEVC 10-bit HDR. The host uses the highest bit that it supports, and HDR only if the display supports it and macOS is 15 or later. H.264 is always the fallback. The viewer sends bit 4 only if its screen supports HDR.
- HDR video: Display P3 with the PQ curve and the BT.709 matrix, video range. 100 nits is SDR white. The colour tags in the stream say sRGB, so that the decoder of the browser does not change the values.

### Host → viewer

| Type | Name | Body |
|---|---|---|
| `0x80` | Displays | `count u8`, then for each: `id u32`, `w u16`, `h u16`, `flags u8` (1 = main, 2 = virtual, 4 = made by FitDisplay), `name_len u8`, `name` |
| `0x81` | VideoConfig | `codec u8` (one `codecs` bit), `display u32`, `w u16`, `h u16`, `fps u8`, then the `avcC` or `hvcC` data |
| `0x82` | VideoFrame | `frame u32`, `time u64` (µs), `key u8`, then length-prefixed NAL units |
| `0x83` | AudioConfig | `codec u8` (1 = Opus, 2 = AAC-LC), `rate u32`, `channels u8`, then decoder data |
| `0x84` | AudioFrame | `time u64` (µs), then one encoded packet |
| `0x85` | Privacy | `on u8`. Sent when the state changes. After login, the viewer starts with "off". |
| `0x86` | Access | `flags u8` (1 = may control, 2 = controls now, 4 = keep on the device), then the secret for the next logins. Sent first after each login, and after each change of the control. |
| `0x87` | Windows | `count u8`, then for each: `id u32`, `app u32`, `front u8`, `title_len u8`, `title` |
| `0x88` | AppIcon | `app u32`, `name_len u8`, `name`, then a PNG image. Sent one time for each app, before the first `Windows` that contains it. |
| `0x89` | ActiveDisplay | `display u32`. Sent when a different window becomes active and it is not on the streamed display. The viewer then changes to this display. |
| `0x8A` | Cursor | `w u16`, `h u16`, `x u16`, `y u16`, then a PNG image with 2 × 2 pixels for each point. Size and hot spot of the Mac pointer, in points. Sent after each change while curtain mode is on. |
| `0x8B` | ExtraVideo | `stream u8`, then one VideoConfig or VideoFrame of an extra display |
| `0x8C` | RtcAnswer | SDP answer |
| `0x8D` | Stats | `kbps u32`, `max_kbps u32`, `min_rtt_us u32`, `in_flight u32`, `skipped u16`, `mac_len u8`, `mac`, `viewer_len u8`, `viewer`. Each second while a stream runs: bitrate for the encoder and its limit, minimum time from a frame to its FrameAck, bytes without FrameAck, images that were not encoded, and the two addresses (`ip:port`) of the direct connection as the Mac sees them, or empty. |
| `0x8F` | Notice | `code u8`, then text to show. Codes: 1 information, 2 error, 3 permission missing. |

- After login, the host sends one Notice with code 3 for each missing permission (Screen Recording, Accessibility).
- The video contains the Mac pointer, but not while curtain mode is on. Then the viewer draws the image from `Cursor`.
- While `audio` in StreamRequest is on, the host mutes the sound output of the Mac. The capture is not affected. The sound comes back when the viewer turns the audio off or the session ends. If the output has no mute (most monitors), the host sends a Notice.
- AudioConfig decoder data: empty for Opus (mono or stereo, one raw packet in each AudioFrame), AudioSpecificConfig for AAC-LC.
- `Windows` has the visible windows with their middle on the streamed display or on any display, not the minimized ones or those in other spaces. The order does not change with the focus. The host looks for changes each 0.5 s.
- The host sends `Displays` after login and after each change.
- The host sends `VideoConfig` before the first frame and after each change. The next frame is a keyframe.

### Both directions

| Type | Name | Body |
|---|---|---|
| `0x30` | Clipboard | text, at most 512 KiB |
| `0x40` | FileBegin | `id u32`, `size u64`, then the file name |
| `0x41` | FileChunk | `id u32`, then at most 64 KiB |
| `0x42` | FileEnd | `id u32` |
| `0x43` | FileCancel | `id u32` |
| `0x44` | FileAck | `id u32`, `received u64` |
| `0x60` | Ping | `value u64` |
| `0x61` | Pong | `value u64`, copied from Ping |
| `0x63` | Direct | empty. The last message of this side through the tunnel. |

- The sender of a file selects `id`: the viewer below `0x80000000`, the host from `0x80000000`. Thus FileCancel is clear in both directions.
- The receiver sends FileAck after each chunk that it saved, with the total bytes received. At most 1 MiB can be without FileAck. The sender starts the next file only after the last byte has its FileAck.
- If the host cannot save an upload, it sends FileCancel and an error Notice. These can arrive after FileEnd.
- The receiver uses only the last path component of a name, and never replaces an existing file. The Mac saves to `~/Downloads`.
- If files are off on the Mac, the host answers FileBegin with FileCancel and a Notice, and answers FileRequest with a Notice. If the clipboard is off, the host ignores Clipboard.
- Ignore an unknown type. Close the connection if the body of a known type is not valid.

## View mode

A viewer without the control is in view mode. The host accepts from it only StreamRequest, FrameAck, KeyframeRequest, ScreenSize, AddCode, SetControl, RtcOffer, Direct, Ping and Pong. It ignores all others, and answers FileBegin with FileCancel. It sends no clipboard text to it, and does not mute the Mac for it. A viewer that loses the control gets FileCancel for its transfers.

In view mode the host selects the display, and ignores `display` in StreamRequest, also for a viewer with the right to control. While the selected display is not there, it shows the main display. The user of the Mac selects for each client: a new virtual display (right, left, above or below the main display), a virtual display that exists, or a copy of a Mac display. Several viewers can show the same one. The default is a copy of the main display. The host makes a new display only if the user of the Mac selected it. A change applies in 0.5 s. macOS does not show a small virtual display well, so the host scales a smaller size up, with the same shape, to at least 800 × 600 points. A new display stays until the user of the Mac or a controller removes it. It is HiDPI, and follows the screen of one client: each ScreenSize of that client changes its size. The user of the Mac can select the client, or a size that stays. If a client needs a new display, the host first uses the one that already follows it, or one whose client is gone.

## Direct connection

WebRTC data channels over UDP, without the server. It is optional: until it works, all messages use the WebSocket.

1. After login, if the user did not turn it off, the viewer sends RtcOffer with two reliable, ordered data channels, `main` and `video`. It waits at most 2 s
   for its public address. The host answers with RtcAnswer. It also
   looks up the mDNS names of the offer, so that it can send the first packet: a firewall can block the first one of the viewer. Both SDPs contain all addresses. There are no later ones.
2. When both channels are open, each side sends Direct through the WebSocket. After it, this side sends all messages through
   the data channels: video (VideoConfig, VideoFrame, ExtraVideo) through `video`, and all others through `main`.
3. A receiver keeps the messages from the data channels until Direct arrives. Thus the order does not change.

- A message on a data channel is one or more chunks: `last u8` (1 = the last chunk), then at most 16 KiB.
- DTLS encrypts the data channels. The SDPs with the certificate fingerprints go through the encrypted session, so only
  the two sides of this session can connect. The messages have no second encryption.
- The WebSocket stays open. If it closes, the session ends. The host sends Ping with value 0 always through the WebSocket,
  and the viewer answers it there, so that no proxy closes it.
- If the direct connection fails after a side sent Direct, messages are lost. The side that sees it closes the WebSocket with
  code 4004. The viewer connects again at once, and tries a direct connection again after 60 s.
- If there is no direct connection after 20 s, both sides stop this try. The viewer shows a hint one time, and tries again after 60 s.
- Only the viewer uses a TURN server as a relay. For the Mac, the relay is one more address of the viewer.

## Dead viewer

The host sends Ping each 5 s after login. If no message arrives from the viewer for 15 s, the host ends the session.
This does not limit an idle user, because the page answers Ping by itself.

## Close codes

| Code | Meaning |
|---|---|
| 4000 | Protocol error or login timeout |
| 4001 | Unknown secret, or a one-time code that is used or old |
| 4005 | The access of this client was revoked, or it expired |
| 4002 | Replaced by a new viewer, or by a new connection of the same client |
| 4003 | Disconnected by the user of the Mac, also with Esc on curtain mode |
| 4004 | The direct connection failed or its setting changed. From the viewer, the host handles it as a lost connection. |
| 1013 | Too many connections in the login state |

For all other codes, the viewer tries to connect again.
