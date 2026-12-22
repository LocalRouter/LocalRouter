//! Certificate checks for remote servers.
//!
//! Servers usually present a self-signed certificate, which the user accepts
//! once by its fingerprint. From then on only that certificate is accepted.
//! Certificates of a public or locally installed authority work without that
//! step.

use std::sync::Arc;

use parking_lot::Mutex;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, Error, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};

/// SHA-256 of a DER certificate, as `AB:CD:…`.
pub fn certificate_fingerprint(der: &[u8]) -> String {
    let hash = Sha256::digest(der);
    let pairs: Vec<String> = hash.iter().map(|byte| format!("{byte:02X}")).collect();
    pairs.join(":")
}

/// A fingerprint as [`certificate_fingerprint`] writes it, from what a user
/// may have pasted; `None` when it is not one.
pub fn normalize_fingerprint(text: &str) -> Option<String> {
    let digits: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ':')
        .collect();
    let bytes = hex::decode(digits).ok().filter(|b| b.len() == 32)?;
    let pairs: Vec<String> = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    Some(pairs.join(":"))
}

/// The certificate a server presented and whether it is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presented {
    pub fingerprint: String,
    pub trusted: bool,
}

/// The certificate of the latest handshake.
pub(crate) type LastPresented = Arc<Mutex<Option<Presented>>>;

#[derive(Debug)]
pub(crate) struct PinnedVerifier {
    pinned: Option<String>,
    authorities: Option<Arc<WebPkiServerVerifier>>,
    provider: Arc<CryptoProvider>,
    pub presented: LastPresented,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let fingerprint = certificate_fingerprint(end_entity);
        let result = match (&self.pinned, &self.authorities) {
            (Some(pinned), _) if *pinned == fingerprint => Ok(ServerCertVerified::assertion()),
            // A pinned server is that server only, whoever vouches for
            // another certificate.
            (Some(_), _) | (None, None) => {
                Err(Error::InvalidCertificate(CertificateError::UnknownIssuer))
            }
            (None, Some(authorities)) => authorities.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            ),
        };
        *self.presented.lock() = Some(Presented {
            fingerprint,
            trusted: result.is_ok(),
        });
        result
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A TLS configuration that accepts `pinned` only, or without one whatever
/// the system's authorities vouch for, and where it records what it saw.
pub(crate) fn client_config(
    pinned: Option<String>,
) -> Result<(rustls::ClientConfig, LastPresented), Error> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    if pinned.is_none() {
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    }
    let authorities = if roots.is_empty() {
        None
    } else {
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .ok()
    };
    let presented = Arc::new(Mutex::new(None));
    let verifier = PinnedVerifier {
        pinned,
        authorities,
        provider: provider.clone(),
        presented: presented.clone(),
    };
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    Ok((config, presented))
}

/// Look at the certificate of the server at `url` without sending it
/// anything. `None` for a plain HTTP address.
pub async fn probe_certificate(
    url: &str,
    fingerprint: Option<&str>,
) -> Result<Option<Presented>, crate::ClientError> {
    let target = crate::Target {
        url: url.to_string(),
        token: String::new(),
        fingerprint: fingerprint.map(str::to_string),
    };
    let client = crate::Client::new(&target)?;
    let answer = client.ping().await;
    match (client.presented(), answer) {
        // Reaching the certificate is what counts here.
        (Some(presented), _) => Ok(Some(presented)),
        (None, Ok(_)) => Ok(None),
        (None, Err(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_are_read_in_the_forms_people_paste() {
        let written = certificate_fingerprint(b"certificate");
        assert_eq!(written.len(), 32 * 3 - 1);
        let plain = written.replace(':', "").to_lowercase();
        assert_eq!(normalize_fingerprint(&plain), Some(written.clone()));
        assert_eq!(
            normalize_fingerprint(&format!(" {written}\n")),
            Some(written)
        );
        assert_eq!(normalize_fingerprint("AB:CD"), None);
        assert_eq!(normalize_fingerprint("not a fingerprint"), None);
    }
}
