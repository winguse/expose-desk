//! Settings file, Keychain, validation and the viewer link. See "Settings" in `spec/app.md`.

use crate::{access::Access, session::Settings};
use objc2_core_foundation::{kCFBooleanTrue, CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_security::{
    errSecItemNotFound, errSecSuccess, kSecAttrAccount, kSecAttrService, kSecClass,
    kSecClassGenericPassword, kSecReturnData, kSecValueData, SecCopyErrorMessageString, SecItemAdd,
    SecItemCopyMatching, SecItemDelete, SecItemUpdate,
};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

const SERVICE: &str = "io.github.winguse.expose-desk";

pub struct Key {
    pub name: &'static str,
    pub label: &'static str,
    /// Shown when the setting has no value.
    pub default: &'static str,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Secret,
    Text,
    OnOff,
}

const fn key(name: &'static str, label: &'static str, default: &'static str, kind: Kind) -> Key {
    Key {
        name,
        label,
        default,
        kind,
    }
}

pub const DEFAULT_VIEWER_URL: &str = "https://wingu.se/expose-desk/viewer/";

pub const KEYS: [Key; 14] = [
    key(
        "expose-enabled",
        "Enable expose-rs tunnel",
        "off",
        Kind::OnOff,
    ),
    key("server", "Server URL", "not set", Kind::Secret),
    key("public-url", "Public URL", "from server", Kind::Text),
    key("viewer-url", "Viewer URL", "built-in", Kind::Text),
    key("local-mode", "Local server", "off", Kind::Text),
    key("local-port", "Local port", "8443", Kind::Text),
    key(
        "local-mtls",
        "Require client certificate (mTLS)",
        "off",
        Kind::OnOff,
    ),
    key("fps", "Maximum fps", "60", Kind::Text),
    key("max-kbps", "Maximum kbps", "20000", Kind::Text),
    key("audio", "Audio", "on", Kind::OnOff),
    key("files", "Files", "on", Kind::OnOff),
    key("clipboard", "Clipboard", "on", Kind::OnOff),
    key(
        "multiple",
        "Keep other viewers connected",
        "off",
        Kind::OnOff,
    ),
    key(
        "hotkey",
        "Disconnect hot key",
        "ctrl+option+cmd+x",
        Kind::Text,
    ),
];

/// Validated settings by key name. An empty value selects the default.
pub type Values = BTreeMap<&'static str, String>;

pub fn find(name: &str) -> Result<&'static Key, String> {
    KEYS.iter()
        .find(|k| k.name == name)
        .ok_or_else(|| format!("Unknown setting: {name}"))
}

/// Error texts never contain the value, because it can be a secret.
pub fn check(name: &str, value: &str) -> Result<(), String> {
    let key = find(name)?;
    if value.is_empty() {
        return Ok(());
    }
    let valid = !value.contains(char::is_control)
        && match name {
            "server" => derive_public_url(value).is_some(),
            "public-url" => public_origin(value).is_some(),
            "viewer-url" => viewer_origin(value).is_some(),
            "local-mode" => matches!(value, "off" | "http" | "self-signed" | "custom"),
            "local-port" => value.parse::<u16>().is_ok_and(|p| p > 0),
            "fps" => value.parse().is_ok_and(|v: u8| (1..=120).contains(&v)),
            "max-kbps" => value.parse().is_ok_and(|v: u32| v > 0),
            "hotkey" => value == "none" || parse_hotkey(value).is_some(),
            _ => value == "on" || value == "off",
        };
    if valid {
        return Ok(());
    }
    let rule = match name {
        "server" => "must be wss://host/token or wss://host/token/domain",
        "public-url" => "must be https://host",
        "viewer-url" => "must be https://host/path",
        "local-mode" => "must be off, http, self-signed or custom",
        "local-port" => "must be a port from 1 to 65535",
        "fps" => "must be a number from 1 to 120",
        "max-kbps" => "must be a number above 0",
        "hotkey" => {
            "must be as ctrl+option+cmd+x: a letter, digit or F1 to F12, and ctrl, option or cmd"
        }
        _ => "must be on or off",
    };
    Err(format!("{} {rule}", key.name))
}

