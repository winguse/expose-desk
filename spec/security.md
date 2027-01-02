# Security

## Goal

The expose server and any proxy cannot read or change a session without detection, if they deliver the correct web page.

## Not protected

- **Changed web page.** A hacked server can send different JS and steal the secret.
- **Metadata.** The server sees timing, sizes and visitor addresses. For a direct connection, the STUN and TURN servers
  see the addresses of the Mac and the viewer, and the time. A TURN server also sees the sizes.
- **A person with a new link.** A link works once. With "control", it gives full control of the Mac.
- **Denial of service** by the server.

## Access

There is no password. The Mac makes all secrets: 128 random bits, base64url.

- A new client needs a **one-time code**, as a QR code (valid for 30 seconds) or a copied link (10 minutes): `https://<host>/#<code>`.
- The Mac selects the rights for each code: view only (default) or control, if the other viewers stay connected (default no), and how long: one session (default), a time from 5 minutes to 1 week, or until revoked.
- With the code, the client gets a **grant** with its own secret, through the encrypted session. A grant for one session ends 30 seconds after the connection ends, so that a lost connection or a reload can continue. **Disconnect** on the Mac ends it at once.
- The window and the CLI list the clients. The user can rename or revoke one, or change its right to control. This applies to a connected client in 1 second. A client that gets the right also gets the control.
- Only one viewer controls the Mac at a time: the last one with the right that connected or took the control. The Mac ignores changes from the others. See "View mode" in [protocol.md](protocol.md).
- A viewer in view mode cannot make or select a display. The Mac does that: by default, a copy of the main display, so a view only client sees what is on it. A controller can add, remove and resize virtual displays. A virtual display stays when no viewer is connected, and windows or the pointer can be on it.
- **Disconnect All and Pause** stops the tunnel, so nobody can connect. It also ends the direct connections. A hot key can do the same (setting `hotkey`). A controller can press it too, and then only the user of the Mac can resume.
- The viewer reads the fragment, removes it from the address bar with `history.replaceState`, and keeps the secret in `sessionStorage`. For a grant with a time limit or until revoked, it is also in `localStorage`, without encryption. A failed login clears it.
- A viewer can add a one-time code (AddCode, valid for 30 seconds). It gives the same grant, so no more rights. Picture in picture in a home screen app on iOS uses it for `x-safari-https://<host>/?pip=<display>#<code>`.
- Without a saved secret, the page shows **Scan QR code**. It reads the QR code itself, sends no picture, and accepts only a link with its own origin.
- The viewer has a field for other passwords that the user types on the Mac. It sends the text as normal typed text through the encrypted session, clears the field, and saves nothing.

## Direct connection

- The Mac opens UDP sockets only after a viewer logged in and sent RtcOffer, and closes them with the session.
- The certificate fingerprints go through the encrypted session. Without them, nobody can connect to these sockets or be in the middle.
- Packets from other senders reach the ICE and DTLS code (`str0m`, Rust) before any check of a secret. This is new attack surface.
- By default, both sides ask no server, and the Mac offers the addresses of all its networks. With "Use STUN / TURN", they
  ask the servers in the list of the user for their public address: at first `stun.cloudflare.com` and
  `stun.l.google.com`. With "Off" there is no direct connection.
- A TURN server carries only DTLS data that it cannot read. The viewer keeps its user and password in `localStorage`,
  without encryption, and does not send them to the Mac.
- The viewer learns the local addresses of the Mac. It has full control of the Mac anyway.

## Curtain mode

A viewer with the control turns it on after each login. If the user turns it off, that device remembers it. It covers all screens of the Mac and blocks its keyboard, mouse and trackpad. The viewer sees and controls the Mac as before.

