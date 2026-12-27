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
| `start [options]` | Open the app if necessary, start the tunnel, print the link and a QR code |
| `status` | Tunnel, viewer, permissions. Does not print the secret. |
| `link` | Print the link and a new QR code. The QR code works once, for 30 seconds |
| `disconnect` | Disconnect the viewer |
| `stop` | Stop the tunnel and quit the app |
| `config` | Print the settings. Secrets are hidden. |
| `config set <key> <value>` | Change a setting |

Options for `start` are the settings below as `--key value`. They apply until the app quits and are not saved.
Secrets can also come from `EXPOSE_DESK_SERVER` and `EXPOSE_DESK_PASSWORD`, because other processes can see command options.
`config set server -` and `config set password -` read from standard input.

Exit codes: 0 success, 1 failure, 2 wrong usage.

## Settings

| Key | Default | Note |
|---|---|---|
| `server` | none, required | `wss://host/token` or `wss://host/token/domain`. Keychain. |
| `password` | random | Minimum 12 characters. The app makes a random one if there is none, and saves it. **New** in the window, or an empty value, makes a new one. Keychain. |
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

It has a fixed width. All text is available to VoiceOver.

- Status: a colored symbol, the state, and the last error or a short help text. **Disconnect Viewer** is visible only with a viewer.
- Link: QR code, **Show** and **Copy**. The QR code contains a one-time code, see [security.md](security.md). It is hidden until the user selects **Show**. It hides again when a viewer connects or the window closes. **Copy** copies the link with the password. The window never shows that link.
- Settings: a form for the table above. It shows the values in use, also those from `start`. **Save** saves only the changed values, and starts the tunnel if it is stopped. A value that is not valid shows an error next to **Save**.
- Server URL: the token is masked, for example `wss://host/••••••/domain`, and the field is read-only. **Show** shows the full URL and permits changes. **Hide** drops a change that is not saved.
- Password: hidden. **New** makes and saves a random one immediately. This disconnects the viewer, and the old link stops working.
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

The menu has the state, Copy Link, Disconnect Viewer (enabled only with a viewer), Open Window and Quit.
Closing the window does not stop the app.

## Icon

The source is `packaging/icon.svg`. `packaging/icon.sh` makes `packaging/AppIcon.icns` and `web/icon.png` from it. The results are in git.
The app icon has no background. The phone icon has one, because phones show transparent parts as black.