const LETTERS: [u32; 26] = [
    0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6,
];
const DIGITS: [u32; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
const FUNCTION: [u32; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
/// The modifiers of a hot key, as Carbon has them.
pub const HOTKEY_MODIFIERS: [(&str, u32); 4] = [
    ("ctrl", 0x1000),
    ("option", 0x800),
    ("shift", 0x200),
    ("cmd", 0x100),
];

/// The name of a virtual key code in a hot key: `x`, `8` or `f8`.
pub fn key_name(code: u32) -> Option<String> {
    let find = |codes: &[u32]| codes.iter().position(|&c| c == code);
    if let Some(i) = find(&LETTERS) {
        return Some(char::from(b'a' + i as u8).to_string());
    }
    if let Some(i) = find(&DIGITS) {
        return Some(i.to_string());
    }
    find(&FUNCTION).map(|i| format!("f{}", i + 1))
}

/// The modifiers as Carbon has them, and the virtual key code (the position on a US keyboard).
pub fn parse_hotkey(text: &str) -> Option<(u32, u32)> {
    let text = text.to_ascii_lowercase();
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let name = parts.pop()?;
    let mut modifiers = 0;
    for part in parts {
        let part = if part == "alt" { "option" } else { part };
        modifiers |= HOTKEY_MODIFIERS.iter().find(|m| m.0 == part)?.1;
    }
    let function = name.strip_prefix('f').and_then(|n| n.parse::<usize>().ok());
    if let Some(n) = function {
        return Some((modifiers, *FUNCTION.get(n.checked_sub(1)?)?));
    }
    // Without one of these, the key could not be typed any more.
    if modifiers & !0x200 == 0 {
        return None;
    }
    let code = match name.as_bytes() {
        [c @ b'a'..=b'z'] => LETTERS[usize::from(c - b'a')],
        [c @ b'0'..=b'9'] => DIGITS[usize::from(c - b'0')],
        _ => return None,
    };
    Some((modifiers, code))
}

/// Parses and validates `key=value`.
pub fn parse_line(line: &str) -> Result<(&'static str, String), String> {
    let (name, value) = line.split_once('=').ok_or("Expected key=value")?;
    check(name, value)?;
    Ok((find(name)?.name, value.to_owned()))
}

/// Splits `scheme://authority[/path]`. Plain text is permitted only on this computer.
fn split_url<'a>(url: &'a str, secure: &str, plain: &str) -> Option<(bool, &'a str, &'a str)> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority.split(':').next()?;
    let tls = scheme == secure;
    let local = scheme == plain && matches!(host, "localhost" | "127.0.0.1");
    let clean = rest
        .bytes()
        .all(|b| b.is_ascii_graphic() && !b"?#@\\\"<>".contains(&b));
    (clean && !host.is_empty() && (tls || local)).then_some((tls, authority, path))
}

pub fn derive_public_url(server: &str) -> Option<String> {
    let (tls, authority, path) = split_url(server, "wss", "ws")?;
    let scheme = if tls { "https" } else { "http" };
    let (token, domain) = match path.split_once('/') {
        Some((token, domain)) => (token, Some(domain)),
        None => (path, None),
    };
    if token.is_empty() || domain.is_some_and(|d| d.is_empty() || d.contains(['/', ':'])) {
        return None;
    }
    let port = authority.split_once(':').map(|(_, port)| port);
    Some(match (domain, port) {
        (None, _) => format!("{scheme}://{authority}/"),
        (Some(d), None) => format!("{scheme}://{d}/"),
        (Some(d), Some(port)) => format!("{scheme}://{d}:{port}/"),
    })
}

/// The server URL without its secret token, for the window.
pub fn mask_server(server: &str) -> String {
    let mut parts = server.splitn(5, '/');
    let mut part = || parts.next().unwrap_or("");
    let (scheme, _, host, _, domain) = (part(), part(), part(), part(), part());
    let slash = if domain.is_empty() { "" } else { "/" };
    format!("{scheme}//{host}/••••••{slash}{domain}")
}

