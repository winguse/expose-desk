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
| `start [options]` | Open the app if necessary, start the tunnel, print the link and QR code |
| `status` | Tunnel, viewer, permissions. Does not print the secret. |
| `link` | Print the link and QR code again |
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
| `password` | random | Minimum 12 characters. Empty = random. Keychain. |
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

- Status: tunnel state and "viewer connected", with a **Disconnect** button.
- QR code, link and **Copy** button. The link and QR code are hidden until the user selects **Show**, because both contain the secret.
- Settings form for the table above.
- Permissions: Screen Recording and Accessibility, with a button that opens System Settings.

The menu bar item shows if a viewer is connected. Its menu has Open, Disconnect and Quit.
Closing the window does not stop the app.
