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
| `link [--control] [--multiple] [--keep <time>]` | Print a link and a QR code for a new client |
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
| `server` | none, required | `wss://host/token` or `wss://host/token/domain`. Keychain. |
| `public-url` | from `server` | `wss://host/token` → `https://host/`; `wss://host/token/domain` → `https://domain/`. A port in `server` stays. |
| `fps` | 60 | Maximum, 1 to 120 |
| `max-kbps` | 20000 | Maximum video bitrate |
| `audio` | `on` | |
| `files` | `on` | |
| `clipboard` | `on` | |

An empty value selects the default. Order: option, environment, saved value, default.
A saved change also replaces the option for that key, and restarts the session.
`ws://` and `http://` are valid only for `localhost` and `127.0.0.1`.

## Window

The title is "expose-desk Settings". The user can change its size: the right column and the client names get the free width, and the content scrolls if it is high. All text is available to VoiceOver.

- New client: QR code, **Show** and **Copy**, and the rights for the next client: **Can control**, **Keep other viewers connected**, and the time limit. The QR code is hidden until the user selects **Show**. It hides again when a viewer connects or the window closes. **Copy** copies a new one-time link.
- Clients: first the state (number of viewers, online, paused, or the problem). Then each client with:
  - its name, which the user can change. A new one is `session_<date>_<time>`, for example `session_20261230_1100`.
  - if it is connected, and when its access ends
  - what it shows in view mode: a new display at one of 4 positions, a virtual display, or a copy of a display
  - a **Control** check box and **Revoke**
- Virtual displays: each with its size, position (right, left, above, below), the client whose screen gives the size (or **Fixed size**), and **Remove**. **Add** makes one with 1920 × 1080 points. They stay until removed, also after a restart of the app.
- Settings: a form for the table above. It shows the values in use, also those from `start`. **Save** saves only the changed values, and starts the tunnel if it is stopped. A value that is not valid shows an error next to **Save**.
- Server URL: the token is masked, for example `wss://host/••••••/domain`, and the field is read-only. **Show** shows the full URL and permits changes. **Hide** drops a change that is not saved.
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

The menu has the state, **Disconnect All and Pause** (**Resume** while paused), **Settings…** and **Quit**. While paused, the icon is as for Stopped. Closing the window does not stop the app.
Closing the window does not stop the app.

## Icon

The source is `packaging/icon.svg`. `packaging/icon.sh` makes `packaging/AppIcon.icns` and `web/icon.png` from it. The results are in git.
The app icon has no background. The phone icon has one, because phones show transparent parts as black.
