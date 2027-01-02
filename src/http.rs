//! Minimal HTTP/1.1 for one visitor stream: embedded files, and upgrade of `/ws`.

use crate::proto::MAX_VIEWER_RECORD;
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream},
    time::timeout,
};
use tokio_tungstenite::{
    tungstenite::{
        handshake::derive_accept_key,
        protocol::{Role, WebSocketConfig},
    },
    WebSocketStream,
};

const MAX_HEAD: usize = 16 << 10;
/// For the full request and response.
const TIMEOUT: Duration = Duration::from_secs(30);

const HEADERS: &str = "Content-Security-Policy: default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' blob:; connect-src 'self'; manifest-src 'self'; frame-ancestors 'none'\r\n\
    Referrer-Policy: no-referrer\r\n\
    X-Content-Type-Options: nosniff\r\n\
    Cache-Control: no-store\r\n\
    Connection: close\r\n";

macro_rules! files {
    ($($path:literal $file:literal $kind:literal,)*) => {
        fn file(path: &str) -> Option<(&'static str, &'static [u8])> {
            match path {
                $($path => Some(($kind, include_bytes!(concat!("../web/", $file)))),)*
                _ => None,
            }
        }
    };
}

files! {
    "/manifest.json" "manifest.json" "application/manifest+json",
    "/icon.png" "icon.png" "image/png",
    "/" "index.html" "text/html; charset=utf-8",
    "/style.css" "style.css" "text/css; charset=utf-8",
    "/app.js" "app.js" "text/javascript; charset=utf-8",
    "/stats.js" "stats.js" "text/javascript; charset=utf-8",
    "/direct.js" "direct.js" "text/javascript; charset=utf-8",
    "/keyboard.js" "keyboard.js" "text/javascript; charset=utf-8",
    "/proto.js" "proto.js" "text/javascript; charset=utf-8",
    "/crypto.js" "crypto.js" "text/javascript; charset=utf-8",
    "/video.js" "video.js" "text/javascript; charset=utf-8",
    "/audio.js" "audio.js" "text/javascript; charset=utf-8",
    "/input.js" "input.js" "text/javascript; charset=utf-8",
    "/touch.js" "touch.js" "text/javascript; charset=utf-8",
    "/hdr.js" "hdr.js" "text/javascript; charset=utf-8",
    "/files.js" "files.js" "text/javascript; charset=utf-8",
    "/scan.js" "scan.js" "text/javascript; charset=utf-8",
    "/apps.js" "apps.js" "text/javascript; charset=utf-8",
    "/screens.js" "screens.js" "text/javascript; charset=utf-8",
    "/shortcuts.js" "shortcuts.js" "text/javascript; charset=utf-8",
    "/qr.wasm" "qr.wasm" "application/wasm",
}

enum Reply {
    File(&'static str, &'static [u8]),
    Error(&'static str),
    Upgrade(String),
}

/// Serves files on a tunnel stream. Returns the WebSocket if the visitor upgrades `/ws`.
pub async fn serve(stream: DuplexStream) -> Option<WebSocketStream<DuplexStream>> {
    serve_io(stream, None).await
}

/// Serves files on any async stream. `allowed_origin` permits an external static viewer (for example GitHub Pages).
pub async fn serve_io<S>(stream: S, allowed_origin: Option<&str>) -> Option<WebSocketStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    timeout(TIMEOUT, respond(stream, allowed_origin))
        .await
        .ok()?
}

/// One request for each connection: a server in multi-domain mode always closes it anyway.
async fn respond<S>(mut stream: S, allowed_origin: Option<&str>) -> Option<WebSocketStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut buf = Vec::new();
    let end = loop {
        if stream.read_buf(&mut buf).await.ok()? == 0 {
            return None;
        }
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
    };

    let (status, kind, body) = match route(&String::from_utf8_lossy(&buf[..end]), allowed_origin) {
        Reply::Upgrade(accept) => {
            let head = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).await.ok()?;
            let config = WebSocketConfig::default()
                .read_buffer_size(16 << 10)
                .max_message_size(Some(MAX_VIEWER_RECORD))
                .max_frame_size(Some(MAX_VIEWER_RECORD));
            let rest = buf.split_off(end);
            return Some(
                WebSocketStream::from_partially_read(stream, rest, Role::Server, Some(config))
                    .await,
            );
        }
        Reply::File(kind, body) => ("200 OK", kind, body),
        Reply::Error(status) => (status, "text/plain", status.as_bytes()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{HEADERS}\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.ok()?;
    stream.write_all(body).await.ok()?;
    None
}

