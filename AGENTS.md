# AGENTS.md

Instructions for AI agents and people who work in this repo.

## What this is

A macOS remote desktop host in Rust. A browser is the viewer. The traffic goes through an expose-rs tunnel, or directly
to the browser (WebRTC) if that is possible.

## Read first

1. [docs/PLAN.md](docs/PLAN.md): milestones and current status.
2. [docs/DECISIONS.md](docs/DECISIONS.md): decisions by the owner. Do not change them without approval.
3. The spec for the part that you change:
   - [spec/architecture.md](spec/architecture.md): modules, threads, ownership
   - [spec/protocol.md](spec/protocol.md): encrypted session and message format
   - [spec/security.md](spec/security.md): threat model and access rules
   - [spec/app.md](spec/app.md): app, CLI, configuration

## Rules

- **Docs and code must agree.** If behavior changes, change the spec in the same commit. If they disagree, stop and find which is correct.
- **No listening network socket.** Not on localhost either. The only local endpoint is the Unix control socket.
  Exception: the UDP sockets of the direct connection (`src/direct.rs`), only after a viewer logged in and asked for it.
- **No Tailscale.** STUN and TURN only if the setting of the viewer permits it. The default is no server. See decisions 66 and 67.
- **Rust only.** Exception: the viewer in `web/` is plain HTML, CSS and JS. No framework, no bundler, no npm. Heavy computation in the viewer is Rust as WebAssembly (`qr/`). After a change in `qr/`, run `qr/build.sh` and commit `web/qr.wasm`.
- **Small footprint.** Use a macOS framework before a crate. A new dependency needs a reason in `docs/DECISIONS.md`.
- **Minimum code.** No speculative options or abstractions.
- `unsafe` is permitted only for macOS FFI. State the invariant in a short `// SAFETY:` comment.
- Never log secrets: access secrets, link, fragment, server URL path, clipboard text, typed text.
- Do not change the wire format in only one place. `spec/protocol.md`, `src/proto.rs` and `web/proto.js` change together.
- If you port code from TailRemote, keep its copyright notice and add it to the credits.
- Write docs in short, simple English.

## Checks before each commit

```sh
make -j4 check
```

It runs fmt, clippy, the Rust tests and the viewer tests. `make help` lists the other commands.

Say clearly what you did not test. Screen capture, input and audio need macOS permissions and a real browser.
