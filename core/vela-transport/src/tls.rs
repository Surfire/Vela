use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, Once};

use rcgen::generate_simple_self_signed;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, SignatureScheme};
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
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&key_path)?;
            f.write_all(&id.key_der)?;
        }
        #[cfg(not(unix))]
        fs::write(&key_path, &id.key_der)?;
        Ok(id)
    }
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

pub fn build_server_config(identity: &HostIdentity) -> Result<quinn::ServerConfig, TransportError> {
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));

    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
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
        *self.observed_fp.lock().unwrap() = Some(actual);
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

pub fn build_client_config(
    pinned: Option<[u8; 32]>,
) -> Result<(quinn::ClientConfig, ObservedFingerprint), TransportError> {
    let observed = Arc::new(Mutex::new(None));
    #[allow(deprecated)]
    let supported = rustls::crypto::ring::default_provider().signature_verification_algorithms;
    let verifier = Arc::new(PinnedCertVerifier {
        expected_fp: pinned,
        observed_fp: observed.clone(),
        supported,
    });

    let mut crypto = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![b"vela/1".to_vec()];

    let quic_cfg = quinn::crypto::rustls::QuicClientConfig::try_from(crypto)
        .map_err(|e| TransportError::Tls(e.to_string()))?;
    Ok((quinn::ClientConfig::new(Arc::new(quic_cfg)), observed))
}