fn route(head: &str, allowed_origin: Option<&str>) -> Reply {
    let mut lines = head.split("\r\n");
    let mut request = lines.next().unwrap_or("").split(' ');
    let (method, target) = (request.next(), request.next().unwrap_or(""));
    if method != Some("GET") {
        return Reply::Error("405 Method Not Allowed");
    }
    let path = target.split('?').next().unwrap_or("");
    if path != "/ws" {
        return match file(path) {
            Some((kind, body)) => Reply::File(kind, body),
            None => Reply::Error("404 Not Found"),
        };
    }

    let header = |name: &str| {
        lines
            .clone()
            .filter_map(|line| line.split_once(':'))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    let origin_full = header("origin");
    let origin_host = origin_full
        .and_then(|o| o.split_once("://"))
        .map(|(_, host)| host);
    let same_origin = matches!(
        (origin_host, header("host")),
        (Some(origin), Some(host)) if origin.eq_ignore_ascii_case(host)
    );
    let external_ok = matches!(
        (origin_full, allowed_origin),
        (Some(origin), Some(allowed)) if origin.trim_end_matches('/').eq_ignore_ascii_case(allowed.trim_end_matches('/'))
    );
    if !same_origin && !external_ok {
        return Reply::Error("403 Forbidden");
    }
    match (
        header("upgrade"),
        header("sec-websocket-version"),
        header("sec-websocket-key"),
    ) {
        (Some(upgrade), Some("13"), Some(key)) if upgrade.eq_ignore_ascii_case("websocket") => {
            Reply::Upgrade(derive_accept_key(key.as_bytes()))
        }
        _ => Reply::Error("400 Bad Request"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upgrade(origin: &str) -> Reply {
        upgrade_with(origin, None)
    }

    fn upgrade_with(origin: &str, allowed: Option<&str>) -> Reply {
        route(
            &format!(
                "GET /ws HTTP/1.1\r\nHost: mac.example.com\r\n{origin}Upgrade: WebSocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
            ),
            allowed,
        )
    }

    #[test]
    fn upgrade_needs_same_origin() {
        // The key and result are the example in RFC 6455.
        assert!(matches!(
            upgrade("Origin: https://mac.example.com\r\n"),
            Reply::Upgrade(accept) if accept == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        ));
        assert!(matches!(
            upgrade_with("Origin: https://wingu.se\r\n", Some("https://wingu.se")),
            Reply::Upgrade(_)
        ));
        assert!(matches!(
            upgrade_with(
                "Origin: https://evil.example.com\r\n",
                Some("https://wingu.se")
            ),
            Reply::Error("403 Forbidden")
        ));
        for bad in [
            "",
            "Origin: null\r\n",
            "Origin: https://evil.example.com\r\n",
            "Origin: https://mac.example.com.evil.com\r\n",
            "Origin: https://mac.example.com:8443\r\n",
        ] {
            assert!(matches!(upgrade(bad), Reply::Error("403 Forbidden")));
        }
    }

    #[test]
    fn serves_only_known_paths() {
        assert!(matches!(
            route("GET / HTTP/1.1\r\n\r\n", None),
            Reply::File(..)
        ));
        assert!(matches!(
            route("GET /app.js?v=1 HTTP/1.1\r\n\r\n", None),
            Reply::File(..)
        ));
        assert!(matches!(
            route("GET /../Cargo.toml HTTP/1.1\r\n\r\n", None),
            Reply::Error("404 Not Found")
        ));
        assert!(matches!(
            route("POST / HTTP/1.1\r\n\r\n", None),
            Reply::Error("405 Method Not Allowed")
        ));
    }
}
