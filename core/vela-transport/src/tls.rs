use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Default validity window for a single-use host pairing token (120 seconds).
pub const DEFAULT_PAIRING_TOKEN_TTL: Duration = Duration::from_secs(120);

/// Injectable monotonic clock source for deterministic TTL expiration testing.
pub type MonotonicClock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Injectable CSPRNG token generator for deterministic failure testing.
pub type TokenGenerator = Arc<dyn Fn() -> Result<String, TransportError> + Send + Sync>;

/// Temp-file write callback used by [`AuthPersistOps`].
pub type WriteTmpFn = Arc<dyn Fn(&Path, &[u8]) -> std::io::Result<()> + Send + Sync>;

/// Atomic rename callback used by [`AuthPersistOps`].
pub type RenameFileFn = Arc<dyn Fn(&Path, &Path) -> std::io::Result<()> + Send + Sync>;

/// Injectable disk-first atomic persistence operations for `AuthorizedClientsStore`.
#[derive(Clone)]
pub struct AuthPersistOps {
    pub write_tmp: WriteTmpFn,
    pub rename: RenameFileFn,
}

impl std::fmt::Debug for AuthPersistOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthPersistOps(..)")
    }
}

impl AuthPersistOps {
    pub fn real() -> Self {
        Self {
            write_tmp: Arc::new(write_private_temp_file),
            rename: Arc::new(|from, to| fs::rename(from, to)),
        }
    }
}

/// Writes sensitive key or auth-store material with owner-only permissions (`0o600` on Unix)
/// and flushes data to disk via `sync_all()`.
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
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
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        restrict_owner_only(path)?;
    }
    Ok(())
}

fn write_private_temp_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        restrict_owner_only(path)?;
    }
    #[cfg(not(unix))]
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        restrict_owner_only(path)?;
    }
    Ok(())
}

