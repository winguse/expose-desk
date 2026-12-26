# App, CLI and configuration

`expose-desk.app` contains one binary. It is a menu bar app and also the CLI.

## Mode

- With a subcommand: CLI.
- No subcommand, in a terminal: same as `start`.
- No subcommand, no terminal (Finder, login): app.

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

Options for `start` are the settings below as `--key value`. They apply to this run and are not saved.
Secrets can also come from `EXPOSE_DESK_SERVER` and `EXPOSE_DESK_PASSWORD`, because other processes can see command options.
`config set server -` and `config set password -` read from standard input.

Exit codes: 0 success, 1 failure, 2 wrong usage.

## Settings

| Key | Default | Note |
|---|---|---|
| `server` | none, required | `wss://host/token` or `wss://host/token/domain`. Keychain. |
| `password` | random | Minimum 12 characters. Empty = random. Keychain. |
| `public-url` | from `server` | `wss://host/token` → `https://host/`; `wss://host/token/domain` → `https://domain/` |
| `fps` | 60 | Maximum, 1 to 120 |
| `max-kbps` | 20000 | Maximum video bitrate |
| `audio` | `on` | |
| `files` | `on` | |
| `clipboard` | `on` | |

## Window

- Status: tunnel state and "viewer connected", with a **Disconnect** button.
- QR code, link and **Copy** button. The link is hidden until the user selects **Show**.
- Settings form for the table above.
- Permissions: Screen Recording and Accessibility, with a button that opens System Settings.

The menu bar item shows if a viewer is connected. Its menu has Open, Disconnect and Quit.
Closing the window does not stop the app.
