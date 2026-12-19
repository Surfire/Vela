use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Once, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rcgen::{CertificateParams, KeyPair, PKCS_ED25519, generate_simple_self_signed};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error as TlsError, SignatureScheme,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::TransportError;

static CRYPTO_INIT: Once = Once::new();

pub fn install_crypto_provider() {
    CRYPTO_INIT.call_once(|| {
        // Keep `ring` for lightweight cross-compilation to macOS & Android NDK without aws-lc build tooling.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Owner-only file permission hook (`0o600` on Unix; clean extension point for Windows DACLs).
pub(crate) fn restrict_owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Writes sensitive key or auth-store material with owner-only permissions (`0o600` on Unix).
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        restrict_owner_only(path)?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)?;
        restrict_owner_only(path)?;
    }
    Ok(())
}

fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    write_private_file(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    restrict_owner_only(path)?;
    Ok(())
}

pub struct HostIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: [u8; 32],
}

impl HostIdentity {
    pub fn generate_ephemeral() -> Result<Self, TransportError> {
        let ck = generate_simple_self_signed(vec!["vela.local".to_string()])
            .map_err(|e| TransportError::Tls(e.to_string()))?;
        let cert_der = ck.cert.der().to_vec();
        let key_der = ck.key_pair.serialize_der();
        let fingerprint = sha256_fingerprint(&cert_der);
        Ok(Self {
            cert_der,
            key_der,
            fingerprint,
        })
    }

    pub fn load_or_generate(dir: &Path) -> Result<Self, TransportError> {
        fs::create_dir_all(dir)?;
        let cert_path = dir.join("host_cert.der");
        let key_path = dir.join("host_key.der");
        if cert_path.exists() && key_path.exists() {
            let cert_der = fs::read(&cert_path)?;
            let key_der = fs::read(&key_path)?;
            let fingerprint = sha256_fingerprint(&cert_der);
            return Ok(Self {
                cert_der,
                key_der,
                fingerprint,
            });
        }
        let id = Self::generate_ephemeral()?;
        fs::write(&cert_path, &id.cert_der)?;
        write_private_file(&key_path, &id.key_der)?;
        Ok(id)
    }
}

/// Persistent or ephemeral Ed25519 TLS 1.3 client identity presented during mTLS handshakes.
#[derive(Clone)]
pub struct ClientIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: [u8; 32],
}

impl ClientIdentity {
    pub fn generate_ephemeral() -> Result<Self, TransportError> {
        let key_pair = KeyPair::generate_for(&PKCS_ED25519)
            .map_err(|e| TransportError::Tls(format!("Ed25519 keygen failed: {e}")))?;
        let params = CertificateParams::new(vec!["vela-client.local".to_string()])
            .map_err(|e| TransportError::Tls(format!("client cert params failed: {e}")))?;
        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| TransportError::Tls(format!("client cert sign failed: {e}")))?;
        let cert_der = cert.der().to_vec();
        let key_der = key_pair.serialize_der();
        let fingerprint = sha256_fingerprint(&cert_der);
        Ok(Self {
            cert_der,
            key_der,
            fingerprint,
        })
    }

    pub fn load_or_generate(dir: &Path) -> Result<Self, TransportError> {
        fs::create_dir_all(dir)?;
        let cert_path = dir.join("client_cert.der");
        let key_path = dir.join("client_key.der");
        if cert_path.exists() && key_path.exists() {
            let cert_der = fs::read(&cert_path)?;
            let key_der = fs::read(&key_path)?;
            if !cert_der.is_empty() && !key_der.is_empty() {
                let fingerprint = sha256_fingerprint(&cert_der);
                return Ok(Self {
                    cert_der,
                    key_der,
                    fingerprint,
                });
            }
        }
        let id = Self::generate_ephemeral()?;
        fs::write(&cert_path, &id.cert_der)?;
        write_private_file(&key_path, &id.key_der)?;
        Ok(id)
    }

    pub fn fingerprint_hex(&self) -> String {
        format_fingerprint_hex(&self.fingerprint)
    }

    /// Extracts the raw 32-byte Ed25519 private seed from this identity's PKCS#8 `key_der`
    /// so `iroh` P2P and mTLS 1.3 share one unified cryptographic device keypair.
    pub fn ed25519_secret_seed(&self) -> Option<[u8; 32]> {
        extract_ed25519_seed_from_pkcs8_der(&self.key_der)
    }

    /// Extracts the raw 32-byte Ed25519 public key from this identity's self-signed X.509 `cert_der`.
    pub fn ed25519_pubkey(&self) -> Option<[u8; 32]> {
        extract_ed25519_pubkey_from_cert_der(&self.cert_der)
    }
}

