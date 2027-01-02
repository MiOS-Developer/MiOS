// AI-hint: TLS acceptor of the RDP server: rustls with AEAD suites only, TLS 1.2/1.3, on the certificate that xrdp presents too.
//! TLS acceptor (rustls, AEAD suites only, TLS 1.2/1.3 per [remote.rdp].tls_protocols) for the
//! existing certificate under [remote.rdp].cert_dir: the same one xrdp presents, so the clients'
//! trust decisions carry over. No key log, no client certificates.
#![forbid(unsafe_code)]

use std::sync::{Arc, PoisonError, RwLock};

use anyhow::{Context as _, Result, anyhow, bail};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::sign::CertifiedKey;

pub fn versions(spec: &str) -> Result<Vec<&'static rustls::SupportedProtocolVersion>> {
    let mut v = Vec::new();
    for p in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match p {
            "TLSv1.2" => v.push(&rustls::version::TLS12),
            "TLSv1.3" => v.push(&rustls::version::TLS13),
            other => bail!("unsupported TLS protocol {other:?} (TLSv1.2, TLSv1.3)"),
        }
    }
    if v.is_empty() {
        bail!("no TLS protocol enabled");
    }
    Ok(v)
}

/// The certificate every new handshake presents. `replace` swaps it without a restart, so a renewed
/// certificate reaches the next connection and a running session keeps its own.
pub struct LiveCert(RwLock<(Arc<CertifiedKey>, String)>);

impl std::fmt::Debug for LiveCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LiveCert({})", self.fingerprint())
    }
}

impl rustls::server::ResolvesServerCert for LiveCert {
    fn resolve(&self, _hello: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner).0))
    }
}

impl LiveCert {
    pub fn fingerprint(&self) -> String {
        self.0.read().unwrap_or_else(PoisonError::into_inner).1.clone()
    }

    /// Ok(true) when another certificate was installed; a pair that does not load or match changes nothing.
    pub fn replace(&self, cert_pem: &[u8], key_pem: &[u8]) -> Result<bool> {
        let next = certified(cert_pem, key_pem)?;
        let mut current = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if current.1 == next.1 {
            return Ok(false);
        }
        *current = next;
        Ok(true)
    }
}

fn certified(cert_pem: &[u8], key_pem: &[u8]) -> Result<(Arc<CertifiedKey>, String)> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<Result<_, _>>()
        .map_err(|e| anyhow!("certificate PEM: {e:?}"))?;
    if certs.is_empty() {
        bail!("no certificate in PEM");
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|e| anyhow!("key PEM: {e:?}"))?;
    let fp = sha256_hex(certs[0].as_ref());
    let provider = rustls::crypto::CryptoProvider::get_default().cloned().context("no TLS crypto provider")?;
    let pair = CertifiedKey::from_der(certs, key, &provider).context("certificate/key pair")?;
    Ok((Arc::new(pair), fp))
}

pub fn acceptor(cert_pem: &[u8], key_pem: &[u8], protocols: &str) -> Result<(TlsAcceptor, Arc<LiveCert>)> {
    let builder = rustls::ServerConfig::builder_with_protocol_versions(&versions(protocols)?);
    let live = Arc::new(LiveCert(RwLock::new(certified(cert_pem, key_pem)?)));
    let cfg = builder.with_no_client_auth().with_cert_resolver(Arc::clone(&live) as Arc<dyn rustls::server::ResolvesServerCert>);
    Ok((TlsAcceptor::from(Arc::new(cfg)), live))
}

/// SHA-256 of the DER certificate (fingerprint for logs and test A3).
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(dir: &std::path::Path, name: &str) -> (Vec<u8>, Vec<u8>) {
        let (cert, key) = (dir.join(format!("{name}.crt")), dir.join(format!("{name}.key")));
        let made = std::process::Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", "2", "-subj"])
            .arg(format!("/CN={name}"))
            .arg("-keyout").arg(&key).arg("-out").arg(&cert)
            .output().expect("openssl");
        assert!(made.status.success());
        (std::fs::read(cert).unwrap(), std::fs::read(key).unwrap())
    }

    #[test]
    fn a_renewed_certificate_replaces_the_current_one_and_a_mismatched_pair_does_not() {
        let dir = std::env::temp_dir().join(format!("mios-rdp-tls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old_cert, old_key) = pair(&dir, "old");
        let (new_cert, new_key) = pair(&dir, "new");
        std::fs::remove_dir_all(&dir).unwrap();
        let (_, live) = acceptor(&old_cert, &old_key, "TLSv1.3").unwrap();
        let first = live.fingerprint();
        assert!(!live.replace(&old_cert, &old_key).unwrap());
        assert!(live.replace(&new_cert, &old_key).is_err());
        assert!(live.replace(b"", b"").is_err());
        assert_eq!(live.fingerprint(), first);
        assert!(live.replace(&new_cert, &new_key).unwrap());
        assert_ne!(live.fingerprint(), first);
    }
}