fn unique_atomic_temp_path(path: &Path) -> PathBuf {
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("authorized_clients.json");
    let tmp_name = format!(".{base_name}.{pid}.{seq}.tmp");
    match path.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

fn write_private_file_atomic_with_ops(
    path: &Path,
    bytes: &[u8],
    ops: &AuthPersistOps,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = unique_atomic_temp_path(path);
    if let Err(err) = (ops.write_tmp)(&tmp, bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = (ops.rename)(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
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
/// (`0o600` on Unix + owner-only ACL hook). All mutations commit atomically to disk BEFORE
/// swapping in-memory state so failed writes never create ghost authorizations.
#[derive(Debug)]
pub struct AuthorizedClientsStore {
    path: Option<PathBuf>,
    records: BTreeMap<String, AuthorizedClientRecord>,
    persist_ops: AuthPersistOps,
}

impl AuthorizedClientsStore {
    pub const FILENAME: &'static str = "authorized_clients.json";

    pub fn in_memory() -> Self {
        Self {
            path: None,
            records: BTreeMap::new(),
            persist_ops: AuthPersistOps::real(),
        }
    }

    pub fn load_or_create(cert_dir: &Path) -> Result<Self, TransportError> {
        Self::load_or_create_with_ops(cert_dir, AuthPersistOps::real())
    }

    pub fn load_or_create_with_ops(
        cert_dir: &Path,
        persist_ops: AuthPersistOps,
    ) -> Result<Self, TransportError> {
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
            write_private_file_atomic_with_ops(&path, &json, &persist_ops)?;
        }
        Ok(Self {
            path: Some(path),
            records,
            persist_ops,
        })
    }

    pub fn set_persist_ops(&mut self, persist_ops: AuthPersistOps) {
        self.persist_ops = persist_ops;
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
        let Some(existing) = self.records.get(peer_id) else {
            return Ok(false);
        };
        if existing.ed25519_pubkey.is_some() {
            return Ok(false);
        }
        let mut candidate = self.records.clone();
        if let Some(rec) = candidate.get_mut(peer_id) {
            rec.ed25519_pubkey = Some(pk);
        }
        self.persist_records(&candidate)?;
        self.records = candidate;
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
        let mut candidate = self.records.clone();
        if let Some(ref pk_hex) = pk {
            // Keep one canonical record per cryptographic device keypair so peer counts and
            // revocation stay atomic across LAN mTLS and iroh P2P.
            candidate.retain(|k, existing| {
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
        candidate.insert(peer_id, rec);
        self.persist_records(&candidate)?;
        self.records = candidate;
        Ok(())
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
        let mut candidate = self.records.clone();
        let mut updated = false;
        if let Some(rec) = candidate.get_mut(peer_id) {
            rec.permission_tier = tier;
            updated = true;
        } else if let Some(pk) = infer_ed25519_pubkey(peer_id, None) {
            let p2p_key = format!("p2p:{pk}");
            for rec in candidate.values_mut() {
                if rec.ed25519_pubkey.as_deref() == Some(pk.as_str()) || rec.peer_id == p2p_key {
                    rec.permission_tier = tier;
                    updated = true;
                }
            }
        }
        if updated {
            self.persist_records(&candidate)?;
            self.records = candidate;
        }
        Ok(updated)
    }

    pub fn revoke(&mut self, peer_id: &str) -> Result<bool, TransportError> {
        let mut candidate = self.records.clone();
        let removed_rec = candidate.remove(peer_id);
        let target_pk = removed_rec
            .as_ref()
            .and_then(|r| r.ed25519_pubkey.clone())
            .or_else(|| infer_ed25519_pubkey(peer_id, None));
        let mut removed = removed_rec.is_some();
        if let Some(ref pk_hex) = target_pk {
            let before = candidate.len();
            let p2p_key = format!("p2p:{pk_hex}");
            candidate.retain(|_, existing| {
                existing.ed25519_pubkey.as_deref() != Some(pk_hex.as_str())
                    && existing.peer_id != p2p_key
            });
            if candidate.len() != before {
                removed = true;
            }
        }
        if removed {
            self.persist_records(&candidate)?;
            self.records = candidate;
        }
        Ok(removed)
    }

    pub fn revoke_all(&mut self) -> Result<usize, TransportError> {
        let count = self.records.len();
        if count > 0 {
            let empty = BTreeMap::new();
            self.persist_records(&empty)?;
            self.records = empty;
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

    fn persist_records(
        &self,
        records: &BTreeMap<String, AuthorizedClientRecord>,
    ) -> Result<(), TransportError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let payload = AuthorizedClientsFile {
            version: 1,
            clients: records.values().cloned().collect(),
        };
        let json = serde_json::to_vec_pretty(&payload)
            .map_err(|e| TransportError::Tls(format!("serialize auth store failed: {e}")))?;
        write_private_file_atomic_with_ops(path, &json, &self.persist_ops)?;
        Ok(())
    }
}

/// Finite state machine for single-use, TTL-bounded host pairing tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PairingTokenState {
    Active { token: String, deadline: Instant },
    Expired,
    Disabled,
}

/// Non-secret status view of the host pairing token state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingTokenStatus {
    Active { remaining: Duration },
    Expired,
    Disabled,
}

/// A downgrade invalidates previously accepted uploads, even if control is later restored.
#[derive(Clone)]
pub struct FileUploadPermit(Arc<AtomicBool>);

impl FileUploadPermit {
    pub fn is_valid(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

struct HostAuthInner {
    enforced: bool,
    pairing_state: PairingTokenState,
    ttl: Duration,
    clock: MonotonicClock,
    token_generator: TokenGenerator,
    store: AuthorizedClientsStore,
    uploads: BTreeMap<String, std::sync::Weak<AtomicBool>>,
}

impl HostAuthInner {
    fn invalidate_disallowed_uploads(&mut self) {
        self.uploads.retain(|id, weak| {
            let Some(permit) = weak.upgrade() else {
                return false;
            };
            if matches!(
                self.store.find_permission_tier(id, None),
                None | Some(ClientPermissionTier::ObserveOnly)
            ) {
                permit.store(false, Ordering::Release);
                return false;
            }
            true
        });
    }

    fn active_token_checked(&mut self) -> Option<String> {
        let now = (self.clock)();
        match &self.pairing_state {
            PairingTokenState::Active { token, deadline } => {
                if now >= *deadline {
                    self.pairing_state = PairingTokenState::Expired;
                    None
                } else {
                    Some(token.clone())
                }
            }
            PairingTokenState::Expired | PairingTokenState::Disabled => None,
        }
    }

    fn status_checked(&mut self) -> PairingTokenStatus {
        let now = (self.clock)();
        match &self.pairing_state {
            PairingTokenState::Active { deadline, .. } => {
                if now >= *deadline {
                    self.pairing_state = PairingTokenState::Expired;
                    PairingTokenStatus::Expired
                } else {
                    PairingTokenStatus::Active {
                        remaining: deadline.saturating_duration_since(now),
                    }
                }
            }
            PairingTokenState::Expired => PairingTokenStatus::Expired,
            PairingTokenState::Disabled => PairingTokenStatus::Disabled,
        }
    }
}

/// Thread-safe host authentication & enrollment coordinator shared by `VelaServer` and incoming
/// handshakes.
pub struct HostAuthManager {
    inner: Mutex<HostAuthInner>,
}

impl HostAuthManager {
    pub fn new(cert_dir: Option<&Path>, enforced_by_default: bool) -> Result<Self, TransportError> {
        Self::new_with_hooks(
            cert_dir,
            enforced_by_default,
            DEFAULT_PAIRING_TOKEN_TTL,
            Arc::new(Instant::now),
            Arc::new(generate_pairing_token),
            AuthPersistOps::real(),
        )
    }

    pub fn new_with_hooks(
        cert_dir: Option<&Path>,
        enforced_by_default: bool,
        ttl: Duration,
        clock: MonotonicClock,
        token_generator: TokenGenerator,
        persist_ops: AuthPersistOps,
    ) -> Result<Self, TransportError> {
        let store = match cert_dir {
            Some(dir) => AuthorizedClientsStore::load_or_create_with_ops(dir, persist_ops)?,
            None => {
                let mut s = AuthorizedClientsStore::in_memory();
                s.set_persist_ops(persist_ops);
                s
            }
        };
        let now = (clock)();
        let pairing_token = (token_generator)()?;
        let pairing_state = if ttl.is_zero() {
            PairingTokenState::Expired
        } else {
            PairingTokenState::Active {
                token: pairing_token,
                deadline: now + ttl,
            }
        };
        Ok(Self {
            inner: Mutex::new(HostAuthInner {
                enforced: enforced_by_default,
                pairing_state,
                ttl,
                clock,
                token_generator,
                store,
                uploads: BTreeMap::new(),
            }),
        })
    }

    pub fn set_token_generator(&self, token_generator: TokenGenerator) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .token_generator = token_generator;
    }

    pub fn set_persist_ops(&self, persist_ops: AuthPersistOps) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .set_persist_ops(persist_ops);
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

    /// Returns the currently active, unexpired pairing token, or `None` when expired or disabled.
    /// Reading NEVER extends the TTL and NEVER auto-rotates an expired/disabled token.
    pub fn active_pairing_token(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_token_checked()
    }

    /// Returns the active pairing token string, or an empty string when expired or disabled.
    pub fn pairing_token(&self) -> String {
        self.active_pairing_token().unwrap_or_default()
    }

    /// Returns the non-secret status of the pairing token state machine (`Active` / `Expired` / `Disabled`).
    pub fn pairing_token_status(&self) -> PairingTokenStatus {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status_checked()
    }

    /// Manually generates a fresh pairing token with a new TTL window (`now + ttl`).
    /// Re-enables pairing from `Expired` or `Disabled`. On RNG failure, transitions to `Disabled`.
    pub fn rotate_pairing_token(&self) -> Result<String, TransportError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = (guard.clock)();
        match (guard.token_generator)() {
            Ok(next) => {
                guard.pairing_state = if guard.ttl.is_zero() {
                    PairingTokenState::Expired
                } else {
                    PairingTokenState::Active {
                        token: next.clone(),
                        deadline: now + guard.ttl,
                    }
                };
                Ok(next)
            }
            Err(err) => {
                guard.pairing_state = PairingTokenState::Disabled;
                Err(err)
            }
        }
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

    /// Atomically verifies TTL + constant-time token match, consumes the matched token,
    /// pre-generates a replacement token, persists the candidate authorized peer table to disk
    /// FIRST, and only commits memory state after durable disk commit succeeds.
    ///
    /// On RNG or disk failure: rejects enrollment, does NOT restore the consumed token, leaves
    /// pairing `Disabled` (already-authorized peers continue reconnecting cleanly), and never
    /// leaks the token in error messages.
    pub fn verify_token_and_enroll_with_pubkey(
        &self,
        peer_id: &str,
        ed25519_pubkey: Option<&str>,
        candidate_token: &str,
        client_id: Option<String>,
        client_name: Option<String>,
    ) -> Result<bool, TransportError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = (guard.clock)();

        let matched = match &guard.pairing_state {
            PairingTokenState::Active { token, deadline } => {
                if now >= *deadline {
                    guard.pairing_state = PairingTokenState::Expired;
                    return Ok(false);
                }
                constant_time_eq_str(token, candidate_token.trim())
            }
            PairingTokenState::Expired | PairingTokenState::Disabled => return Ok(false),
        };
        if !matched {
            return Ok(false);
        }

        // Single-use consumption: invalidate matched token immediately so it can never be replayed
        // or restored if replacement RNG or atomic disk persistence fails.
        guard.pairing_state = PairingTokenState::Disabled;

        let next_token = (guard.token_generator)()?;

        // Disk-first atomic persistence: `enroll_with_pubkey` only mutates `guard.store.records`
        // AFTER temp-file write + sync_all + 0o600 + rename succeeds.
        guard.store.enroll_with_pubkey(
            peer_id.to_string(),
            ed25519_pubkey,
            client_id,
            client_name,
        )?;

        guard.pairing_state = if guard.ttl.is_zero() {
            PairingTokenState::Expired
        } else {
            PairingTokenState::Active {
                token: next_token,
                deadline: now + guard.ttl,
            }
        };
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
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let updated = inner.store.set_permission_tier(peer_id, tier)?;
        if updated && tier == ClientPermissionTier::ObserveOnly {
            inner.invalidate_disallowed_uploads();
        }
        Ok(updated)
    }

    pub fn file_upload_permit(&self, peer_id: &str) -> Option<FileUploadPermit> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let tier = inner.store.find_permission_tier(peer_id, None);
        if tier == Some(ClientPermissionTier::ObserveOnly) || (inner.enforced && tier.is_none()) {
            return None;
        }
        if let Some(active) = inner.uploads.get(peer_id).and_then(|weak| weak.upgrade()) {
            return Some(FileUploadPermit(active));
        }
        inner.uploads.retain(|_, weak| weak.strong_count() != 0);
        let permit = Arc::new(AtomicBool::new(true));
        inner
            .uploads
            .insert(peer_id.into(), Arc::downgrade(&permit));
        Some(FileUploadPermit(permit))
    }

    pub fn authorized_peer_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store
            .len()
    }

    pub fn revoke_peer(&self, peer_id: &str) -> Result<bool, TransportError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let revoked = inner.store.revoke(peer_id)?;
        if revoked {
            inner.invalidate_disallowed_uploads();
        }
        Ok(revoked)
    }

    /// Emergency credential reset: removes every enrolled client certificate (disk-first) AND
    /// rotates the active pairing token atomically so leaked QR codes and previously paired peers
    /// are locked out.
    pub fn revoke_all_peers_and_rotate(&self) -> Result<(usize, String), TransportError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = (guard.clock)();
        let removed = guard.store.revoke_all()?;
        guard.invalidate_disallowed_uploads();
        guard.pairing_state = PairingTokenState::Disabled;
        let next = (guard.token_generator)()?;
        guard.pairing_state = if guard.ttl.is_zero() {
            PairingTokenState::Expired
        } else {
            PairingTokenState::Active {
                token: next.clone(),
                deadline: now + guard.ttl,
            }
        };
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

/// Maximum distinct `(pinned_server_fp, client_identity_fp)` pairs retained in the bounded
/// in-memory TLS 1.3 client session cache for pinned mTLS 0-RTT resumption.
pub const CLIENT_SESSION_CACHE_MAX_PEERS: usize = 32;
/// Maximum TLS 1.3 tickets stored per `(pinned_server_fp, client_identity_fp)` entry.
pub const CLIENT_SESSION_TICKETS_PER_PEER: usize = 8;
/// Maximum stateful single-use TLS 1.3 session entries stored on the host server for 0-RTT
/// resumption with RFC 8446 §8.1 anti-replay protection.
pub const SERVER_SESSION_CACHE_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PinnedSessionCacheKey {
    server_fp: [u8; 32],
    client_fp: [u8; 32],
}

struct CachedPinnedClientCrypto {
    quic_cfg: Arc<quinn::crypto::rustls::QuicClientConfig>,
    observed_fp: ObservedFingerprint,
}

#[derive(Default)]
struct PinnedClientSessionRegistry {
    entries: VecDeque<(PinnedSessionCacheKey, CachedPinnedClientCrypto)>,
}

impl PinnedClientSessionRegistry {
    fn get_or_try_insert<F>(
        &mut self,
        key: PinnedSessionCacheKey,
        build: F,
    ) -> Result<
        (
            Arc<quinn::crypto::rustls::QuicClientConfig>,
            ObservedFingerprint,
        ),
        TransportError,
    >
    where
        F: FnOnce() -> Result<CachedPinnedClientCrypto, TransportError>,
    {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            let entry = self.entries.remove(pos).expect("position in bounds");
            let quic_cfg = entry.1.quic_cfg.clone();
            let observed_fp = entry.1.observed_fp.clone();
            self.entries.push_back(entry);
            return Ok((quic_cfg, observed_fp));
        }
        let built = build()?;
        let quic_cfg = built.quic_cfg.clone();
        let observed_fp = built.observed_fp.clone();
        while self.entries.len() >= CLIENT_SESSION_CACHE_MAX_PEERS {
            self.entries.pop_front();
        }
        self.entries.push_back((key, built));
        Ok((quic_cfg, observed_fp))
    }

    fn clear_all(&mut self) {
        self.entries.clear();
    }

    fn clear_host(&mut self, server_fp: [u8; 32]) {
        self.entries.retain(|(k, _)| k.server_fp != server_fp);
    }
}

static PINNED_CLIENT_SESSIONS: LazyLock<Mutex<PinnedClientSessionRegistry>> =
    LazyLock::new(|| Mutex::new(PinnedClientSessionRegistry::default()));

fn cached_pinned_client_crypto<F>(
    server_fp: [u8; 32],
    client_fp: [u8; 32],
    build: F,
) -> Result<
    (
        Arc<quinn::crypto::rustls::QuicClientConfig>,
        ObservedFingerprint,
    ),
    TransportError,
>
where
    F: FnOnce() -> Result<CachedPinnedClientCrypto, TransportError>,
{
    PINNED_CLIENT_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_try_insert(
            PinnedSessionCacheKey {
                server_fp,
                client_fp,
            },
            build,
        )
}

/// Clears all cached TLS 1.3 client resumption tickets across all pinned hosts.
pub fn clear_client_session_cache() {
    PINNED_CLIENT_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_all();
}

/// Clears cached TLS 1.3 client resumption tickets for a specific pinned host fingerprint.
pub fn clear_client_session_cache_for_host(server_fp: [u8; 32]) {
    PINNED_CLIENT_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_host(server_fp);
}

/// Extracts the SHA-256 fingerprint `[u8; 32]` of the cryptographically verified TLS 1.3 peer
/// end-entity certificate from a `quinn::Connection` (works on both full and PSK-resumed
/// connections because `rustls` preserves `peer_certificates` inside stateful session tickets).
pub fn extract_peer_cert_fingerprint(conn: &quinn::Connection) -> Option<[u8; 32]> {
    let identity = conn.peer_identity()?;
    let certs = identity.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    let end_entity = certs.first()?;
    if end_entity.as_ref().is_empty() {
        return None;
    }
    Some(sha256_fingerprint(end_entity.as_ref()))
}

/// Extracts the SHA-256 fingerprint `[u8; 32]` of the cryptographically verified TLS 1.3 client
/// certificate from an accepted `quinn::Connection`.
pub fn extract_peer_client_fingerprint(conn: &quinn::Connection) -> Option<[u8; 32]> {
    extract_peer_cert_fingerprint(conn)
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
    // Configure bounded stateful single-use TLS 1.3 session resumption + QUIC 0-RTT early data.
    // Security invariants:
    // - Per RFC 8446 §8.1 and rustls 0.23 (`server/tls13.rs`), 0-RTT early data is accepted
    //   strictly with stateful single-use `ServerSessionMemoryCache` (each ticket is consumed via
    //   `take()` on first use to prevent replay; stateless `Ticketer` disables 0-RTT in rustls).
    // - Per RFC 9001 §4.6.1, QUIC requires `max_early_data_size` to be `u32::MAX`.
    // - `rustls` binds the verified mTLS `client_cert_chain` inside the stateful session record
    //   and restores `peer_certificates` on resumption, while `send_half_rtt_data = false` and
    //   `IncomingClient::accept()` still enforce full TLS completion + `AuthorizedClientsStore`
    //   membership BEFORE admitting any session or processing control messages.
    crypto.session_storage =
        rustls::server::ServerSessionMemoryCache::new(SERVER_SESSION_CACHE_CAPACITY);
    crypto.max_early_data_size = u32::MAX;
    crypto.send_tls13_tickets = 2;
    crypto.send_half_rtt_data = false;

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
///
/// For pinned hosts (`pinned = Some(expected_fp)`), reuses a bounded per-`(expected_fp, client_fp)`
/// `Arc<QuicClientConfig>` backed by a dedicated `ClientSessionMemoryCache` with
/// `enable_early_data = true`. Preserving the same `ServerCertVerifier` and `ResolvesClientCert`
/// `Arc` identities satisfies `rustls 0.23`'s `ClientSessionCommon::compatible_config` check so
/// TLS 1.3 PSK / 0-RTT resumption works on reconnect while isolating tickets strictly per host
/// and client identity. Unpinned TOFU (`pinned = None`) disables resumption and 0-RTT completely.
pub fn build_client_config_with_identity(
    pinned: Option<[u8; 32]>,
    client_identity: &ClientIdentity,
) -> Result<(quinn::ClientConfig, ObservedFingerprint), TransportError> {
    if let Some(expected_fp) = pinned {
        let (quic_cfg, observed) =
            cached_pinned_client_crypto(expected_fp, client_identity.fingerprint, || {
                build_client_crypto_inner(Some(expected_fp), client_identity)
            })?;
        return Ok((quinn::ClientConfig::new(quic_cfg), observed));
    }

    let built = build_client_crypto_inner(None, client_identity)?;
    Ok((quinn::ClientConfig::new(built.quic_cfg), built.observed_fp))
}

fn build_client_crypto_inner(
    pinned: Option<[u8; 32]>,
    client_identity: &ClientIdentity,
) -> Result<CachedPinnedClientCrypto, TransportError> {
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
    if pinned.is_some() {
        let store = Arc::new(rustls::client::ClientSessionMemoryCache::new(
            CLIENT_SESSION_TICKETS_PER_PEER,
        ));
        crypto.resumption = rustls::client::Resumption::store(store);
        crypto.enable_early_data = true;
    } else {
        // Never resume sessions or attempt 0-RTT on unpinned / TOFU first-pair connections.
        crypto.resumption = rustls::client::Resumption::disabled();
        crypto.enable_early_data = false;
    }

    let quic_cfg = quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    Ok(CachedPinnedClientCrypto {
        quic_cfg: Arc::new(quic_cfg),
        observed_fp: observed,
    })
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

    #[test]
    fn pairing_token_ttl_before_boundary_after_and_read_never_extends() {
        let dir = std::env::temp_dir().join(format!(
            "vela_tls_ttl_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);

        let base = Instant::now();
        let elapsed_secs = Arc::new(AtomicU64::new(0));
        let clock_secs = elapsed_secs.clone();
        let clock: MonotonicClock =
            Arc::new(move || base + Duration::from_secs(clock_secs.load(Ordering::SeqCst)));

        let auth = HostAuthManager::new_with_hooks(
            Some(&dir),
            true,
            DEFAULT_PAIRING_TOKEN_TTL,
            clock,
            Arc::new(generate_pairing_token),
            AuthPersistOps::real(),
        )
        .unwrap();

        let tok1 = auth.active_pairing_token().expect("initial token active");
        assert_eq!(tok1.len(), 32);

        // Advance to 119s (< 120s): still active, and reading does NOT extend deadline.
        elapsed_secs.store(119, Ordering::SeqCst);
        assert_eq!(auth.active_pairing_token().as_deref(), Some(tok1.as_str()));
        assert_eq!(
            auth.pairing_token_status(),
            PairingTokenStatus::Active {
                remaining: Duration::from_secs(1)
            }
        );

        // Exact boundary (120s == deadline): MUST expire (`now >= deadline`), returning None/empty.
        elapsed_secs.store(120, Ordering::SeqCst);
        assert_eq!(auth.active_pairing_token(), None);
        assert_eq!(auth.pairing_token(), "");
        assert_eq!(auth.pairing_token_status(), PairingTokenStatus::Expired);
        assert!(
            !auth
                .verify_token_and_enroll("tls:boundary-peer", &tok1, None, None)
                .unwrap()
        );
        assert!(!auth.is_authorized("tls:boundary-peer"));

        // After deadline (125s > deadline): stays expired, NEVER auto-rotates in background.
        elapsed_secs.store(125, Ordering::SeqCst);
        assert_eq!(auth.active_pairing_token(), None);
        assert_eq!(auth.pairing_token_status(), PairingTokenStatus::Expired);
        assert!(
            !auth
                .verify_token_and_enroll("tls:after-peer", &tok1, None, None)
                .unwrap()
        );

        // Manual refresh re-activates pairing with a fresh 120s window (125s -> 245s).
        let tok2 = auth.rotate_pairing_token().unwrap();
        assert_ne!(tok2, tok1);
        assert_eq!(auth.active_pairing_token().as_deref(), Some(tok2.as_str()));
        elapsed_secs.store(244, Ordering::SeqCst);
        assert!(
            auth.verify_token_and_enroll("tls:valid-before-ttl", &tok2, None, None)
                .unwrap()
        );
        assert!(auth.is_authorized("tls:valid-before-ttl"));

        // Old consumed token cannot be replayed even though a fresh token was rotated.
        assert!(
            !auth
                .verify_token_and_enroll("tls:replay-peer", &tok2, None, None)
                .unwrap()
        );
        assert!(!auth.is_authorized("tls:replay-peer"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pairing_token_concurrent_dual_identity_single_winner_and_disk_consistency() {
        use std::sync::Barrier;

        let dir = std::env::temp_dir().join(format!(
            "vela_tls_race_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);

        let auth = Arc::new(HostAuthManager::new(Some(&dir), true).unwrap());
        let token = auth.active_pairing_token().unwrap();
        let barrier = Arc::new(Barrier::new(2));

        let mut handles = Vec::new();
        for idx in 0..2 {
            let auth_c = auth.clone();
            let tok_c = token.clone();
            let bar_c = barrier.clone();
            handles.push(std::thread::spawn(move || {
                let peer_id = format!("tls:{:064x}", idx + 1);
                bar_c.wait();
                let won = auth_c
                    .verify_token_and_enroll(&peer_id, &tok_c, Some(format!("c-{idx}")), None)
                    .unwrap();
                (peer_id, won)
            }));
        }

        let results: Vec<(String, bool)> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let winners: Vec<&String> = results
            .iter()
            .filter_map(|(pid, won)| won.then_some(pid))
            .collect();
        assert_eq!(
            winners.len(),
            1,
            "exactly one racer must win single-use token"
        );

        let winner_id = winners[0];
        let loser_id = &results.iter().find(|(_, won)| !won).unwrap().0;
        assert!(auth.is_authorized(winner_id));
        assert!(!auth.is_authorized(loser_id));
        assert_eq!(auth.authorized_peer_count(), 1);
        assert_ne!(auth.active_pairing_token().as_deref(), Some(token.as_str()));

        // Reload from disk matches in-memory state exactly.
        let reloaded = AuthorizedClientsStore::load_or_create(&dir).unwrap();
        assert!(reloaded.is_authorized(winner_id));
        assert!(!reloaded.is_authorized(loser_id));
        assert_eq!(reloaded.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pairing_token_rng_write_rename_faults_zero_ghost_auth_and_preserve_existing_lan_p2p_peers() {
        let dir = std::env::temp_dir().join(format!(
            "vela_tls_fault_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);

        let auth = HostAuthManager::new(Some(&dir), true).unwrap();

        // Pre-enroll existing authorized device A with unified Ed25519 pubkey (LAN + P2P).
        let peer_a_pk = "a".repeat(64);
        let peer_a_tls = format!("tls:{}", "1".repeat(64));
        let peer_a_p2p = format!("p2p:{peer_a_pk}");
        let tok0 = auth.active_pairing_token().unwrap();
        assert!(
            auth.verify_token_and_enroll_with_pubkey(
                &peer_a_tls,
                Some(&peer_a_pk),
                &tok0,
                Some("phone-a".into()),
                Some("Owner".into()),
            )
            .unwrap()
        );
        assert!(auth.is_authorized_identity(&peer_a_tls, Some(&peer_a_pk)));
        assert!(auth.is_authorized_identity(&peer_a_p2p, None));

        // 1. Inject RNG failure during enrollment of Peer B.
        let tok_before_rng_fail = auth.active_pairing_token().unwrap();
        auth.set_token_generator(Arc::new(|| {
            Err(TransportError::Tls("injected CSPRNG failure".into()))
        }));
        let err = auth
            .verify_token_and_enroll("tls:peer-b-rng", &tok_before_rng_fail, None, None)
            .expect_err("RNG failure must reject enrollment");
        assert!(
            !err.to_string().contains(&tok_before_rng_fail),
            "error must never leak pairing token"
        );
        assert!(!auth.is_authorized("tls:peer-b-rng"));
        assert_eq!(auth.active_pairing_token(), None);
        assert_eq!(auth.pairing_token_status(), PairingTokenStatus::Disabled);
        // Old token MUST NOT be restored even if RNG recovers before manual rotate.
        auth.set_token_generator(Arc::new(generate_pairing_token));
        assert!(
            !auth
                .verify_token_and_enroll("tls:peer-b-replay", &tok_before_rng_fail, None, None)
                .unwrap()
        );
        // Existing Peer A remains authorized over both LAN and P2P and on disk.
        assert!(auth.is_authorized_identity(&peer_a_tls, Some(&peer_a_pk)));
        assert!(auth.is_authorized_identity(&peer_a_p2p, None));
        let reloaded1 = AuthorizedClientsStore::load_or_create(&dir).unwrap();
        assert_eq!(reloaded1.len(), 1);
        assert!(reloaded1.is_authorized(&peer_a_tls));
        assert!(!reloaded1.is_authorized("tls:peer-b-rng"));

        // 2. Manual rotation recovers pairing; now inject temp-file WRITE failure.
        let tok_before_write_fail = auth.rotate_pairing_token().unwrap();
        auth.set_persist_ops(AuthPersistOps {
            write_tmp: Arc::new(|_tmp, _bytes| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected write_tmp failure",
                ))
            }),
            rename: Arc::new(|from, to| fs::rename(from, to)),
        });
        let err = auth
            .verify_token_and_enroll("tls:peer-c-write", &tok_before_write_fail, None, None)
            .expect_err("write failure must reject enrollment");
        assert!(!err.to_string().contains(&tok_before_write_fail));
        assert!(!auth.is_authorized("tls:peer-c-write"));
        assert_eq!(auth.authorized_peer_count(), 1);
        assert_eq!(auth.active_pairing_token(), None);
        assert_eq!(auth.pairing_token_status(), PairingTokenStatus::Disabled);
        assert!(auth.is_authorized_identity(&peer_a_tls, Some(&peer_a_pk)));
        assert!(auth.is_authorized_identity(&peer_a_p2p, None));

        // 3. Recover persist ops & rotate; now inject RENAME failure after real temp file write.
        let tok_before_rename_fail = auth.rotate_pairing_token().unwrap();
        auth.set_persist_ops(AuthPersistOps {
            write_tmp: Arc::new(write_private_temp_file),
            rename: Arc::new(|_tmp, _dst| Err(std::io::Error::other("injected rename failure"))),
        });
        let err = auth
            .verify_token_and_enroll("tls:peer-d-rename", &tok_before_rename_fail, None, None)
            .expect_err("rename failure must reject enrollment");
        assert!(!err.to_string().contains(&tok_before_rename_fail));
        assert!(!auth.is_authorized("tls:peer-d-rename"));
        assert_eq!(auth.authorized_peer_count(), 1);
        assert_eq!(auth.active_pairing_token(), None);
        assert_eq!(auth.pairing_token_status(), PairingTokenStatus::Disabled);

        // Verify zero leftover `.tmp` files and exact disk consistency after rename failure.
        let tmp_leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            tmp_leftovers.is_empty(),
            "failed atomic rename must clean up temp file, found: {tmp_leftovers:?}"
        );
        let reloaded2 = AuthorizedClientsStore::load_or_create(&dir).unwrap();
        assert_eq!(reloaded2.len(), 1);
        assert!(reloaded2.is_authorized_identity(&peer_a_tls, Some(&peer_a_pk)));
        assert!(reloaded2.is_authorized_identity(&peer_a_p2p, None));
        assert!(!reloaded2.is_authorized("tls:peer-d-rename"));

        // 4. Restore real persist ops -> revoke_all_peers_and_rotate clears disk & refreshes token.
        auth.set_persist_ops(AuthPersistOps::real());
        let (removed, post_revoke_tok) = auth.revoke_all_peers_and_rotate().unwrap();
        assert_eq!(removed, 1);
        assert_eq!(auth.authorized_peer_count(), 0);
        assert_eq!(
            auth.active_pairing_token().as_deref(),
            Some(post_revoke_tok.as_str())
        );
        let reloaded3 = AuthorizedClientsStore::load_or_create(&dir).unwrap();
        assert!(reloaded3.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pinned_client_session_registry_is_bounded_and_scoped_per_host_and_client() {
        install_crypto_provider();
        let mut reg = PinnedClientSessionRegistry::default();
        let id_a = ClientIdentity::generate_ephemeral().unwrap();
        let id_b = ClientIdentity::generate_ephemeral().unwrap();
        let host_0 = [0x01; 32];

        let (s_a0, _) = reg
            .get_or_try_insert(
                PinnedSessionCacheKey {
                    server_fp: host_0,
                    client_fp: id_a.fingerprint,
                },
                || build_client_crypto_inner(Some(host_0), &id_a),
            )
            .unwrap();
        let (s_a0_again, _) = reg
            .get_or_try_insert(
                PinnedSessionCacheKey {
                    server_fp: host_0,
                    client_fp: id_a.fingerprint,
                },
                || build_client_crypto_inner(Some(host_0), &id_a),
            )
            .unwrap();
        let (s_b0, _) = reg
            .get_or_try_insert(
                PinnedSessionCacheKey {
                    server_fp: host_0,
                    client_fp: id_b.fingerprint,
                },
                || build_client_crypto_inner(Some(host_0), &id_b),
            )
            .unwrap();
        assert!(
            Arc::ptr_eq(&s_a0, &s_a0_again),
            "same (host, client) pair must share one QuicClientConfig + ClientSessionMemoryCache"
        );
        assert!(
            !Arc::ptr_eq(&s_a0, &s_b0),
            "distinct client identities must never share resumption tickets"
        );

        // Insert beyond CLIENT_SESSION_CACHE_MAX_PEERS to verify strict bounded LRU eviction.
        for i in 0..(CLIENT_SESSION_CACHE_MAX_PEERS + 10) {
            let mut host = [0u8; 32];
            host[0] = (i & 0xFF) as u8;
            host[1] = ((i >> 8) & 0xFF) as u8;
            let _ = reg
                .get_or_try_insert(
                    PinnedSessionCacheKey {
                        server_fp: host,
                        client_fp: id_a.fingerprint,
                    },
                    || build_client_crypto_inner(Some(host), &id_a),
                )
                .unwrap();
        }
        assert_eq!(reg.entries.len(), CLIENT_SESSION_CACHE_MAX_PEERS);

        // Clearing a specific host removes only its entries.
        let mut target_host = [0u8; 32];
        target_host[0] = (CLIENT_SESSION_CACHE_MAX_PEERS + 9) as u8;
        reg.clear_host(target_host);
        assert_eq!(reg.entries.len(), CLIENT_SESSION_CACHE_MAX_PEERS - 1);

        reg.clear_all();
        assert!(reg.entries.is_empty());
    }
}