/// RFC 8410 Ed25519 AlgorithmIdentifier OID (`1.3.101.112`) encoded as DER TLV.
const DER_OID_ED25519: &[u8] = &[0x06, 0x03, 0x2B, 0x65, 0x70];

/// Strict minimal ASN.1 DER TLV parser returning `(tag, content, remaining)`.
fn parse_der_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let &tag = input.first()?;
    let &len_byte = input.get(1)?;
    let (hdr_len, content_len) = if len_byte < 0x80 {
        (2usize, len_byte as usize)
    } else {
        let num_bytes = (len_byte & 0x7F) as usize;
        if num_bytes == 0 || num_bytes > 4 {
            return None;
        }
        let len_slice = input.get(2..2 + num_bytes)?;
        if len_slice[0] == 0 {
            return None; // Non-minimal DER length encoding
        }
        let mut len = 0usize;
        for &b in len_slice {
            len = (len << 8) | (b as usize);
        }
        if len < 0x80 {
            return None; // Long form used for short length
        }
        (2 + num_bytes, len)
    };
    let end = hdr_len.checked_add(content_len)?;
    if end > input.len() {
        return None;
    }
    Some((tag, &input[hdr_len..end], &input[end..]))
}

/// Extracts the 32-byte Ed25519 seed from a PKCS#8 v1 or v2 DER private key (`RFC 8410 §7`).
pub fn extract_ed25519_seed_from_pkcs8_der(pkcs8_der: &[u8]) -> Option<[u8; 32]> {
    let (tag, body, rest) = parse_der_tlv(pkcs8_der)?;
    if tag != 0x30 || !rest.is_empty() {
        return None;
    }
    // version INTEGER (v1 = 0, v2 = 1)
    let (v_tag, _v_val, after_ver) = parse_der_tlv(body)?;
    if v_tag != 0x02 {
        return None;
    }
    // privateKeyAlgorithm AlgorithmIdentifier SEQUENCE { OID 1.3.101.112 } (no parameters)
    let (alg_tag, alg_body, after_alg) = parse_der_tlv(after_ver)?;
    if alg_tag != 0x30 || alg_body != DER_OID_ED25519 {
        return None;
    }
    // privateKey OCTET STRING wrapping CurvePrivateKey OCTET STRING (32 bytes)
    let (pk_tag, pk_body, _after_pk) = parse_der_tlv(after_alg)?;
    if pk_tag != 0x04 {
        return None;
    }
    let (inner_tag, seed, inner_rest) = parse_der_tlv(pk_body)?;
    if inner_tag != 0x04 || !inner_rest.is_empty() || seed.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(seed);
    Some(out)
}

/// Extracts the 32-byte Ed25519 public key from an X.509 DER certificate's `SubjectPublicKeyInfo`.
pub fn extract_ed25519_pubkey_from_cert_der(cert_der: &[u8]) -> Option<[u8; 32]> {
    let (tag, cert_body, rest) = parse_der_tlv(cert_der)?;
    if tag != 0x30 || !rest.is_empty() {
        return None;
    }
    // tbsCertificate SEQUENCE
    let (tbs_tag, mut cursor, _after_tbs) = parse_der_tlv(cert_body)?;
    if tbs_tag != 0x30 {
        return None;
    }
    // Optional [0] EXPLICIT version
    if cursor.first().copied() == Some(0xA0) {
        let (_, _, next) = parse_der_tlv(cursor)?;
        cursor = next;
    }
    // serialNumber INTEGER
    let (t, _, next) = parse_der_tlv(cursor)?;
    if t != 0x02 {
        return None;
    }
    cursor = next;
    // signature, issuer, validity, subject — 4 consecutive SEQUENCEs
    for _ in 0..4 {
        let (t, _, next) = parse_der_tlv(cursor)?;
        if t != 0x30 {
            return None;
        }
        cursor = next;
    }
    // subjectPublicKeyInfo SEQUENCE
    let (spki_tag, spki_body, _) = parse_der_tlv(cursor)?;
    if spki_tag != 0x30 {
        return None;
    }
    let (alg_tag, alg_body, after_alg) = parse_der_tlv(spki_body)?;
    if alg_tag != 0x30 || alg_body != DER_OID_ED25519 {
        return None;
    }
    let (bits_tag, bits_body, spki_rest) = parse_der_tlv(after_alg)?;
    if bits_tag != 0x03 || !spki_rest.is_empty() || bits_body.len() != 33 || bits_body[0] != 0x00 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bits_body[1..33]);
    Some(out)
}