/// Extracts `scheme://authority` from a valid external viewer URL (`https://...` or loopback `http://...`).
pub fn viewer_origin(url: &str) -> Option<String> {
    let (tls, authority, _) = split_url(url, "https", "http")?;
    let scheme = if tls { "https" } else { "http" };
    Some(format!("{scheme}://{authority}"))
}

/// Builds a pairing link. Uses `#code` for the built-in viewer, or `#ws=<url>&code=<code>` for an external viewer.
pub fn viewer_link(endpoint_origin: &str, viewer_url: &str, code: &str) -> String {
    if viewer_url.is_empty() {
        return format!("{}{code}", ensure_hash(endpoint_origin));
    }
    let ws_base = endpoint_origin
        .trim_end_matches('/')
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    let ws = format!("{ws_base}/ws");
    let mut encoded = String::with_capacity(ws.len() * 3);
    for b in ws.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    let base = viewer_url.split('#').next().unwrap_or(viewer_url);
    format!("{base}#ws={encoded}&code={code}")
}

fn ensure_hash(origin: &str) -> String {
    format!("{}/#", origin.trim_end_matches('/'))
}

fn public_origin(url: &str) -> Option<String> {
    let (_, _, path) = split_url(url, "https", "http")?;
    path.is_empty()
        .then(|| format!("{}/", url.trim_end_matches('/')))
}

/// Returns the settings and the URL of the page.
pub fn resolve(values: &Values) -> Result<(Settings, String), String> {
    let get = |name| values.get(name).map_or("", String::as_str);
    let on = |name| get(name) != "off";
    let expose_on = get("expose-enabled") == "on";
    let server = if expose_on { get("server") } else { "" };
    let local_mode = crate::local::Mode::parse(get("local-mode"));
    let local_port = get("local-port").parse().unwrap_or(8443);
    let origin = match get("public-url") {
        "" => {
            if expose_on {
                if server.is_empty() {
                    return Err("Set the server URL first (wss://host/token).".into());
                }
                derive_public_url(server)
            } else {
                crate::local::local_origin(local_mode, local_port)
            }
        }
        url => {
            if expose_on && server.is_empty() {
                return Err("Set the server URL first (wss://host/token).".into());
            }
            if !expose_on && local_mode == crate::local::Mode::Off {
                None
            } else {
                public_origin(url)
            }
        }
    };
    let Some(origin) = origin else {
        return Err("Enable the expose-rs tunnel or the local server under Connection.".into());
    };
    let settings = Settings {
        server_url: server.into(),
        viewer_origin: match get("viewer-url") {
            "" => None,
            url => viewer_origin(url),
        },
        local_mode,
        local_port,
        local_mtls: get("local-mtls") == "on",
        // `check` accepted all values, so a parse error can only be an empty value.
        fps: get("fps").parse().unwrap_or(60),
        max_kbps: get("max-kbps").parse().unwrap_or(20000),
        audio: on("audio"),
        files: on("files"),
        clipboard: on("clipboard"),
        multiple: get("multiple") == "on",
        access: Access::default(),
    };
    Ok((settings, origin))
}

/// 128 random bits as base64url without padding.
pub fn random_secret() -> String {
    let bytes: [u8; 16] = ring::rand::generate(&ring::rand::SystemRandom::new())
        .expect("system random numbers")
        .expose();
    base64url(u128::from_be_bytes(bytes))
}

fn base64url(bits: u128) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let digit = |v: u128| ALPHABET[(v & 63) as usize] as char;
    // 21 groups of 6 bits, then the last 2 bits with 4 zero bits.
    (0..21)
        .map(|i| digit(bits >> (122 - 6 * i)))
        .chain([digit(bits << 4)])
        .collect()
}

/// The grants of the clients. They are secrets, so they are in the Keychain.
pub fn load_grants() -> Result<String, String> {
    Ok(keychain_get("grants")?.unwrap_or_default())
}

