# App, CLI and configuration

`expose-desk.app` contains one binary. It is a menu bar app and also the CLI.

## Mode

- With a subcommand: CLI.
- No subcommand, in a terminal: same as `start`.
- No subcommand, no terminal (Finder, login): app. It opens the window and starts the tunnel.
- `--background`: app without a window. It waits for `start`. Only the CLI uses this.

The CLI does not capture the screen. It opens the app through LaunchServices and controls it through the Unix socket.
As a result, macOS gives permissions to expose-desk and not to the terminal.

## CLI

| Command | Action |
|---|---|
| `start [options]` | Open the app if necessary, start the tunnel, print a link and a QR code (view only) |
| `status` | Tunnel, number of viewers, permissions. Does not print secrets. |
| `link [--control] [--keep <time>]` | Print a link and a QR code for a new client |
| `clients` | List the clients with a number, name, rights and time limit |
| `view <number>`, `control <number>` | Stop or permit the control of a client |
| `revoke <number>` | Remove the access of a client |
| `rename <number> <name>` | Change the name of a client |
| `shows <number> <what>` | What a client shows in view mode: `right`, `left`, `above`, `below` (a new display), `main` or a display number (a copy), `v` and a number (a virtual display) |
| `pause` | Disconnect all viewers and stop the tunnel. Grants of one session end. |
| `resume` | Start the tunnel again. `start` does this too. |
| `disconnect` | Disconnect all viewers |
| `stop` | Stop the tunnel and quit the app |
| `config` | Print the settings. Secrets are hidden. |
| `config set <key> <value>` | Change a setting |

Options for `start` are the settings below as `--key value`. They apply until the app quits and are not saved.
The server can also come from `EXPOSE_DESK_SERVER`, because other processes can see command options.
`config set server -` reads from standard input.

`<time>`: `session` (default), `5m`, `15m`, `30m`, `1h`, `2h`, `4h`, `8h`, `12h`, `1d`, `3d`, `1w`, or `long` (until revoked).

Exit codes: 0 success, 1 failure, 2 wrong usage.

## Settings

| Key | Default | Note |
|---|---|---|
| `expose-enabled` | `off` | Enable the expose-rs tunnel. By default, neither the tunnel nor the local server is enabled. |
| `server` | none | `wss://host/token` or `wss://host/token/domain`. Keychain. Required when `expose-enabled` is `on`. |
| `public-url` | from `server` | `wss://host/token` → `https://host/`; `wss://host/token/domain` → `https://domain/`. A port in `server` stays. |
| `viewer-url` | empty (built-in) | Optional external static viewer URL, e.g. `https://wingu.se/expose-desk/viewer/`. Must be `https://` (or `http://localhost`). Empty uses the built-in self-hosted viewer. |
| `local-mode` | `off` | Local listener: `off`, `http` (`127.0.0.1` only), `self-signed` (LAN HTTPS with ephemeral Name-Constrained root CA + `CA:FALSE` leaf cert; CA private key discarded), or `custom` (LAN HTTPS with cert/key imported into Keychain). |
| `local-port` | `8443` | TCP port for the local listener (1–65535). |
| `local-mtls` | `off` | Require a client certificate on LAN HTTPS modes (`self-signed` or `custom`). |
| `fps` | 60 | Maximum, 1 to 120 |
| `max-kbps` | 20000 | Maximum video bitrate |
| `audio` | `on` | |
| `files` | `on` | |
| `clipboard` | `on` | |
| `multiple` | `off` | A new viewer joins and the others stay connected. With `off`, it replaces them. |
| `hotkey` | `ctrl+option+cmd+x` | In the window, click the button and press the keys. ⌫ removes the key (`none`), and Esc cancels. A key that works in all apps and does **Disconnect All and Pause**, such as `ctrl+option+cmd+x`: a letter or digit with `ctrl`, `option` or `cmd` (and `shift` if wanted), or `f1` to `f12`. The key is the position on a US keyboard. Only the menu or the CLI resumes. It needs no permission. A change does not restart the session. It does not work while curtain mode blocks the keyboard of the Mac: hold Esc then. |

An empty value selects the default. Order: option, environment, saved value, default.
A saved change also replaces the option for that key, and restarts the session.
`ws://` and `http://` are valid only for `localhost` and `127.0.0.1`.

## Window