#[derive(Default)]
struct ClientIdentityState {
    dir: Option<PathBuf>,
    cached: Option<Arc<ClientIdentity>>,
}

static CLIENT_IDENTITY_STATE: LazyLock<RwLock<ClientIdentityState>> =
    LazyLock::new(|| RwLock::new(ClientIdentityState::default()));

/// Configures the directory where client Ed25519 TLS (`client_cert.der`/`client_key.der`)
/// and P2P (`p2p_secret.key`) identities are persisted.
/// Passing `None` switches back to a process-scoped ephemeral Ed25519 identity.
pub fn set_client_identity_dir(
    dir: Option<PathBuf>,
) -> Result<Arc<ClientIdentity>, TransportError> {
    let loaded = match &dir {
        Some(path) => Arc::new(ClientIdentity::load_or_generate(path)?),
        None => Arc::new(ClientIdentity::generate_ephemeral()?),
    };
    let mut state = CLIENT_IDENTITY_STATE
        .write()
        .unwrap_or_else(|e| e.into_inner());
    state.dir = dir;
    state.cached = Some(loaded.clone());
    Ok(loaded)
}

/// Returns the currently configured client identity directory, if any.
pub fn client_identity_dir() -> Option<PathBuf> {
    CLIENT_IDENTITY_STATE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .dir
        .clone()
}

/// Returns the active client Ed25519 identity, loading from `client_identity_dir` if set
/// or auto-generating a process-scoped ephemeral Ed25519 identity otherwise.
pub fn default_client_identity() -> Result<Arc<ClientIdentity>, TransportError> {
    {
        let state = CLIENT_IDENTITY_STATE
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(id) = &state.cached {
            return Ok(id.clone());
        }
    }
    let mut state = CLIENT_IDENTITY_STATE
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(id) = &state.cached {
        return Ok(id.clone());
    }
    let id = match &state.dir {
        Some(dir) => Arc::new(ClientIdentity::load_or_generate(dir)?),
        None => Arc::new(ClientIdentity::generate_ephemeral()?),
    };
    state.cached = Some(id.clone());
    Ok(id)
}

pub fn sha256_fingerprint(der: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(der);
    hasher.finalize().into()
}

pub fn format_fingerprint_hex(fp: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in fp {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn parse_fingerprint_hex(hex: &str) -> Result<[u8; 32], String> {
    let clean: String = hex
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    if clean.len() != 64 {
        return Err(format!("expected 64 hex chars, got {}", clean.len()));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16)
            .map_err(|e| format!("bad hex byte at {i}: {e}"))?;
    }
    Ok(out)
}

/// Generates a 128-bit (32 lowercase hex chars) cryptographically random pairing token.
pub fn generate_pairing_token() -> Result<String, TransportError> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| TransportError::Tls(format!("OS CSPRNG failed: {e}")))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() || ab.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Host-enforced capability tier bound to an enrolled peer in `AuthorizedClientsStore`.
///
/// Legacy `authorized_clients.json` entries without this field deserialize as `FullControl`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ClientPermissionTier {
    /// Read-only observation (`SnapshotRequest`, `AxTreeRequest`, `AxInspectRequest`, window/display list).
    /// All input injection, semantic actions, window moves, clipboard push, and file offers are rejected.
    ObserveOnly,
    /// Full observation + input/AX actions strictly confined to the isolated `"virtual"` display
    /// (blocks switching to `"primary"` / `"physical:*"` and blocks `ConfirmFocusBorrow`).
    VirtualOnly,
    /// Full existing host control (still governed by 1.5s HID guard and secure-field zero-read).
    #[default]
    FullControl,
}

impl ClientPermissionTier {
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::ObserveOnly => 0,
            Self::VirtualOnly => 1,
            Self::FullControl => 2,
        }
    }

    pub const fn from_u8(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::ObserveOnly),
            1 => Some(Self::VirtualOnly),
            2 => Some(Self::FullControl),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ObserveOnly => "observe_only",
            Self::VirtualOnly => "virtual_only",
            Self::FullControl => "full_control",
        }
    }

    pub fn from_str_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "observe_only" | "observe-only" | "observe" => Some(Self::ObserveOnly),
            "virtual_only" | "virtual-only" | "virtual" => Some(Self::VirtualOnly),
            "full_control" | "full-control" | "full" => Some(Self::FullControl),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthorizedClientRecord {
    /// Cryptographic peer identifier (`"tls:<64hex>"` for mTLS client cert SHA-256 or
    /// `"p2p:<endpoint_id>"` for `iroh` P2P Ed25519 peer).
    pub peer_id: String,
    /// Unified 64-hex lowercase Ed25519 public key (= `iroh::EndpointId`) shared across mTLS 1.3
    /// and `iroh` P2P so one paired device roams seamlessly across LAN, Tailscale, USB, and P2P.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed25519_pubkey: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub enrolled_at_unix: u64,
    /// Host-enforced permission tier for this peer (`observe_only` / `virtual_only` / `full_control`).
    #[serde(default)]
    pub permission_tier: ClientPermissionTier,
}

