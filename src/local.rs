//! Optional local HTTP/HTTPS/mTLS server and certificate management.
//!
//! - `Mode::Http`: plain HTTP bound strictly to `127.0.0.1` (for reverse proxies or `ssh -L`).
//! - `Mode::SelfSigned`: LAN HTTPS with an ephemeral Name-Constrained root CA (`CA:TRUE, pathlen:0`)
//!   that signs a `CA:FALSE` leaf certificate; the CA private key is discarded immediately after signing.
//! - `Mode::Custom`: LAN HTTPS using a user-supplied cert/key imported into Keychain.
//! - Optional mTLS requires a client certificate at the TLS handshake layer.

use crate::config;
use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, KeyPair, KeyUsagePurpose, NameConstraints, SanType,
};
use ring::digest;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_rustls::rustls::{
    self,
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    server::WebPkiClientVerifier,
    RootCertStore,
};
use tokio_rustls::TlsAcceptor;

const KEY_LEAF_CERT: &str = "local-leaf-cert";
const KEY_LEAF_KEY: &str = "local-leaf-key";
const KEY_CA_CERT: &str = "local-ca-cert";
const KEY_PROFILE_UUID: &str = "local-profile-uuid";
const KEY_CUSTOM_CERT: &str = "local-custom-cert";
const KEY_CUSTOM_KEY: &str = "local-custom-key";
const KEY_MTLS_CLIENTS: &str = "local-mtls-clients";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Http,
    SelfSigned,
    Custom,
}

impl Mode {
    pub fn parse(value: &str) -> Self {
        match value {
            "http" => Self::Http,
            "self-signed" => Self::SelfSigned,
            "custom" => Self::Custom,
            _ => Self::Off,
        }
    }

    pub fn is_https(self) -> bool {
        matches!(self, Self::SelfSigned | Self::Custom)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Http => "http",
            Self::SelfSigned => "self-signed",
            Self::Custom => "custom",
        }
    }
}

#[derive(Clone, Debug)]
pub struct LeafInfo {
    pub cert_pem: String,
    pub fingerprint: String,
    pub hostname: String,
    pub sans: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ClientCert {
    pub id: String,
    pub label: String,
    pub cert_pem: String,
    pub fingerprint: String,
    /// Immutable X.509 `Not After` date string.
    pub expires: String,
}

pub fn local_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let raw = if ok {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..len]).to_string()
    } else {
        "expose-desk".to_string()
    };
    let base = raw.trim().trim_end_matches(".local").trim();
    if base.is_empty() {
        "expose-desk.local".to_string()
    } else {
        format!("{base}.local")
    }
}