pub fn save_grants(text: &str) -> Result<(), String> {
    keychain_set("grants", text)
}

/// The folder for the settings file and the control socket.
pub fn dir() -> PathBuf {
    std::env::home_dir()
        .expect("home folder")
        .join("Library/Application Support/expose-desk")
}

pub fn create_dir(dir: &Path) -> Result<(), String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| fs::set_permissions(dir, fs::Permissions::from_mode(0o700)))
        .map_err(|e| format!("Cannot create {}: {e}", dir.display()))
}

/// Reads the settings that are not secret.
pub fn load_file(dir: &Path) -> Result<Values, String> {
    let path = dir.join("config");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Values::new()),
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    text.lines()
        .map(parse_line)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Reads all settings. macOS can ask the user for access to the Keychain.
pub fn load(dir: &Path) -> Result<Values, String> {
    let mut values = load_file(dir)?;
    for key in KEYS.iter().filter(|k| k.kind == Kind::Secret) {
        if let Some(value) = keychain_get(key.name)? {
            check(key.name, &value)?;
            values.insert(key.name, value);
        }
    }
    Ok(values)
}

/// Saves the changed settings. An empty value removes the setting.
pub fn save(dir: &Path, changes: &Values) -> Result<(), String> {
    let mut file = load_file(dir)?;
    for (&name, value) in changes {
        if find(name)?.kind == Kind::Secret {
            keychain_set(name, value)?;
        } else if value.is_empty() {
            file.remove(name);
        } else {
            file.insert(name, value.clone());
        }
    }
    let text: String = file.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    create_dir(dir)?;
    fs::write(dir.join("config"), text).map_err(|e| format!("Cannot save the settings: {e}"))
}

type Query = CFDictionary<CFString, CFType>;

fn keychain_query(account: &str, extra: &[(&CFString, &CFType)]) -> CFRetained<Query> {
    let (service, account) = (CFString::from_str(SERVICE), CFString::from_str(account));
    // SAFETY: these are constants of the Security framework.
    let (mut keys, mut values): (Vec<&CFString>, Vec<&CFType>) = unsafe {
        (
            vec![kSecClass, kSecAttrService, kSecAttrAccount],
            vec![
                kSecClassGenericPassword.as_ref(),
                (*service).as_ref(),
                (*account).as_ref(),
            ],
        )
    };
    for (key, value) in extra {
        keys.push(key);
        values.push(value);
    }
    CFDictionary::from_slices(&keys, &values)
}

fn keychain_check(status: i32) -> Result<(), String> {
    if status == errSecSuccess {
        return Ok(());
    }
    // SAFETY: the reserved pointer must be null.
    let text = unsafe { SecCopyErrorMessageString(status, std::ptr::null_mut()) };
    let text = text.map_or(String::new(), |t| t.to_string());
    Err(format!("Keychain error {status}: {text}"))
}

/// Does not read the value, so macOS does not ask the user.
pub fn keychain_has(account: &str) -> bool {
    let query = keychain_query(account, &[]);
    // SAFETY: the query has the correct types. A null result pointer is permitted.
    unsafe { SecItemCopyMatching(query.as_opaque(), std::ptr::null_mut()) == errSecSuccess }
}

pub fn keychain_get(account: &str) -> Result<Option<String>, String> {
    // SAFETY: these are framework constants. kCFBooleanTrue is never null.
    let extra = unsafe { (kSecReturnData, kCFBooleanTrue.unwrap().as_ref()) };
    let query = keychain_query(account, &[extra]);
    let mut result: *const CFType = std::ptr::null();
    // SAFETY: the query has the correct types and `result` is valid for writes.
    let status = unsafe { SecItemCopyMatching(query.as_opaque(), &mut result) };
    if status == errSecItemNotFound {
        return Ok(None);
    }
    keychain_check(status)?;
    let result = std::ptr::NonNull::new(result.cast_mut()).ok_or("Keychain returned no data")?;
    // SAFETY: on success the caller owns one reference to the result.
    let data = unsafe { CFRetained::from_raw(result) };
    let data = data
        .downcast_ref::<CFData>()
        .ok_or("Keychain returned no data")?;
    String::from_utf8(data.to_vec())
        .map(Some)
        .map_err(|_| "Keychain returned invalid text".into())
}