fn normalize_ed25519_pubkey_hex(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(raw.to_ascii_lowercase())
    } else {
        None
    }
}

fn infer_ed25519_pubkey(peer_id: &str, explicit: Option<&str>) -> Option<String> {
    if let Some(pk) = normalize_ed25519_pubkey_hex(explicit) {
        return Some(pk);
    }
    let trimmed = peer_id.trim();
    if let Some(rest) = trimmed
        .strip_prefix("p2p:")
        .or_else(|| trimmed.strip_prefix("P2P:"))
    {
        return normalize_ed25519_pubkey_hex(Some(rest));
    }
    None
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AuthorizedClientsFile {
    version: u32,
    clients: Vec<AuthorizedClientRecord>,
}

/// Host-side persistent authorized peer store backed by `<cert_dir>/authorized_clients.json`
/// (`0o600` on Unix + owner-only ACL hook).
#[derive(Debug)]
pub struct AuthorizedClientsStore {
    path: Option<PathBuf>,
    records: BTreeMap<String, AuthorizedClientRecord>,
}

impl AuthorizedClientsStore {
    pub const FILENAME: &'static str = "authorized_clients.json";

    pub fn in_memory() -> Self {
        Self {
            path: None,
            records: BTreeMap::new(),
        }
    }

    pub fn load_or_create(cert_dir: &Path) -> Result<Self, TransportError> {
        fs::create_dir_all(cert_dir)?;
        let path = cert_dir.join(Self::FILENAME);
        let mut records = BTreeMap::new();
        if path.exists() {
            let raw = fs::read_to_string(&path)?;
            if !raw.trim().is_empty()
                && let Ok(parsed) = serde_json::from_str::<AuthorizedClientsFile>(&raw)
            {
                for mut rec in parsed.clients {
                    rec.ed25519_pubkey =
                        infer_ed25519_pubkey(&rec.peer_id, rec.ed25519_pubkey.as_deref());
                    records.insert(rec.peer_id.clone(), rec);
                }
            }
            let _ = restrict_owner_only(&path);
        } else {
            let empty = AuthorizedClientsFile {
                version: 1,
                clients: Vec::new(),
            };
            let json = serde_json::to_vec_pretty(&empty)
                .map_err(|e| TransportError::Tls(format!("serialize auth store failed: {e}")))?;
            write_private_file_atomic(&path, &json)?;
        }
        Ok(Self {
            path: Some(path),
            records,
        })
    }

    pub fn is_authorized(&self, peer_id: &str) -> bool {
        self.is_authorized_identity(peer_id, None)
    }

    pub fn is_authorized_identity(&self, peer_id: &str, ed25519_pubkey: Option<&str>) -> bool {
        if self.records.contains_key(peer_id) {
            return true;
        }
        if let Some(pk) = infer_ed25519_pubkey(peer_id, ed25519_pubkey) {
            let p2p_key = format!("p2p:{pk}");
            return self.records.values().any(|rec| {
                rec.ed25519_pubkey.as_deref() == Some(pk.as_str()) || rec.peer_id == p2p_key
            });
        }
        false
    }

    /// Backfills `ed25519_pubkey` onto an existing legacy `tls:<fp>` record once so already-paired
    /// devices automatically gain seamless P2P authorization on their next direct LAN/Tailscale connect.
    pub fn backfill_ed25519_pubkey(
        &mut self,
        peer_id: &str,
        ed25519_pubkey: &str,
    ) -> Result<bool, TransportError> {
        let Some(pk) = normalize_ed25519_pubkey_hex(Some(ed25519_pubkey)) else {
            return Ok(false);
        };
        let Some(rec) = self.records.get_mut(peer_id) else {
            return Ok(false);
        };
        if rec.ed25519_pubkey.is_some() {
            return Ok(false);
        }
        rec.ed25519_pubkey = Some(pk);
        self.persist()?;
        Ok(true)
    }

    pub fn enroll(
        &mut self,
        peer_id: String,
        client_id: Option<String>,
        client_name: Option<String>,
    ) -> Result<(), TransportError> {
        self.enroll_with_pubkey(peer_id, None, client_id, client_name)
    }

    pub fn enroll_with_pubkey(
        &mut self,
        peer_id: String,
        ed25519_pubkey: Option<&str>,
        client_id: Option<String>,
        client_name: Option<String>,
    ) -> Result<(), TransportError> {
        let pk = infer_ed25519_pubkey(&peer_id, ed25519_pubkey);
        let preserved_tier = self
            .find_permission_tier(&peer_id, pk.as_deref())
            .unwrap_or_default();
        if let Some(ref pk_hex) = pk {
            // Keep one canonical record per cryptographic device keypair so peer counts and
            // revocation stay atomic across LAN mTLS and iroh P2P.
            self.records.retain(|k, existing| {
                k == &peer_id || existing.ed25519_pubkey.as_deref() != Some(pk_hex.as_str())
            });
        }
        let rec = AuthorizedClientRecord {
            peer_id: peer_id.clone(),
            ed25519_pubkey: pk,
            client_id,
            client_name,
            enrolled_at_unix: now_unix_secs(),
            permission_tier: preserved_tier,
        };
        self.records.insert(peer_id, rec);
        self.persist()
    }

    fn find_permission_tier(
        &self,
        peer_id: &str,
        ed25519_pubkey: Option<&str>,
    ) -> Option<ClientPermissionTier> {
        if let Some(rec) = self.records.get(peer_id) {
            return Some(rec.permission_tier);
        }
        if let Some(pk) = infer_ed25519_pubkey(peer_id, ed25519_pubkey) {
            let p2p_key = format!("p2p:{pk}");
            return self
                .records
                .values()
                .find(|rec| {
                    rec.ed25519_pubkey.as_deref() == Some(pk.as_str()) || rec.peer_id == p2p_key
                })
                .map(|rec| rec.permission_tier);
        }
        None
    }

    pub fn permission_tier(&self, peer_id: &str) -> ClientPermissionTier {
        self.permission_tier_identity(peer_id, None)
    }

    pub fn permission_tier_identity(
        &self,
        peer_id: &str,
        ed25519_pubkey: Option<&str>,
    ) -> ClientPermissionTier {
        self.find_permission_tier(peer_id, ed25519_pubkey)
            .unwrap_or_default()
    }

    pub fn set_permission_tier(
        &mut self,
        peer_id: &str,
        tier: ClientPermissionTier,
    ) -> Result<bool, TransportError> {
        let mut updated = false;
        if let Some(rec) = self.records.get_mut(peer_id) {
            rec.permission_tier = tier;
            updated = true;
        } else if let Some(pk) = infer_ed25519_pubkey(peer_id, None) {
            let p2p_key = format!("p2p:{pk}");
            for rec in self.records.values_mut() {
                if rec.ed25519_pubkey.as_deref() == Some(pk.as_str()) || rec.peer_id == p2p_key {
                    rec.permission_tier = tier;
                    updated = true;
                }
            }
        }
        if updated {
            self.persist()?;
        }
        Ok(updated)
    }

    pub fn revoke(&mut self, peer_id: &str) -> Result<bool, TransportError> {
        let removed_rec = self.records.remove(peer_id);
        let target_pk = removed_rec
            .as_ref()
            .and_then(|r| r.ed25519_pubkey.clone())
            .or_else(|| infer_ed25519_pubkey(peer_id, None));
        let mut removed = removed_rec.is_some();
        if let Some(ref pk_hex) = target_pk {
            let before = self.records.len();
            let p2p_key = format!("p2p:{pk_hex}");
            self.records.retain(|_, existing| {
                existing.ed25519_pubkey.as_deref() != Some(pk_hex.as_str())
                    && existing.peer_id != p2p_key
            });
            if self.records.len() != before {
                removed = true;
            }
        }
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    pub fn revoke_all(&mut self) -> Result<usize, TransportError> {
        let count = self.records.len();
        if count > 0 {
            self.records.clear();
            self.persist()?;
        }
        Ok(count)
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn list(&self) -> Vec<AuthorizedClientRecord> {
        self.records.values().cloned().collect()
    }

    fn persist(&self) -> Result<(), TransportError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let payload = AuthorizedClientsFile {
            version: 1,
            clients: self.records.values().cloned().collect(),
        };
        let json = serde_json::to_vec_pretty(&payload)
            .map_err(|e| TransportError::Tls(format!("serialize auth store failed: {e}")))?;
        write_private_file_atomic(path, &json)?;
        Ok(())
    }
}

struct HostAuthInner {
    enforced: bool,
    pairing_token: String,
    store: AuthorizedClientsStore,
}

/// Thread-safe host authentication & enrollment coordinator shared by `VelaServer` and incoming
/// handshakes.
pub struct HostAuthManager {
    inner: Mutex<HostAuthInner>,
}

impl HostAuthManager {
    pub fn new(cert_dir: Option<&Path>, enforced_by_default: bool) -> Result<Self, TransportError> {
        let store = match cert_dir {
            Some(dir) => AuthorizedClientsStore::load_or_create(dir)?,
            None => AuthorizedClientsStore::in_memory(),
        };
        let pairing_token = generate_pairing_token()?;
        Ok(Self {
            inner: Mutex::new(HostAuthInner {
                enforced: enforced_by_default,
                pairing_token,
                store,
            }),
        })
    }

    pub fn is_enforced(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enforced
    }

    pub fn set_enforced(&self, enforced: bool) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enforced = enforced;
    }

    pub fn pairing_token(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pairing_token
            .clone()
    }

    pub fn rotate_pairing_token(&self) -> Result<String, TransportError> {
        let next = generate_pairing_token()?;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.pairing_token = next.clone();
        Ok(next)
    }

    pub fn is_authorized(&self, peer_id: &str) -> bool {
        self.is_authorized_identity(peer_id, None)
    }

    pub fn is_authorized_identity(&self, peer_id: &str, ed25519_pubkey: Option<&str>) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .is_authorized_identity(peer_id, ed25519_pubkey)
    }

    pub fn backfill_ed25519_pubkey(
        &self,
        peer_id: &str,
        ed25519_pubkey: &str,
    ) -> Result<bool, TransportError> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .backfill_ed25519_pubkey(peer_id, ed25519_pubkey)
    }

    pub fn enroll_peer(
        &self,
        peer_id: String,
        client_id: Option<String>,
        client_name: Option<String>,
    ) -> Result<(), TransportError> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .enroll(peer_id, client_id, client_name)
    }

    pub fn verify_token_and_enroll(
        &self,
        peer_id: &str,
        candidate_token: &str,
        client_id: Option<String>,
        client_name: Option<String>,
    ) -> Result<bool, TransportError> {
        self.verify_token_and_enroll_with_pubkey(
            peer_id,
            None,
            candidate_token,
            client_id,
            client_name,
        )
    }

    pub fn verify_token_and_enroll_with_pubkey(
        &self,
        peer_id: &str,
        ed25519_pubkey: Option<&str>,
        candidate_token: &str,
        client_id: Option<String>,
        client_name: Option<String>,
    ) -> Result<bool, TransportError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !constant_time_eq_str(&guard.pairing_token, candidate_token.trim()) {
            return Ok(false);
        }
        guard.store.enroll_with_pubkey(
            peer_id.to_string(),
            ed25519_pubkey,
            client_id,
            client_name,
        )?;
        // Single-use pairing token defense: immediately rotate the pairing token after enrolling
        // a new peer so an accidentally shared QR screenshot can never enroll additional devices.
        // Already-enrolled peers authenticate via their unified Ed25519 mTLS/P2P identity.
        if let Ok(next_token) = generate_pairing_token() {
            guard.pairing_token = next_token;
        }
        Ok(true)
    }

    pub fn authorized_peers(&self) -> Vec<AuthorizedClientRecord> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .list()
    }

    pub fn permission_tier(&self, peer_id: &str) -> ClientPermissionTier {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .permission_tier(peer_id)
    }

    pub fn set_permission_tier(
        &self,
        peer_id: &str,
        tier: ClientPermissionTier,
    ) -> Result<bool, TransportError> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .set_permission_tier(peer_id, tier)
    }

    pub fn authorized_peer_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .len()
    }

    pub fn revoke_peer(&self, peer_id: &str) -> Result<bool, TransportError> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .revoke(peer_id)
    }

    /// Emergency credential reset: removes every enrolled client certificate AND rotates the
    /// active pairing token atomically so leaked QR codes and previously paired peers are locked out.
    pub fn revoke_all_peers_and_rotate(&self) -> Result<(usize, String), TransportError> {
        let next = generate_pairing_token()?;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let removed = guard.store.revoke_all()?;
        guard.pairing_token = next.clone();
        Ok((removed, next))
    }
}