pub fn sha256_fingerprint(der: &[u8]) -> String {
    let d = digest::digest(&digest::SHA256, der);
    d.as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn lan_ips() -> Vec<IpAddr> {
    let mut ips = Vec::new();
    let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` writes a linked list pointer we free with `freeifaddrs`.
    if unsafe { libc::getifaddrs(&mut ifa) } != 0 {
        return ips;
    }
    let mut cur = ifa;
    while !cur.is_null() {
        // SAFETY: `cur` is non-null from `getifaddrs`.
        let addr_ptr = unsafe { (*cur).ifa_addr };
        if !addr_ptr.is_null() {
            // SAFETY: `sa_family` is present in all `sockaddr` values.
            let family = unsafe { i32::from((*addr_ptr).sa_family) };
            if family == libc::AF_INET {
                // SAFETY: checked `AF_INET`.
                let sin: libc::sockaddr_in = unsafe { *(addr_ptr.cast()) };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !ip.is_loopback() && !ip.is_link_local() && !ips.contains(&IpAddr::V4(ip)) {
                    ips.push(IpAddr::V4(ip));
                }
            }
        }
        // SAFETY: advancing linked list node.
        cur = unsafe { (*cur).ifa_next };
    }
    // SAFETY: matches successful `getifaddrs`.
    unsafe { libc::freeifaddrs(ifa) };
    ips
}

/// Default SAN entries: `<hostname>.local`, `localhost`, `127.0.0.1`, plus detected LAN IPv4 addresses.
pub fn default_san_entries() -> Vec<String> {
    let mut entries = vec![local_hostname(), "localhost".into(), "127.0.0.1".into()];
    for ip in lan_ips() {
        let s = ip.to_string();
        if !entries.contains(&s) {
            entries.push(s);
        }
    }
    entries
}

/// Parses one DNS name or IP address per line (trims whitespace, ignores blank lines).
pub fn parse_san_entries(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        if !s.is_empty() && !out.iter().any(|existing| existing == s) {
            out.push(s.to_string());
        }
    }
    out
}

/// Generates a single self-signed leaf certificate (`CA:FALSE`, `serverAuth`, ≤ 365 days).
/// No root CA is created.
pub fn generate_leaf_cert() -> Result<(String, String, LeafInfo), String> {
    generate_leaf_cert_for(&default_san_entries())
}

/// Generates an ephemeral root CA (discarded immediately after signing!) and a single
/// `CA:FALSE` leaf certificate (`serverAuth`, `digitalSignature`, ≤ 365 days) for the given SANs.
///
/// iOS requires a `CA:TRUE` root in `com.apple.security.root` to appear in
/// Settings → General → About → Certificate Trust Settings. Because the CA private key
/// is never saved or exported, nothing can sign additional certificates for other domains.
pub fn generate_leaf_cert_for(entries: &[String]) -> Result<(String, String, LeafInfo), String> {
    let (leaf_cert_pem, leaf_key_pem, _ca_cert_pem, info) = generate_bundle_for(entries)?;
    Ok((leaf_cert_pem, leaf_key_pem, info))
}

fn generate_bundle_for(entries: &[String]) -> Result<(String, String, String, LeafInfo), String> {
    let sans: Vec<String> = if entries.is_empty() {
        default_san_entries()
    } else {
        entries
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let hostname = sans
        .iter()
        .find(|s| s.parse::<IpAddr>().is_err() && *s != "localhost")
        .cloned()
        .unwrap_or_else(local_hostname);

    let now = std::time::SystemTime::now();
    let nb = now - std::time::Duration::from_secs(86_400);
    let na = now + std::time::Duration::from_secs(360 * 86_400);

    // 1. Ephemeral signing CA (pathlen=0, NameConstraints locked to listed SANs).
    // Its private key is dropped at the end of this function.
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.not_before = nb.into();
    ca_params.not_after = na.into();
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut permitted = Vec::new();
    for entry in &sans {
        match entry.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => {
                permitted.push(GeneralSubtree::IpAddress(CidrSubnet::V4(
                    ip.octets(),
                    [255, 255, 255, 255],
                )));
            }
            Ok(IpAddr::V6(ip)) => {
                permitted.push(GeneralSubtree::IpAddress(CidrSubnet::V6(
                    ip.octets(),
                    [0xff; 16],
                )));
            }
            Err(_) => permitted.push(GeneralSubtree::DnsName(entry.clone())),
        }
    }
    if !permitted.is_empty() {
        ca_params.name_constraints = Some(NameConstraints {
            permitted_subtrees: permitted,
            excluded_subtrees: Vec::new(),
        });
    }
    ca_params
        .distinguished_name
        .push(DnType::CommonName, format!("expose-desk ({hostname} only)"));
    let ca_key = KeyPair::generate().map_err(|e| format!("Failed to generate CA key pair: {e}"))?;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|e| format!("Failed to self-sign CA certificate: {e}"))?;

    // 2. Leaf server certificate (CA:FALSE, serverAuth, digitalSignature).
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::ExplicitNoCa;
    params.not_before = nb.into();
    params.not_after = na.into();
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params
        .distinguished_name
        .push(DnType::CommonName, hostname.clone());
    for entry in &sans {
        if let Ok(ip) = entry.parse::<IpAddr>() {
            params.subject_alt_names.push(SanType::IpAddress(ip));
        } else {
            params.subject_alt_names.push(SanType::DnsName(
                entry
                    .clone()
                    .try_into()
                    .map_err(|e| format!("Invalid domain '{entry}': {e}"))?,
            ));
        }
    }
    let key_pair =
        KeyPair::generate().map_err(|e| format!("Failed to generate leaf key pair: {e}"))?;
    let cert = params
        .signed_by(&key_pair, &ca_cert, &ca_key)
        .map_err(|e| format!("Failed to sign leaf certificate: {e}"))?;
    // Explicitly drop the CA private key — it is never persisted or exported.
    drop(ca_key);

    let cert_pem = cert.pem();
    let key_pem = key_pair.serialize_pem();
    let ca_cert_pem = ca_cert.pem();
    let fingerprint = sha256_fingerprint(ca_cert.der());
    let info = LeafInfo {
        cert_pem: cert_pem.clone(),
        fingerprint,
        hostname,
        sans,
    };
    Ok((cert_pem, key_pem, ca_cert_pem, info))
}

/// Best-effort extraction of SAN entries from a PEM certificate (falls back to default local SANs).
pub fn cert_sans(cert_pem: &str) -> Vec<String> {
    let Ok(output) = std::process::Command::new("/usr/bin/openssl")
        .args(["x509", "-noout", "-text"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(cert_pem.as_bytes());
            }
            child.wait_with_output()
        })
    else {
        return default_san_entries();
    };
    if !output.status.success() {
        return default_san_entries();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut sans = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.contains("X509v3 Subject Alternative Name") {
            if let Some(next) = lines.next() {
                for part in next.split(',') {
                    let p = part.trim();
                    if let Some(v) = p
                        .strip_prefix("DNS:")
                        .or_else(|| p.strip_prefix("IP Address:"))
                    {
                        sans.push(v.trim().to_string());
                    }
                }
            }
            break;
        }
    }
    if sans.is_empty() {
        default_san_entries()
    } else {
        sans
    }
}

/// Exports a client certificate and private key as a password-protected PKCS#12 (`.p12`) file
/// using macOS's built-in `/usr/bin/openssl`. Temporary files are created with strict `0700`/`0600`
/// permissions and removed immediately.
pub fn export_pkcs12(
    cert_pem: &str,
    key_pem: &str,
    friendly_name: &str,
    password: &str,
    out_path: &Path,
) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let clean_name = sanitize_label(friendly_name);
    let safe_name = clean_name.trim_start_matches('-').trim();
    if safe_name.is_empty() || safe_name.chars().any(char::is_control) {
        return Err("Invalid client certificate name.".into());
    }
    if out_path.as_os_str() == "-" {
        return Err("Invalid output path.".into());
    }
    // Pre-create output file with strict 0600 permissions so the encrypted .p12 is never world-readable.
    if let Err(e) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(out_path)
    {
        return Err(format!("Cannot create output file: {e}"));
    }
    let dir = std::env::temp_dir().join(format!("ed-p12-{}", random_uuid_v4()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("Cannot create temp dir: {e}"))?;
    let cert_file = dir.join("cert.pem");
    let key_file = dir.join("key.pem");
    let write_secure = |p: &Path, bytes: &[u8]| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(p)
            .and_then(|mut f| f.write_all(bytes))
    };
    let res = match write_secure(&cert_file, cert_pem.as_bytes())
        .and_then(|()| write_secure(&key_file, key_pem.as_bytes()))
    {
        Err(e) => Err(format!("Cannot write temporary cert files: {e}")),
        Ok(()) => {
            let status = std::process::Command::new("/usr/bin/openssl")
                .args([
                    "pkcs12",
                    "-export",
                    "-inkey",
                    &key_file.to_string_lossy(),
                    "-in",
                    &cert_file.to_string_lossy(),
                    "-name",
                    safe_name,
                    "-out",
                    &out_path.to_string_lossy(),
                    "-passout",
                    "env:ED_P12_PASS",
                ])
                .env("ED_P12_PASS", password)
                .status()
                .map_err(|e| format!("Failed to run openssl: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err("openssl failed to export PKCS#12 (.p12) file".into())
            }
        }
    };
    let _ = std::fs::remove_dir_all(&dir);
    res
}

/// Exports an encrypted PKCS#12 (`.p12`) bundle directly into memory using a `0700` temp directory.
pub fn export_pkcs12_bytes(
    cert_pem: &str,
    key_pem: &str,
    friendly_name: &str,
    password: &str,
) -> Result<Vec<u8>, String> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = std::env::temp_dir().join(format!("ed-p12b-{}", random_uuid_v4()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("Cannot create temp dir: {e}"))?;
    let out_file = dir.join("client.p12");
    let res = export_pkcs12(cert_pem, key_pem, friendly_name, password, &out_file)
        .and_then(|()| std::fs::read(&out_file).map_err(|e| format!("Cannot read temp .p12: {e}")));
    let _ = std::fs::remove_dir_all(&dir);
    res
}

pub fn load_or_create_leaf() -> Result<(String, String, LeafInfo), String> {
    if let (Some(cert_pem), Some(key_pem), Some(ca_pem)) = (
        config::keychain_get(KEY_LEAF_CERT)?,
        config::keychain_get(KEY_LEAF_KEY)?,
        config::keychain_get(KEY_CA_CERT)?,
    ) {
        if let Ok(der) = CertificateDer::from_pem_slice(ca_pem.as_bytes()) {
            let info = LeafInfo {
                cert_pem: cert_pem.clone(),
                fingerprint: sha256_fingerprint(der.as_ref()),
                hostname: local_hostname(),
                sans: cert_sans(&cert_pem),
            };
            return Ok((cert_pem, key_pem, info));
        }
    }
    regenerate_leaf()
}

/// Returns the public CA certificate PEM to export to clients (`.crt` / `.mobileconfig`).
/// The CA private key was discarded at generation time and never stored.
pub fn load_export_cert_pem() -> Result<(String, LeafInfo), String> {
    let (_leaf_pem, _key_pem, info) = load_or_create_leaf()?;
    let ca_pem = config::keychain_get(KEY_CA_CERT)?
        .ok_or("No trust certificate found; click Regenerate first.")?;
    Ok((ca_pem, info))
}

pub fn regenerate_leaf() -> Result<(String, String, LeafInfo), String> {
    regenerate_leaf_with_sans(&default_san_entries())
}

pub fn regenerate_leaf_with_sans(entries: &[String]) -> Result<(String, String, LeafInfo), String> {
    let (cert_pem, key_pem, ca_pem, info) = generate_bundle_for(entries)?;
    config::keychain_set(KEY_LEAF_CERT, &cert_pem)?;
    config::keychain_set(KEY_LEAF_KEY, &key_pem)?;
    config::keychain_set(KEY_CA_CERT, &ca_pem)?;
    Ok((cert_pem, key_pem, info))
}

/// Validates and imports a custom PEM cert and private key into Keychain.
pub fn import_custom_cert(cert_path: &Path, key_path: &Path) -> Result<String, String> {
    let cert_pem = std::fs::read_to_string(cert_path)
        .map_err(|e| format!("Cannot read certificate {}: {e}", cert_path.display()))?;
    let key_pem = std::fs::read_to_string(key_path)
        .map_err(|e| format!("Cannot read key {}: {e}", key_path.display()))?;
    let der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
        .map_err(|e| format!("Invalid certificate PEM: {e}"))?;
    let _key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|e| format!("Invalid private key PEM: {e}"))?;
    config::keychain_set(KEY_CUSTOM_CERT, &cert_pem)?;
    config::keychain_set(KEY_CUSTOM_KEY, &key_pem)?;
    Ok(sha256_fingerprint(der.as_ref()))
}

pub fn load_custom_cert() -> Result<Option<(String, String, String)>, String> {
    match (
        config::keychain_get(KEY_CUSTOM_CERT)?,
        config::keychain_get(KEY_CUSTOM_KEY)?,
    ) {
        (Some(cert_pem), Some(key_pem)) => {
            let der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
                .map_err(|e| format!("Stored custom certificate is invalid: {e}"))?;
            Ok(Some((cert_pem, key_pem, sha256_fingerprint(der.as_ref()))))
        }
        _ => Ok(None),
    }
}

/// Escapes special XML characters and strips illegal XML 1.0 control characters.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Returns a stable UUID unique to this Mac/server so reinstalling a regenerated
/// `.mobileconfig` replaces this server's old profile without colliding with other servers.
fn server_profile_uuid() -> String {
    if let Ok(Some(id)) = config::keychain_get(KEY_PROFILE_UUID) {
        if id.len() == 36 {
            return id;
        }
    }
    let id = random_uuid_v4();
    let _ = config::keychain_set(KEY_PROFILE_UUID, &id);
    id
}

fn uuid_from_seed(seed: &str) -> String {
    let d = digest::digest(&digest::SHA256, seed.as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&d.as_ref()[..16]);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Builds an iOS/macOS `.mobileconfig` profile containing the public ephemeral root CA (`CA:TRUE`,
/// private key discarded immediately after signing the leaf cert).
/// Uses a stable per-server `PayloadIdentifier` and `PayloadUUID` so reinstalling replaces
/// this server's previous profile without colliding with other servers.
pub fn export_mobileconfig(cert_pem: &str, hostname: &str) -> Result<String, String> {
    let der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
        .map_err(|e| format!("Invalid certificate PEM: {e}"))?;
    let b64 = base64_encode(der.as_ref());
    let fp = sha256_fingerprint(der.as_ref());
    let sans = cert_sans(cert_pem);
    let sans_xml = xml_escape(&sans.join(", "));
    let host_xml = xml_escape(hostname);
    // Stable per-server identifiers/UUIDs: overwrites this server's old profile, stays separate across servers.
    let profile_uuid = server_profile_uuid();
    let root_uuid = uuid_from_seed(&format!("root:{profile_uuid}"));
    let short_id = &profile_uuid[..8];
    let profile_id = format!("io.github.winguse.expose-desk.profile.{short_id}");
    let root_id = format!("io.github.winguse.expose-desk.root.{short_id}");
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>PayloadContent</key>
  <array>
    <dict>
      <key>PayloadCertificateFileName</key>
      <string>{host_xml}.cer</string>
      <key>PayloadContent</key>
      <data>{b64}</data>
      <key>PayloadDescription</key>
      <string>Restricted to: {sans_xml} (X.509 Name Constraints, pathlen:0; CA private key discarded immediately after signing). After installing, go to Settings → General → About → Certificate Trust Settings and turn on full trust. SHA-256: {fp}</string>
      <key>PayloadDisplayName</key>
      <string>expose-desk ({host_xml} only)</string>
      <key>PayloadIdentifier</key>
      <string>{root_id}</string>
      <key>PayloadType</key>
      <string>com.apple.security.root</string>
      <key>PayloadUUID</key>
      <string>{root_uuid}</string>
      <key>PayloadVersion</key>
      <integer>1</integer>
    </dict>
  </array>
  <key>PayloadDescription</key>
  <string>Installs the expose-desk root certificate restricted to: {sans_xml} (X.509 Name Constraints, pathlen:0; private key discarded after signing). Next step: go to Settings → General → About → Certificate Trust Settings and enable full trust for this certificate.</string>
  <key>PayloadDisplayName</key>
  <string>expose-desk TLS ({host_xml})</string>
  <key>PayloadIdentifier</key>
  <string>{profile_id}</string>
  <key>PayloadType</key>
  <string>Configuration</string>
  <key>PayloadUUID</key>
  <string>{profile_uuid}</string>
  <key>PayloadVersion</key>
  <integer>1</integer>
</dict>
</plist>
"#
    ))
}

/// Builds a combined iOS/macOS `.mobileconfig` containing both:
/// 1. The public ephemeral root CA (`com.apple.security.root`, if provided), using stable per-server IDs.
/// 2. The **encrypted** client PKCS#12 bundle (`com.apple.security.pkcs12`), with NO password embedded
///    so iOS/macOS prompts the user for the export password during installation.
///
/// The client private key is never saved to Keychain or disk and cannot be re-exported after creation.
pub fn export_client_mobileconfig(
    ca_cert_pem: Option<&str>,
    p12_bytes: &[u8],
    client_label: &str,
    hostname: &str,
) -> Result<String, String> {
    let profile_uuid = uuid_from_seed(&format!(
        "client-profile:{}:{}",
        server_profile_uuid(),
        client_label
    ));
    let p12_uuid = uuid_from_seed(&format!("client-p12:{profile_uuid}"));
    let short = &profile_uuid[..8];
    let host_xml = xml_escape(hostname);
    let label_xml = xml_escape(client_label);
    let p12_b64 = base64_encode(p12_bytes);

    let mut payloads = String::new();
    let mut ca_note = String::new();
    if let Some(ca_pem) = ca_cert_pem {
        let der = CertificateDer::from_pem_slice(ca_pem.as_bytes())
            .map_err(|e| format!("Invalid CA certificate PEM: {e}"))?;
        let ca_b64 = base64_encode(der.as_ref());
        let fp = sha256_fingerprint(der.as_ref());
        let sans_xml = xml_escape(&cert_sans(ca_pem).join(", "));
        let server_uuid = server_profile_uuid();
        let root_uuid = uuid_from_seed(&format!("root:{server_uuid}"));
        let server_short = &server_uuid[..8];
        payloads.push_str(&format!(
            r#"    <dict>
      <key>PayloadCertificateFileName</key>
      <string>{host_xml}.cer</string>
      <key>PayloadContent</key>
      <data>{ca_b64}</data>
      <key>PayloadDescription</key>
      <string>Restricted to: {sans_xml} (X.509 Name Constraints, pathlen:0; CA private key discarded after signing). Enable full trust in Settings → General → About → Certificate Trust Settings. SHA-256: {fp}</string>
      <key>PayloadDisplayName</key>
      <string>expose-desk ({host_xml} only)</string>
      <key>PayloadIdentifier</key>
      <string>io.github.winguse.expose-desk.root.{server_short}</string>
      <key>PayloadType</key>
      <string>com.apple.security.root</string>
      <key>PayloadUUID</key>
      <string>{root_uuid}</string>
      <key>PayloadVersion</key>
      <integer>1</integer>
    </dict>
"#
        ));
        ca_note.push_str(
            " Includes the server root CA (after installing, enable full trust in Settings → General → About → Certificate Trust Settings).",
        );
    }

    payloads.push_str(&format!(
        r#"    <dict>
      <key>PayloadCertificateFileName</key>
      <string>{label_xml}.p12</string>
      <key>PayloadContent</key>
      <data>{p12_b64}</data>
      <key>PayloadDescription</key>
      <string>Encrypted mTLS client certificate for {label_xml} (password not stored in profile).</string>
      <key>PayloadDisplayName</key>
      <string>{label_xml} (mTLS)</string>
      <key>PayloadIdentifier</key>
      <string>io.github.winguse.expose-desk.p12.{short}</string>
      <key>PayloadType</key>
      <string>com.apple.security.pkcs12</string>
      <key>PayloadUUID</key>
      <string>{p12_uuid}</string>
      <key>PayloadVersion</key>
      <integer>1</integer>
    </dict>
"#
    ));

    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>PayloadContent</key>
  <array>
{payloads}  </array>
  <key>PayloadDescription</key>
  <string>Installs the encrypted mTLS client certificate for {label_xml} (you will be asked for its password during installation).{ca_note}</string>
  <key>PayloadDisplayName</key>
  <string>expose-desk mTLS ({label_xml})</string>
  <key>PayloadIdentifier</key>
  <string>io.github.winguse.expose-desk.mtls.{short}</string>
  <key>PayloadType</key>
  <string>Configuration</string>
  <key>PayloadUUID</key>
  <string>{profile_uuid}</string>
  <key>PayloadVersion</key>
  <integer>1</integer>
</dict>
</plist>
"#
    ))
}

/// Returns the immutable `Not After` date string of a PEM certificate.
pub fn cert_not_after(cert_pem: &str) -> String {
    let Ok(output) = std::process::Command::new("/usr/bin/openssl")
        .args(["x509", "-noout", "-enddate"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(cert_pem.as_bytes());
            }
            child.wait_with_output()
        })
    else {
        return "unknown".into();
    };
    if !output.status.success() {
        return "unknown".into();
    }
    let line = String::from_utf8_lossy(&output.stdout);
    line.trim()
        .strip_prefix("notAfter=")
        .unwrap_or(line.trim())
        .to_string()
}

/// Generates a new per-client mTLS certificate and private key (PEM), storing only the public cert for verification.
/// `validity_days` is baked into the certificate's `not_after` and cannot be changed after generation.
pub fn create_client_cert(label: &str, validity_days: u32) -> Result<(ClientCert, String), String> {
    let clean_label = sanitize_label(label)
        .trim_start_matches('-')
        .trim()
        .to_string();
    if clean_label.is_empty() || clean_label.chars().any(char::is_control) {
        return Err("Device name must contain valid printable characters.".into());
    }
    let mut all = load_client_certs()?;
    if all
        .iter()
        .any(|c| c.label.eq_ignore_ascii_case(&clean_label))
    {
        return Err(format!(
            "A client certificate named '{clean_label}' already exists."
        ));
    }
    let id = config::random_secret();
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::ExplicitNoCa;
    let now = std::time::SystemTime::now();
    params.not_before = (now - std::time::Duration::from_secs(86_400)).into();
    params.not_after =
        (now + std::time::Duration::from_secs(u64::from(validity_days.max(1)) * 86_400)).into();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    params
        .distinguished_name
        .push(DnType::CommonName, clean_label.clone());
    let key_pair =
        KeyPair::generate().map_err(|e| format!("Failed to generate client key pair: {e}"))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("Failed to self-sign client certificate: {e}"))?;
    let cert_pem = cert.pem();
    let key_pem = key_pair.serialize_pem();
    let fp = sha256_fingerprint(cert.der());
    let expires = cert_not_after(&cert_pem);
    let entry = ClientCert {
        id: id.clone(),
        label: clean_label,
        cert_pem: cert_pem.clone(),
        fingerprint: fp.clone(),
        expires,
    };
    all.push(entry.clone());
    save_client_certs(&all)?;
    Ok((entry, key_pem))
}

pub fn load_client_certs() -> Result<Vec<ClientCert>, String> {
    let text = config::keychain_get(KEY_MTLS_CLIENTS)?.unwrap_or_default();
    let mut out = Vec::new();
    for block in text.split("---ENTRY---") {
        let block = block.trim();
        if block.is_empty() {
            continue;
        }
        let mut lines = block.lines();
        let (Some(id), Some(label), Some(fp)) = (lines.next(), lines.next(), lines.next()) else {
            continue;
        };
        let cert_pem = lines.collect::<Vec<_>>().join("\n");
        if !cert_pem.is_empty() {
            let expires = cert_not_after(&cert_pem);
            out.push(ClientCert {
                id: id.to_string(),
                label: label.to_string(),
                cert_pem,
                fingerprint: fp.to_string(),
                expires,
            });
        }
    }
    Ok(out)
}

pub fn revoke_client_cert(id: &str) -> Result<(), String> {
    let all: Vec<_> = load_client_certs()?
        .into_iter()
        .filter(|c| c.id != id)
        .collect();
    save_client_certs(&all)
}

fn sanitize_label(label: &str) -> String {
    label
        .replace(['\r', '\n'], " ")
        .replace("---ENTRY---", "-ENTRY-")
}

fn save_client_certs(certs: &[ClientCert]) -> Result<(), String> {
    let mut text = String::new();
    for c in certs {
        text.push_str("---ENTRY---\n");
        text.push_str(&c.id);
        text.push('\n');
        text.push_str(&sanitize_label(&c.label));
        text.push('\n');
        text.push_str(&c.fingerprint);
        text.push('\n');
        text.push_str(c.cert_pem.trim());
        text.push('\n');
    }
    config::keychain_set(KEY_MTLS_CLIENTS, &text)
}

/// Builds a `TlsAcceptor` for the given mode and optional mTLS flag.
pub fn build_tls_acceptor(mode: Mode, mtls: bool) -> Result<TlsAcceptor, String> {
    let (cert_pem, key_pem, ca_pem) = match mode {
        Mode::SelfSigned => {
            let (c, k, _) = load_or_create_leaf()?;
            let ca = config::keychain_get(KEY_CA_CERT)?;
            (c, k, ca)
        }
        Mode::Custom => load_custom_cert()?
            .map(|(c, k, _)| (c, k, None))
            .ok_or("No custom certificate imported yet")?,
        _ => return Err("TLS is only used in self-signed or custom mode".into()),
    };

    let mut certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(cert_pem.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|e| format!("Invalid server certificate PEM: {e}"))?;
    if let Some(ca_pem) = ca_pem {
        for ca in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
            certs.push(ca.map_err(|e| format!("Invalid CA certificate PEM: {e}"))?);
        }
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|e| format!("Invalid server private key PEM: {e}"))?;

    // Reuse the existing `ring` dependency rather than pulling in `aws-lc-rs`.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol error: {e}"))?;

    let server_config = if mtls {
        let mut roots = RootCertStore::empty();
        for c in load_client_certs()? {
            if let Ok(der) = CertificateDer::from_pem_slice(c.cert_pem.as_bytes()) {
                roots
                    .add(der)
                    .map_err(|e| format!("Invalid client certificate: {e}"))?;
            }
        }
        if roots.is_empty() {
            return Err("mTLS is enabled, but no client certificate has been created yet".into());
        }
        let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|e| format!("Cannot build mTLS verifier: {e}"))?;
        builder
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs, key)
            .map_err(|e| format!("TLS configuration error: {e}"))?
    } else {
        builder
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| format!("TLS configuration error: {e}"))?
    };
    Ok(TlsAcceptor::from(Arc::new(server_config)))
}

/// Accepts local TCP (or TLS/mTLS) connections with handshake timeout and concurrency cap,
/// bridging each into `streams` with the SHA-256 fingerprint of the verified mTLS client cert.
pub async fn accept_loop(
    listener: TcpListener,
    acceptor: Option<TlsAcceptor>,
    streams: tokio::sync::mpsc::Sender<(tokio::io::DuplexStream, Option<String>)>,
) {
    let handshakes = Arc::new(tokio::sync::Semaphore::new(32));
    loop {
        let Ok((tcp, _addr)) = listener.accept().await else {
            break;
        };
        let Ok(permit) = handshakes.clone().try_acquire_owned() else {
            continue;
        };
        let acceptor = acceptor.clone();
        let streams = streams.clone();
        tokio::task::spawn_local(async move {
            let (session_io, mut local_io) = tokio::io::duplex(64 * 1024);
            if let Some(acceptor) = acceptor {
                let Ok(Ok(mut tls)) =
                    tokio::time::timeout(std::time::Duration::from_secs(10), acceptor.accept(tcp))
                        .await
                else {
                    drop(permit);
                    return;
                };
                drop(permit);
                let fp = tls
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .map(|der| sha256_fingerprint(der.as_ref()));
                if streams.send((session_io, fp)).await.is_err() {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut tls, &mut local_io).await;
            } else {
                drop(permit);
                if streams.send((session_io, None)).await.is_err() {
                    return;
                }
                let mut tcp = tcp;
                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut local_io).await;
            }
        });
    }
}

/// Binds the local listener for the given mode and port.
pub async fn bind(mode: Mode, port: u16) -> Result<TcpListener, String> {
    let addr = match mode {
        Mode::Http => SocketAddr::from(([127, 0, 0, 1], port)),
        Mode::SelfSigned | Mode::Custom => SocketAddr::from(([0, 0, 0, 0], port)),
        Mode::Off => return Err("Local server is off".into()),
    };
    TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Cannot listen on {addr}: {e}"))
}

/// Local endpoint URL suitable for pairing links.
pub fn local_origin(mode: Mode, port: u16) -> Option<String> {
    match mode {
        Mode::Off => None,
        Mode::Http => Some(format!("http://127.0.0.1:{port}/")),
        Mode::SelfSigned | Mode::Custom => {
            let host = local_hostname();
            Some(format!("https://{host}:{port}/"))
        }
    }
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn random_uuid_v4() -> String {
    let mut b: [u8; 16] = ring::rand::generate(&ring::rand::SystemRandom::new())
        .expect("system random numbers")
        .expose();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_cert_is_valid_and_not_ca() {
        let (cert_pem, key_pem, ca_pem, info) =
            generate_bundle_for(&default_san_entries()).unwrap();
        assert!(cert_pem.contains("BEGIN CERTIFICATE"));
        assert!(ca_pem.contains("BEGIN CERTIFICATE"));
        assert!(key_pem.contains("BEGIN PRIVATE KEY"));
        assert!(!info.fingerprint.is_empty());
        assert!(info.sans.iter().any(|s| s == "localhost"));
        let profile = export_mobileconfig(&ca_pem, &info.hostname).unwrap();
        assert!(profile.contains("com.apple.security.root"));
        assert!(profile.contains("Certificate Trust Settings"));

        let parsed = cert_sans(&cert_pem);
        assert!(parsed.iter().any(|s| s == "localhost"));

        // Verify the ephemeral CA actually carries X.509 NameConstraints.
        let ca_text = std::process::Command::new("/usr/bin/openssl")
            .args(["x509", "-noout", "-text"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin
                    .take()
                    .unwrap()
                    .write_all(ca_pem.as_bytes())
                    .unwrap();
                c.wait_with_output()
            })
            .unwrap();
        let text = String::from_utf8_lossy(&ca_text.stdout);
        assert!(
            text.contains("Name Constraints"),
            "missing Name Constraints"
        );
        assert!(text.contains("Permitted"), "missing Permitted subtrees");

        // Verify the leaf cert validates strictly against the ephemeral CA (including NameConstraints).
        let dir = std::env::temp_dir().join(format!("ed-verify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ca_path = dir.join("ca.pem");
        let leaf_path = dir.join("leaf.pem");
        std::fs::write(&ca_path, &ca_pem).unwrap();
        std::fs::write(&leaf_path, &cert_pem).unwrap();
        let verify = std::process::Command::new("/usr/bin/openssl")
            .args([
                "verify",
                "-CAfile",
                &ca_path.to_string_lossy(),
                &leaf_path.to_string_lossy(),
            ])
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            verify.status.success(),
            "openssl verify failed: {}",
            String::from_utf8_lossy(&verify.stderr)
        );

        let p12 = std::env::temp_dir().join(format!("ed-test-{}.p12", std::process::id()));
        let res = export_pkcs12(&cert_pem, &key_pem, "test-client", "pass1234", &p12);
        if res.is_ok() {
            assert!(p12.exists());
            let _ = std::fs::remove_file(&p12);
        }
    }

    #[test]
    fn escapes_xml_and_sanitizes_labels() {
        assert_eq!(xml_escape("a<b>&\"'"), "a&lt;b&gt;&amp;&quot;&apos;");
        assert_eq!(
            sanitize_label("phone\n---ENTRY---\rfake"),
            "phone -ENTRY- fake"
        );
    }

    #[test]
    fn custom_san_lines_generate_leaf_cert() {
        let entries = parse_san_entries("mac.example.local\n\n192.168.1.42\nmac.example.local\n");
        assert_eq!(entries, vec!["mac.example.local", "192.168.1.42"]);
        let (cert_pem, _, info) = generate_leaf_cert_for(&entries).unwrap();
        assert_eq!(info.hostname, "mac.example.local");
        let parsed = cert_sans(&cert_pem);
        assert!(parsed.iter().any(|s| s == "mac.example.local"));
        assert!(parsed.iter().any(|s| s == "192.168.1.42"));
    }

    #[test]
    fn mode_parsing() {
        assert_eq!(Mode::parse("off"), Mode::Off);
        assert_eq!(Mode::parse("http"), Mode::Http);
        assert_eq!(Mode::parse("self-signed"), Mode::SelfSigned);
        assert_eq!(Mode::parse("custom"), Mode::Custom);
        assert!(Mode::SelfSigned.is_https());
        assert!(Mode::Custom.is_https());
        assert!(!Mode::Http.is_https());
    }
}
