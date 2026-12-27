# Security

## Goal

The expose server and any proxy cannot read or change a session without detection, if they deliver the correct web page.

## Not protected

- **Changed web page.** A hacked server can send different JS and steal the secret.
- **Metadata.** The server sees timing, sizes and visitor addresses.
- **A person with the link.** The link gives full control of the Mac.
- **Denial of service** by the server.

## Password

| Source | Rule |
|---|---|
| Not set | Random 128 bits, base64url without padding (22 characters). New at each app start. |
| Set by user | Minimum 12 characters. Saved in Keychain. |

- Link: `https://<host>/#<secret>`, percent-encoded. It is also the QR code.
- The viewer reads the fragment, removes it from the address bar with `history.replaceState`, and keeps the secret in `sessionStorage`. A failed login clears it.
- The user can select "Remember the password on this device". Then it is also in `localStorage`, without encryption. The default is off.
- No fragment and no saved secret: show the password page.

## Login attempts

- expose-rs does not give the visitor IP, so the limit is global: check at most one password proof each second. Other attempts wait.
- At most 8 connections can be in the login state. Each one has 10 seconds to send its messages. The wait for the one-second limit is extra, at most 8 seconds.
- A failed attempt never disconnects the current viewer.

## Stored data

| Data | Location |
|---|---|
| Server URL (contains the tunnel token), user password | Keychain |
| Other settings | `~/Library/Application Support/expose-desk/config` |
| Control socket | Same folder, `control.sock`, mode `0600`, folder mode `0700` |

The window masks the tunnel token in the server URL until the user selects Show.
Text copied from the window has the marker `org.nspasteboard.ConcealedType`.

## HTTP headers

`Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; manifest-src 'self'; frame-ancestors 'none'`,
`Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`.
`/ws` rejects a request if the `Origin` host is not equal to `Host`.