/// Custom `rustls` client certificate verifier for Vela mTLS 1.3:
/// accepts any self-signed client certificate whose TLS 1.3 handshake signature cryptographically
/// verifies against its public key, so `VelaServer` can extract the verified `peer_client_fp`
/// from `quinn::Connection::peer_identity()` and enforce authorization against
/// `AuthorizedClientsStore` + `Hello.pairing_token`.
#[derive(Debug)]
struct VelaClientCertVerifier {
    supported: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for VelaClientCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        // Keep `offer_client_auth() == true` so all v0.5+ clients present Ed25519 certs for
        // cryptographic mTLS 1.3; allowing TLS completion when no cert is presented lets
        // `IncomingClient::accept()` close cleanly with code `401` (`client_upgrade_required_v0_5`)
        // instead of an opaque TLS handshake alert against legacy v0.3 clients.
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        if end_entity.as_ref().is_empty() {
            return Err(TlsError::InvalidCertificate(CertificateError::BadEncoding));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.supported)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

/// Extracts the SHA-256 fingerprint `[u8; 32]` of the cryptographically verified TLS 1.3 client
/// certificate from an accepted `quinn::Connection`.
pub fn extract_peer_client_fingerprint(conn: &quinn::Connection) -> Option<[u8; 32]> {
    let identity = conn.peer_identity()?;
    let certs = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    let end_entity = certs.first()?;
    if end_entity.as_ref().is_empty() {
        return None;
    }
    Some(sha256_fingerprint(end_entity.as_ref()))
}

/// Extracts the 32-byte Ed25519 public key from the cryptographically verified TLS 1.3 client
/// certificate on an accepted `quinn::Connection`.
pub fn extract_peer_client_ed25519_pubkey(conn: &quinn::Connection) -> Option<[u8; 32]> {
    let identity = conn.peer_identity()?;
    let certs = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    let end_entity = certs.first()?;
    extract_ed25519_pubkey_from_cert_der(end_entity.as_ref())
}

pub fn build_server_config(identity: &HostIdentity) -> Result<quinn::ServerConfig, TransportError> {
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    #[allow(deprecated)]
    let supported = rustls::crypto::ring::default_provider().signature_verification_algorithms;
    let client_verifier = Arc::new(VelaClientCertVerifier { supported });

    let mut crypto = rustls::ServerConfig::builder()
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(vec![cert], key)
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    crypto.alpn_protocols = vec![b"vela/1".to_vec()];

    let quic_cfg = quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    Ok(quinn::ServerConfig::with_crypto(Arc::new(quic_cfg)))
}

#[derive(Debug)]
struct PinnedCertVerifier {
    expected_fp: Option<[u8; 32]>,
    observed_fp: Arc<Mutex<Option<[u8; 32]>>>,
    supported: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let actual = sha256_fingerprint(end_entity.as_ref());
        if let Some(expected) = self.expected_fp
            && actual != expected
        {
            return Err(TlsError::General(format!(
                "certificate fingerprint mismatch: expected {}, got {}",
                format_fingerprint_hex(&expected),
                format_fingerprint_hex(&actual)
            )));
        }
        *self.observed_fp.lock().unwrap_or_else(|e| e.into_inner()) = Some(actual);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.supported)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

pub type ObservedFingerprint = Arc<Mutex<Option<[u8; 32]>>>;

/// Builds a QUIC client config with explicit Ed25519 mTLS client identity and optional server pinning.
pub fn build_client_config_with_identity(
    pinned: Option<[u8; 32]>,
    client_identity: &ClientIdentity,
) -> Result<(quinn::ClientConfig, ObservedFingerprint), TransportError> {
    let observed = Arc::new(Mutex::new(None));
    #[allow(deprecated)]
    let supported = rustls::crypto::ring::default_provider().signature_verification_algorithms;
    let verifier = Arc::new(PinnedCertVerifier {
        expected_fp: pinned,
        observed_fp: observed.clone(),
        supported,
    });

    let client_cert = CertificateDer::from(client_identity.cert_der.clone());
    let client_key =
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(client_identity.key_der.clone()));
    let mut crypto = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![client_cert], client_key)
        .map_err(|e| TransportError::Tls(format!("client auth cert config failed: {e}")))?;
    crypto.alpn_protocols = vec![b"vela/1".to_vec()];

    let quic_cfg = quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    Ok((quinn::ClientConfig::new(Arc::new(quic_cfg)), observed))
}