fn keychain_check_for(account: &str, status: i32) -> Result<(), String> {
    if status == -25244 {
        return Err(format!(
            "Keychain refused modifying '{account}' (-25244: item belongs to an older build signature). \
             Open Keychain Access, delete the '{SERVICE}' entry for '{account}', and try again."
        ));
    }
    keychain_check(status)
}

pub fn keychain_set(account: &str, value: &str) -> Result<(), String> {
    let query = keychain_query(account, &[]);
    if value.is_empty() {
        // SAFETY: the query has the correct types.
        let status = unsafe { SecItemDelete(query.as_opaque()) };
        if status == errSecItemNotFound {
            return Ok(());
        }
        return keychain_check_for(account, status);
    }
    let data = CFData::from_bytes(value.as_bytes());
    // SAFETY: this is a framework constant.
    let value = (unsafe { kSecValueData }, (*data).as_ref());
    let update: CFRetained<Query> = CFDictionary::from_slices(&[value.0], &[value.1]);
    // SAFETY: the dictionaries have the correct types. A null result pointer is permitted.
    let mut status = unsafe { SecItemUpdate(query.as_opaque(), update.as_opaque()) };
    if status == errSecItemNotFound {
        let item = keychain_query(account, &[value]);
        // SAFETY: same as above.
        status = unsafe { SecItemAdd(item.as_opaque(), std::ptr::null_mut()) };
    }
    // Never delete-and-readd on -25244: if SecItemAdd fails afterwards, the old value would be lost permanently.
    keychain_check_for(account, status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(list: &[(&'static str, &str)]) -> Values {
        list.iter().map(|(k, v)| (*k, v.to_string())).collect()
    }

    #[test]
    fn builds_viewer_links_with_fragment() {
        assert_eq!(
            viewer_link("https://mac.example.com/", "", "abc123"),
            "https://mac.example.com/#abc123"
        );
        assert_eq!(
            viewer_link(
                "https://mac.example.com/",
                "https://wingu.se/expose-desk/viewer/",
                "abc123"
            ),
            "https://wingu.se/expose-desk/viewer/#ws=wss%3A%2F%2Fmac.example.com%2Fws&code=abc123"
        );
        assert!(check("viewer-url", "https://wingu.se/expose-desk/viewer/").is_ok());
        assert!(check("viewer-url", "http://example.com/viewer/").is_err());
        assert!(check("local-mode", "self-signed").is_ok());
        assert!(check("local-mode", "bogus").is_err());
        assert!(check("local-port", "8443").is_ok());
        assert!(check("local-port", "0").is_err());
    }

    #[test]
    fn a_hot_key_needs_a_modifier() {
        assert_eq!(parse_hotkey("Ctrl+Option+Cmd+X"), Some((0x1900, 7)));
        assert_eq!(parse_hotkey("f12"), Some((0, 111)));
        for bad in [
            "x", "shift+x", "cmd", "cmd+", "f13", "f0", "super+a", "cmd+ab",
        ] {
            assert_eq!(parse_hotkey(bad), None, "{bad}");
        }
        for name in ["a", "z", "0", "9", "f1", "f12"] {
            let code = parse_hotkey(&format!("cmd+{name}")).unwrap().1;
            assert_eq!(key_name(code).as_deref(), Some(name));
        }
    }

    #[test]
    fn derives_the_public_url() {
        for (server, public) in [
            ("wss://host/token", "https://host/"),
            ("wss://host:8443/token", "https://host:8443/"),
            ("wss://host/token/domain.com", "https://domain.com/"),
            ("wss://host:1/token/domain.com", "https://domain.com:1/"),
            ("ws://localhost:8080/token", "http://localhost:8080/"),
        ] {
            assert_eq!(derive_public_url(server).as_deref(), Some(public));
            assert!(check("server", server).is_ok());
        }
        for server in [
            "ws://host/token",
            "https://host/token",
            "wss://host",
            "wss://host/",
            "wss:///token",
            "wss://host/token/",
            "wss://host/token/a/b",
            "wss://host/to ken",
            "wss://host/token?x",
            "wss://user@host/token",
        ] {
            assert!(check("server", server).is_err(), "{server}");
        }
    }

    #[test]
    fn masks_only_the_token() {
        for (server, masked) in [
            ("wss://host:1/token", "wss://host:1/••••••"),
            ("wss://host/token/a.com", "wss://host/••••••/a.com"),
        ] {
            assert_eq!(mask_server(server), masked);
        }
    }

    #[test]
    fn validates_values() {
        for (name, value) in [
            ("public-url", "https://a.b:1"),
            ("public-url", "https://a.b/"),
            ("fps", "120"),
            ("max-kbps", "1"),
            ("audio", "off"),
        ] {
            assert!(check(name, value).is_ok(), "{name} {value}");
        }
        for (name, value) in [
            ("public-url", "http://a.b"),
            ("public-url", "https://a.b/c"),
            ("public-url", "https://a.b/#c"),
            ("fps", "0"),
            ("fps", "121"),
            ("max-kbps", "0"),
            ("audio", "yes"),
            ("other", "1"),
        ] {
            assert!(check(name, value).is_err(), "{name} {value}");
        }
        assert!(!check("server", "tiny").unwrap_err().contains("tiny"));
    }

    #[test]
    fn resolves_defaults_and_values() {
        // By default neither expose-rs nor local server is enabled.
        assert!(resolve(&values(&[])).is_err());

        let (s, origin) = resolve(&values(&[
            ("expose-enabled", "on"),
            ("server", "wss://h/t"),
        ]))
        .unwrap();
        assert_eq!((s.fps, s.max_kbps, s.audio), (60, 20000, true));
        assert_eq!(origin, "https://h/");

        let set = values(&[
            ("expose-enabled", "on"),
            ("server", "wss://h/t"),
            ("public-url", "https://p"),
            ("fps", "30"),
            ("files", "off"),
        ]);
        let (s, origin) = resolve(&set).unwrap();
        assert_eq!((s.fps, s.files, s.clipboard), (30, false, true));
        assert_eq!(origin, "https://p/");

        // Local-only mode works without expose-rs server.
        let (s, origin) =
            resolve(&values(&[("local-mode", "http"), ("local-port", "8080")])).unwrap();
        assert!(s.server_url.is_empty());
        assert_eq!(origin, "http://127.0.0.1:8080/");

        assert!(resolve(&values(&[
            ("expose-enabled", "on"),
            ("public-url", "https://p")
        ]))
        .is_err());
    }

    #[test]
    fn random_secret_is_base64url() {
        assert_eq!(base64url(0), "A".repeat(22));
        assert_eq!(base64url(u128::MAX), format!("{}w", "_".repeat(21)));
        // Same result as `printf 0123456789abcdef | base64`.
        let bits = u128::from_be_bytes(*b"0123456789abcdef");
        assert_eq!(base64url(bits), "MDEyMzQ1Njc4OWFiY2RlZg");
        assert_ne!(random_secret(), random_secret());
    }

    // Only settings that are not secret. The test must not use the real Keychain.
    #[test]
    fn saves_and_loads_the_file() {
        let dir = std::env::temp_dir().join(format!("ed-config-{}", std::process::id()));
        assert!(load_file(&dir).unwrap().is_empty());
        save(&dir, &values(&[("fps", "30"), ("audio", "off")])).unwrap();
        save(&dir, &values(&[("fps", ""), ("files", "off")])).unwrap();
        let expected = values(&[("audio", "off"), ("files", "off")]);
        assert!(load_file(&dir).unwrap() == expected);
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        fs::write(dir.join("config"), "fps=999\n").unwrap();
        assert!(load_file(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