As other settings windows of macOS: a toolbar with four tabs, **General**, **Connection**, **Clients** and **Displays**, and the title is the name of the tab. The user can change its size: the content stays at the top and follows the width, and it scrolls if the window is not high enough. A change of the tab gives the window the height of the tab. All text is available to VoiceOver. At the top of each tab is the state (number of viewers, online, paused, or the problem). Without any enabled connection, the window opens the **Connection** tab.

There is no **Save** button: a switch applies at once, a text field when the user presses Return or leaves it.

**Connection**

- **Viewer Page**: dropdown to choose where the browser loads the viewer JS/HTML from:
  - **Built-in** (default): shows the resolved same-origin address.
  - **GitHub Pages**: shows `https://wingu.se/expose-desk/viewer/`.
  - **Custom**: reveals an input box for a user-supplied `https://` viewer URL.
  When using an external viewer, links pass `#ws=<url>&code=<code>` in the fragment so nothing is sent to the static host.
- **Expose Tunnel**: **Enable** switch (default `off`), Server URL (masked with **Show** / **Hide**), and **Public URL** dropdown (**From server** with derived URL preview, or **Custom** input box).
- **Local Server**: mode dropdown (**Off** default, **Localhost HTTP (127.0.0.1)**, **LAN HTTPS (Self-signed)**, **LAN HTTPS (Custom cert)**), resolved listen URL preview, **Port**, and **Require Client Certificate (mTLS)** toggle (LAN HTTPS modes only).
  - In **Self-signed** mode: shows SAN (`<hostname>.local` + LAN IP), SHA-256 fingerprint, **Export .crt**, **Export .mobileconfig**, and **Regenerate**.
  - In **Custom cert** mode: fields/buttons to import `cert.pem` and `key.pem` into Keychain.
  - **Require Client Certificate (mTLS)**: toggle available in LAN HTTPS modes.

**Clients**

- New client: QR code, **Show** and **Copy**, and the rights for the next client: **Can control** and the time limit. The QR code is hidden until the user selects **Show**. It hides again when a viewer connects or the window closes. **Copy** copies a new one-time link.
- Clients with access, each with:
  - its name, which the user can change. A new one is `session_<date>_<time>`, for example `session_20261230_1100`.
  - if it is connected, and when its access ends
  - what it shows in view mode: a copy of a display (default: the main display), a virtual display, or a new display at one of 4 positions
  - a **Control** check box and **Revoke**
  - when its access ends: **For this session**, **Until a time** (a date and time, then **Set**) or **Until revoked**. A time that is not in the future removes the client. So does **For this session** for a client that is not connected.

**Displays**

- Arrangement: a picture of all displays, as in System Settings. The user drags a display, except the main one, to move it. macOS closes gaps and removes overlaps.
- Virtual displays: each with its name, which the user can change (default `Virtual <number>`; the viewers show it, System Settings does not), its size, the client whose screen gives the size (or **Fixed size**), and **Remove**. **Add Display** makes one with 1920 × 1080 points. They stay until removed, also after a restart of the app.

**General**

- Rows for the settings above, with a switch for each `on`/`off` one. They show the values in use, also those from `start`. A change saves only the changed values, restarts the session, and starts the tunnel if it is stopped. A value that is not valid shows an error below the rows.
- Server URL: the token is masked, for example `wss://host/••••••/domain`, and the field is read-only. **Show** shows the full URL and permits changes. **Hide** drops a change that is not applied.
- Permissions: Screen Recording and Accessibility, each with its state and a button that opens the correct System Settings page.

Without a server, the state is "Server not set", the window tells the user what to enter, and the server field is empty and editable.

Text that the user copies from a field, and the link from **Copy**, have the concealed marker for clipboard managers.
`cargo run --example window_shot -- <folder>` draws the window into PNG files without showing it.

## Menu bar

The item is one icon, the shape of the app icon. Its look shows the state. The tooltip and accessibility label contain the state.

| State | Icon |
|---|---|
| Stopped, Server not set | dimmed, without the pointer |
| Connecting | dimmed |
| Online, no viewer | normal |
| Viewer connected | the pointer flashes |

The menu has the state, **Disconnect All and Pause** (**Resume** while paused), **Preferences…** and **Quit**. While not paused, the item shows the hot key. While paused, the icon is as for Stopped. Closing the window does not stop the app.
Closing the window does not stop the app.

## Icon

The source is `packaging/icon.svg`. `packaging/icon.sh` makes `packaging/AppIcon.icns` and `web/icon.png` from it. The results are in git.
The app icon has no background. The phone icon has one, because phones show transparent parts as black.