/// Builds a QUIC client config using the configured persistent (or ephemeral) Ed25519 client identity.
pub fn build_client_config(
    pinned: Option<[u8; 32]>,
) -> Result<(quinn::ClientConfig, ObservedFingerprint), TransportError> {
    let identity = default_client_identity()?;
    build_client_config_with_identity(pinned, &identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn client_identity_persists_ed25519_with_0600_and_auth_store_persists() {
        let dir = std::env::temp_dir().join(format!(
            "vela_tls_identity_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);

        let id1 = ClientIdentity::load_or_generate(&dir).unwrap();
        let id2 = ClientIdentity::load_or_generate(&dir).unwrap();
        assert_eq!(id1.fingerprint, id2.fingerprint);
        assert_eq!(id1.fingerprint_hex().len(), 64);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let key_mode = fs::metadata(dir.join("client_key.der"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(key_mode, 0o600);
        }

        let auth = HostAuthManager::new(Some(&dir), true).unwrap();
        assert!(auth.is_enforced());
        let tok1 = auth.pairing_token();
        assert_eq!(tok1.len(), 32);

        let peer_id = format!("tls:{}", id1.fingerprint_hex());
        assert!(!auth.is_authorized(&peer_id));
        assert!(
            !auth
                .verify_token_and_enroll(&peer_id, "wrong", None, None)
                .unwrap()
        );
        assert!(!auth.is_authorized(&peer_id));

        assert!(
            auth.verify_token_and_enroll(
                &peer_id,
                &tok1,
                Some("pixel-9".into()),
                Some("Pixel".into())
            )
            .unwrap()
        );
        assert!(auth.is_authorized(&peer_id));

        let tok2 = auth.rotate_pairing_token().unwrap();
        assert_ne!(tok1, tok2);

        // Reload store from disk and confirm enrollment & 0o600 permission persisted
        let reloaded = AuthorizedClientsStore::load_or_create(&dir).unwrap();
        assert!(reloaded.is_authorized(&peer_id));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let store_mode = fs::metadata(dir.join(AuthorizedClientsStore::FILENAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(store_mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn permission_tier_defaults_legacy_records_persists_and_resolves_across_p2p_pubkey() {
        let dir = std::env::temp_dir().join(format!(
            "vela_tls_tier_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. Legacy v0.7 authorized_clients.json without `permission_tier` defaults to FullControl.
        let legacy_pk = "a".repeat(64);
        let legacy_peer = format!("tls:{}", "b".repeat(64));
        let legacy_json = format!(
            r#"{{"version":1,"clients":[{{"peer_id":"{legacy_peer}","ed25519_pubkey":"{legacy_pk}","client_id":"agent-1","client_name":"Vela CLI","enrolled_at_unix":1700000000}}]}}"#
        );
        fs::write(dir.join(AuthorizedClientsStore::FILENAME), legacy_json).unwrap();

        let mut store = AuthorizedClientsStore::load_or_create(&dir).unwrap();
        assert_eq!(
            store.permission_tier(&legacy_peer),
            ClientPermissionTier::FullControl
        );

        // 2. Downgrade via peer_id -> persists and resolves for both tls:<fp> and p2p:<pk>.
        assert!(
            store
                .set_permission_tier(&legacy_peer, ClientPermissionTier::ObserveOnly)
                .unwrap()
        );
        assert_eq!(
            store.permission_tier(&legacy_peer),
            ClientPermissionTier::ObserveOnly
        );
        assert_eq!(
            store.permission_tier(&format!("p2p:{legacy_pk}")),
            ClientPermissionTier::ObserveOnly
        );

        let reloaded = AuthorizedClientsStore::load_or_create(&dir).unwrap();
        assert_eq!(
            reloaded.permission_tier(&legacy_peer),
            ClientPermissionTier::ObserveOnly
        );
        assert_eq!(
            reloaded.permission_tier(&format!("p2p:{legacy_pk}")),
            ClientPermissionTier::ObserveOnly
        );

        // 3. Re-enrolling same keypair preserves tier (cannot self-escalate via re-enroll).
        store
            .enroll_with_pubkey(
                legacy_peer.clone(),
                Some(&legacy_pk),
                Some("agent-1".into()),
                Some("Vela CLI".into()),
            )
            .unwrap();
        assert_eq!(
            store.permission_tier(&legacy_peer),
            ClientPermissionTier::ObserveOnly
        );

        // 4. Setting VirtualOnly via p2p:<pk> updates canonical record.
        assert!(
            store
                .set_permission_tier(
                    &format!("p2p:{legacy_pk}"),
                    ClientPermissionTier::VirtualOnly
                )
                .unwrap()
        );
        assert_eq!(
            store.permission_tier(&legacy_peer),
            ClientPermissionTier::VirtualOnly
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
