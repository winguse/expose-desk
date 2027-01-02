# expose-desk

Control your Mac from any browser, through your own [expose-rs](https://github.com/winguse/expose-rs) server.

> Status: in development. See [docs/PLAN.md](docs/PLAN.md) for what works now.

- No open TCP ports. The page and the login go through one outgoing expose tunnel.
- No password. You scan a QR code, or open a one-time link. You give view or control rights, and can revoke them.
- After the login, a direct UDP connection (WebRTC) if the networks permit it. If not, the tunnel carries all traffic.
- End-to-end encrypted. The secret is in the link, after `#`. Browsers do not send that part to the server.
- Zero telemetry, zero analytics, zero tracking. No account required.
- One small Rust binary: a macOS app and a CLI.
- No viewer app. Use a browser with WebCodecs.

## Special uses

- **Remote trackpad & keyboard**: in control mode, click **Turn screen off** in the top bar to stop video streaming and turn your phone into a wireless trackpad and keyboard (conflicting buttons such as Curtain mode are hidden).
- **Sidecar without Apple ID**: assign a virtual display to a view-only client to turn any phone, tablet, or other computer into a second Mac display — no shared Apple ID required.

## Connection modes

By default, neither the **expose-rs tunnel** nor the **local server** is enabled. Under **Connection**, choose:
- **Expose Tunnel**: outgoing connection to your `expose-rs` server (no open ports).
- **Local Server**: `127.0.0.1` HTTP (for reverse proxies or `ssh -L`), LAN HTTPS with an ephemeral Name-Constrained root CA (private key discarded immediately after signing), or LAN HTTPS with your own cert/key imported into Keychain. Optional **mTLS** authenticates devices at the TLS handshake layer with one-time encrypted `.p12` / `.mobileconfig` certificates.
- **Viewer Page**: defaults to **Built-in** (self-hosted). Optionally switch to the static GitHub Pages viewer (`https://wingu.se/expose-desk/viewer/`) or a custom URL to protect against a compromised tunnel server modifying JS.

## Requirements

- macOS 14 or later.
- An expose-rs server behind HTTPS (`wss://`). Browsers permit WebCodecs only on HTTPS pages.

- The reverse proxy must pass WebSocket upgrades and keep the original `Host` header, or login fails with 403.
  In nginx: `proxy_set_header Host $http_host;`. Caddy does this by default.

## Install

With Homebrew (Apple Silicon only):

```sh
brew tap winguse/expose-desk https://github.com/winguse/expose-desk
brew install --cask expose-desk
```

Or download the zip from the GitHub releases (Apple Silicon only), and move `Expose Desk.app` to Applications.
The app has no Apple notarization, so macOS blocks the first start. Allow it in
System Settings > Privacy & Security > Open Anyway.
Then enter the URL of your expose-rs server in the Settings of the app, and select Save.

## Direct connection

The dot in the status indicator flashes while the connection is direct. For it:

- macOS 15 and later asks one time if expose-desk can find devices on the local network. Allow it.
- If the macOS firewall is on, let expose-desk accept connections.
- By default, it uses no other server. It works in a LAN or VPN, or if the Mac has a public address.
- If that is not sufficient, select **Direct connection: Use STUN / TURN** in the settings of the viewer. The Mac and the
  browser then ask a public STUN server (Cloudflare or Google) for their public addresses. You can change the list.
- Some networks permit no direct way. Then add your own TURN server to the list: `turn:host:3478 user password`.

## Build and run

```sh
make server   # one time: asks for the URL of your expose-rs server, wss://host/token
make run      # builds and starts the app, then shows the link and a QR code
```

Without the server URL, `make run` fails and tells you to set it. To change the URL, run `make server` again.
Both commands also make a local certificate one time (`make cert`), so that macOS keeps the permissions after a new build.

With this certificate, macOS still asks for access to the Keychain after each new build. To stop that, make a free
Apple certificate one time: Xcode > Settings > Accounts > add your Apple ID > Manage Certificates > + > Apple Development.
If `security find-identity -v -p codesigning` does not list it, the Apple certificate "WWDR G3" is missing.
Get it from <https://www.apple.com/certificateauthority/> and open it.
The next build uses it.

`make help` lists all commands. See [spec/app.md](spec/app.md) for the CLI and settings.

## Release

Push a tag, for example `v0.1.0`. GitHub Actions builds the app with that version and makes the release.

To sign the releases, so that updates keep the macOS permissions: in Keychain Access > My Certificates, export the
certificate as a `.p12` file with a password. Then add it to the repo:

```sh
base64 -i cert.p12 | gh secret set SIGN_CERT
gh secret set SIGN_CERT_PASSWORD   # asks for the password of the file
rm cert.p12
```

## Security limit

The server delivers the web page. It cannot read a session passively, but a hacked server
can change the page and steal the secret. Use a server that you control.
See [spec/security.md](spec/security.md).

## Credits

expose-desk was inspired by [TailRemote](https://github.com/LewisOrton/tailremote) by Lewis Orton (AGPL-3.0),
which was used as a reference. This project is not affiliated with TailRemote.

## License

[AGPL-3.0](LICENSE)
