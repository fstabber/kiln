//! The server's certificate: made by `init`, or one the user brings.

use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use std::path::Path;
use std::sync::{Arc, RwLock};

/// Make a self-signed certificate for `names`, which may be host names or IP addresses.
pub fn self_signed(names: &[String]) -> Result<(String, String), String> {
    let key = rcgen::KeyPair::generate().map_err(|e| format!("Could not make a key: {e}"))?;
    let mut params = rcgen::CertificateParams::new(names.to_vec())
        .map_err(|e| format!("Could not use those names in a certificate: {e}"))?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "Kiln Server");
    // Long enough not to lapse under a server nobody looks after; replace it any time.
    params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    params.not_after = rcgen::date_time_ymd(2035, 1, 1);
    let cert = params.self_signed(&key).map_err(|e| format!("Could not sign the certificate: {e}"))?;
    Ok((cert.pem(), key.serialize_pem()))
}

/// The certificate chain at `cert`, leaf first.
pub fn load_chain(cert: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let chain = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("Could not read the certificate {}: {e}", cert.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("The certificate {} is not valid PEM: {e}", cert.display()))?;
    if chain.is_empty() {
        return Err(format!("{} holds no certificate.", cert.display()));
    }
    Ok(chain)
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The certificate and key at these paths, checked to go together.
pub fn certified_key(cert: &Path, key: &Path) -> Result<Arc<CertifiedKey>, String> {
    let chain = load_chain(cert)?;
    let key = PrivateKeyDer::from_pem_file(key)
        .map_err(|e| format!("Could not read the private key {}: {e}", key.display()))?;
    CertifiedKey::from_der(chain, key, &provider())
        .map(Arc::new)
        .map_err(|e| format!("The certificate and private key do not go together: {e}"))
}

/// The certificates the server presents: one for the name a client asks for,
/// such as the Tailscale name, else the main one. Named ones may change while
/// the server runs, as when Tailscale renews its certificate.
#[derive(Debug)]
pub struct Certs {
    main: Arc<CertifiedKey>,
    /// The main certificate's fingerprint, which clients pin.
    pub fingerprint: String,
    named: RwLock<Vec<(String, Arc<CertifiedKey>)>>,
}

impl Certs {
    pub fn load(cert: &Path, key: &Path) -> Result<Arc<Self>, String> {
        let main = certified_key(cert, key)?;
        let fingerprint = fingerprint(&main.cert[0]);
        Ok(Arc::new(Self { main, fingerprint, named: RwLock::new(Vec::new()) }))
    }

    /// Present `key` to clients that ask for `name`.
    pub fn set_named(&self, name: &str, key: Arc<CertifiedKey>) {
        let mut named = self.named.write().unwrap_or_else(|e| e.into_inner());
        named.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        named.push((name.to_string(), key));
    }
}

impl ResolvesServerCert for Certs {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        if let Some(name) = hello.server_name() {
            let named = self.named.read().unwrap_or_else(|e| e.into_inner());
            if let Some((_, key)) = named.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
                return Some(key.clone());
            }
        }
        Some(self.main.clone())
    }
}

/// The TLS setup for serving with `certs`.
pub fn server_config(certs: Arc<Certs>) -> Result<Arc<rustls::ServerConfig>, String> {
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("Could not set up TLS: {e}"))?
        .with_no_client_auth()
        .with_cert_resolver(certs);
    Ok(Arc::new(config))
}

/// The SHA-256 fingerprint of the leaf certificate, as `AB:CD:…`.
pub fn fingerprint(cert: &CertificateDer<'_>) -> String {
    Sha256::digest(cert.as_ref()).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_self_signed_certificate_serves_and_has_a_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let (cert, key) = self_signed(&["localhost".into(), "127.0.0.1".into()]).unwrap();
        std::fs::write(dir.path().join("cert.pem"), cert).unwrap();
        std::fs::write(dir.path().join("key.pem"), key).unwrap();
        let certs = Certs::load(&dir.path().join("cert.pem"), &dir.path().join("key.pem")).unwrap();
        server_config(certs).unwrap();
        let chain = load_chain(&dir.path().join("cert.pem")).unwrap();
        assert_eq!(fingerprint(&chain[0]).len(), 32 * 3 - 1);
    }

    #[test]
    fn a_key_of_another_certificate_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (cert, _) = self_signed(&["localhost".into()]).unwrap();
        let (_, other_key) = self_signed(&["localhost".into()]).unwrap();
        std::fs::write(dir.path().join("cert.pem"), cert).unwrap();
        std::fs::write(dir.path().join("key.pem"), other_key).unwrap();
        let error = certified_key(&dir.path().join("cert.pem"), &dir.path().join("key.pem")).unwrap_err();
        assert!(error.contains("do not go together"), "{error}");
    }
}
