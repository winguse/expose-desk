# Security

## Goal

The expose server and any proxy cannot read or change a session without detection, if they deliver the correct web page.

## Not protected

- **Changed web page.** A hacked server can send different JS and steal the secret.
- **Metadata.** The server sees timing, sizes and visitor addresses. For a direct connection, the STUN and TURN servers
  see the addresses of the Mac and the viewer, and the time. A TURN server also sees the sizes.
- **A person with the link.** The link gives full control of the Mac.
- **Denial of service** by the server.

## Password

| Source | Rule |
|---|---|
| Not set | Random 128 bits, base64url without padding (22 characters). Saved in the Keychain, so the link stays the same until the user makes a new one. |
| Set by user | Minimum 12 characters. Saved in Keychain. |

- Link: `https://<host>/#<secret>`, percent-encoded.
- QR code: the same form, but the secret is a one-time code (128 random bits). It is valid for 30 seconds, or until one viewer uses it. That viewer then gets the password through the encrypted session. So a photo of the QR code is useless after that.
- The app makes codes only while the window shows the QR code (a new one each 15 seconds), and for `start` and `link` in the CLI. A viewer that is logged in can add one. A new password makes all codes invalid.
- The viewer reads the fragment, removes it from the address bar with `history.replaceState`, and keeps the secret in `sessionStorage`. A failed login clears it.
- The user can select "Remember the password on this device". Then it is also in `localStorage`, without encryption. The default is off.
- Picture in picture in a home screen app on iOS opens `x-safari-https://<host>/?pip=<display>#<code>`, because Safari does not share the storage of the app. The code is a one-time code as in the QR code, valid for 30 seconds. The viewer makes it and sends it to the Mac through the encrypted session (AddCode). The server sees only `?pip=<display>`.
- No fragment and no saved secret: show the password page. Its **Scan QR code** button opens the camera. The page reads the QR code itself, and sends no picture. It accepts only a link with its own origin, then continues as with a link.
- A QR code never contains the password, only a one-time code.
- The viewer has a field for other passwords that the user types on the Mac. It sends the text as normal typed text through the encrypted session, clears the field, and saves nothing. The browser or password manager can offer to save it.

## Direct connection

- The Mac opens UDP sockets only after a viewer logged in and sent RtcOffer, and closes them with the session.
- The certificate fingerprints go through the encrypted session. Without them, nobody can connect to these sockets or be in the middle.
- Packets from other senders reach the ICE and DTLS code (`str0m`, Rust) before any check of the password. This is new attack surface.
- By default, both sides ask no server, and the Mac offers the addresses of all its networks. With "Use STUN / TURN", they
  ask the servers in the list of the user for their public address: at first `stun.cloudflare.com` and
  `stun.l.google.com`. With "Off" there is no direct connection.
- A TURN server carries only DTLS data that it cannot read. The viewer keeps its user and password in `localStorage`,
  without encryption, and does not send them to the Mac.
- The viewer learns the local addresses of the Mac. It has full control of the Mac anyway.

## Privacy screen

The viewer turns it on after each login. If the user turns it off, that device remembers it. It covers all screens of the Mac and blocks its keyboard, mouse and trackpad. The viewer sees and controls the Mac as before.

- It stays on after the viewer disconnects, until a viewer turns it off. While it is on, the Mac does not lock or sleep because it is idle.
- A person at the Mac can hold Esc for 3 seconds. The cover shows a countdown. This disconnects the viewer and really locks the Mac. The privacy screen ends only when the Mac is locked.
- The pointer of the Mac is hidden, also in the video. The viewer draws it instead, with the same shape.
- The cover is fully black, and the backlight of the built-in display and of Apple displays is off. A touch of the keyboard or mouse shows the text and turns the backlight on for 10 seconds. The text moves, so that it cannot damage a screen. An external display goes to standby if it accepts this command over the video cable (DDC/CI). If it does not, it is off only while Fit screen replaces it.
- If the app crashes, these displays can stay off. The brightness keys or the power button of the monitor turn them on.
- A viewer can also use the lock screen of a locked Mac, and type the password there.
- If the Mac is locked at login, the privacy screen does not start, also not after the unlock. The viewer shows a message.
- It also ends when the Mac is locked in a different way, or a different user starts to use the Mac.
- It is not a real lock. It ends without a lock if the app quits or crashes. While a password field is active, macOS does not let the app block the keyboard. The power button always works.
- The viewer does not see the windows of expose-desk while it is on.

## Login attempts

- expose-rs does not give the visitor IP, so the limit is global: check at most one password proof each second. Other attempts wait.
- At most 8 connections can be in the login state. Each one has 10 seconds to send its messages. The wait for the one-second limit is extra, at most 8 seconds.
- A failed attempt never disconnects the current viewer.

## Stored data

| Data | Location |
|---|---|
| Server URL (contains the tunnel token), password | Keychain |
| Other settings | `~/Library/Application Support/expose-desk/config` |
| Control socket | Same folder, `control.sock`, mode `0600`, folder mode `0700` |

The window masks the tunnel token in the server URL until the user selects Show.
Text copied from the window has the marker `org.nspasteboard.ConcealedType`.

## HTTP headers

`Content-Security-Policy: default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; manifest-src 'self'; frame-ancestors 'none'`,
`Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`.
`/ws` rejects a request if the `Origin` host is not equal to `Host`.
