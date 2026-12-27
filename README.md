# expose-desk

Control your Mac from any browser, through your own [expose-rs](https://github.com/winguse/expose-rs) server.

> Status: in development. See [docs/PLAN.md](docs/PLAN.md) for what works now.

- No open ports. All traffic goes through one outgoing expose tunnel.
- End-to-end encrypted. The key is in the link, after `#`. Browsers do not send that part to the server.
- One small Rust binary: a macOS app and a CLI.
- No viewer app. Use a browser with WebCodecs.

## Requirements

- macOS 14 or later.
- An expose-rs server behind HTTPS (`wss://`). Browsers permit WebCodecs only on HTTPS pages.

- The reverse proxy must pass WebSocket upgrades and keep the original `Host` header, or login fails with 403.
  In nginx: `proxy_set_header Host $http_host;`. Caddy does this by default.

## Install

Download the zip from the GitHub releases (Apple Silicon only), and move `expose-desk.app` to Applications.
The app has no Apple notarization, so macOS blocks the first start. Allow it in
System Settings > Privacy & Security > Open Anyway.

## Build and run

```sh
make cert     # one time (`make run` also does it): macOS then keeps the permissions after a new build
make bundle
dist/expose-desk.app/Contents/MacOS/expose-desk config set server -   # paste wss://host/token, Return, Ctrl-D
make run
```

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