- It stays on after the viewer disconnects, until a viewer turns it off. While it is on, the Mac does not lock or sleep because it is idle.
- A person at the Mac can hold Esc for 3 seconds. The cover shows a countdown. This disconnects the viewer and really locks the Mac. Curtain mode ends only when the Mac is locked.
- The pointer of the Mac is hidden, also in the video. The viewer draws it instead, with the same shape.
- The cover is fully black, and the backlight of the built-in display and of Apple displays is off. A touch of the keyboard or mouse shows the text and turns the backlight on for 10 seconds. The text moves, so that it cannot damage a screen. An external display goes to standby if it accepts this command over the video cable (DDC/CI). If it does not, it is off only while Fit screen replaces it.
- If the app crashes, these displays can stay off. The brightness keys or the power button of the monitor turn them on.
- A viewer can also use the lock screen of a locked Mac, and type the password there.
- If the Mac is locked at login, curtain mode does not start, also not after the unlock. The viewer shows a message.
- It also ends when the Mac is locked in a different way, or a different user starts to use the Mac.
- It is not a real lock. It ends without a lock if the app quits or crashes. While a password field is active, macOS does not let the app block the keyboard. The power button always works.
- The viewer does not see the windows of expose-desk while it is on.

## Login attempts

- expose-rs does not give the visitor IP, so the limit is global: check at most one proof each second. Other attempts wait.
- At most 8 connections can be in the login state. Each one has 10 seconds to send its messages. The wait for the one-second limit is extra, at most 8 seconds.
- A failed attempt never disconnects the current viewer.

## Stored data

| Data | Location |
|---|---|
| Server URL (contains the tunnel token), grants with their secrets, virtual displays, local TLS leaf/custom/client cert materials | Keychain |
| Other settings | `~/Library/Application Support/expose-desk/config` |
| Control socket | Same folder, `control.sock`, mode `0600`, folder mode `0700` |

The window masks the tunnel token in the server URL until the user selects Show.
Text copied from the window has the marker `org.nspasteboard.ConcealedType`.

## External viewer page

- By default, the Mac serves the built-in viewer on the same origin (`https://<host>/#<code>`).
- If the user configures an external viewer URL (such as the GitHub Pages preset `https://wingu.se/expose-desk/viewer/` or a custom HTTPS URL), the generated link puts both the WebSocket endpoint and the secret in the fragment: `#ws=<url>&code=<code>`. Browsers never send the fragment to the static host.
- This protects against a compromised `expose-rs` server altering the JavaScript, assuming the user trusts the external viewer origin.
- `/ws` accepts an `Origin` matching `Host`, or matching the configured external viewer origin.

## Local server

Off by default (no listening socket). When enabled in **Connection**:

- **Localhost HTTP (`127.0.0.1`)**: plain HTTP bound strictly to the loopback interface for a local reverse proxy or `ssh -L`. Loopback is a Secure Context in browsers.
- **LAN HTTPS (Self-signed)**: generates an ephemeral root CA (`CA:TRUE`, `pathlen:0`, X.509 `Name Constraints` locked to the user's listed domains/IPs) to sign the `CA:FALSE` server leaf certificate (`serverAuth`, `digitalSignature`, `keyEncipherment`, ≤ 365 days), then **immediately discards the CA private key** (never stored or exported). Exports the public CA certificate (`.crt`) and iOS `.mobileconfig` (stable per-server IDs, `com.apple.security.root`).
- **LAN HTTPS (Custom cert)**: imports the user-provided `cert.pem` and `key.pem` into Keychain.
- **Optional mTLS**: available only in LAN HTTPS modes. Requires a client certificate trusted by the Mac at the TLS handshake layer, before HTTP or `/ws` parsing. Each client gets its own revocable certificate exported once as an encrypted `.p12` or combined CA + encrypted `.p12` `.mobileconfig` (client private keys are never saved). mTLS-authenticated sessions use the constant inner HMAC placeholder `"mtls"` (relying on the TLS layer for client authentication).
- External static viewers (such as GitHub Pages) prompt the user to confirm the target WebSocket host before connecting.

## HTTP headers

`Content-Security-Policy: default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; manifest-src 'self'; frame-ancestors 'none'`,
`Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`.
`/ws` rejects a request if the `Origin` host is not equal to `Host`, unless it matches the configured external viewer origin.
