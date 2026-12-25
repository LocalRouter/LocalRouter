//! The control API's own certificate.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use lr_config::GatewayTlsConfig;
use lr_control::certificate_fingerprint;
use rcgen::{
    date_time_ymd, CertificateParams, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{pem::PemObject, CertificateDer};

use super::listener::Encryption;

const DIR: &str = "control-tls";

pub(super) struct Certificate {
    pub config: Arc<rustls::ServerConfig>,
    pub fingerprint: String,
}

pub(super) fn load(config_dir: &Path, encryption: &Encryption) -> Result<Option<Certificate>> {
    match encryption {
        Encryption::Off => Ok(None),
        Encryption::Own => load_or_create(config_dir).map(Some),
        Encryption::Gateway(tls) => with_fingerprint(tls).map(Some),
    }
}

/// The certificate in `config_dir`, made on first use. It stays the same from
/// then on: UIs recognize the server by it.
fn load_or_create(config_dir: &Path) -> Result<Certificate> {
    let dir = config_dir.join(DIR);
    let certificate_path = dir.join("certificate.pem");
    let private_key_path = dir.join("key.pem");
    if !certificate_path.exists() || !private_key_path.exists() {
        std::fs::create_dir_all(&dir).context("Create the control certificate folder")?;
        create(&certificate_path, &private_key_path).context("Create the control certificate")?;
    }
    with_fingerprint(&GatewayTlsConfig::Pem {
        certificate_path,
        private_key_path,
        hostname: None,
        trust_certificate_path: None,
        allow_remote_http: false,
    })
}

fn with_fingerprint(tls: &GatewayTlsConfig) -> Result<Certificate> {
    let GatewayTlsConfig::Pem {
        certificate_path, ..
    } = tls
    else {
        anyhow::bail!("There is no certificate");
    };
    let der = CertificateDer::from_pem_file(certificate_path)
        .map_err(|e| anyhow::anyhow!("Read {}: {e}", certificate_path.display()))?;
    let config = lr_server::load_gateway_tls(tls)?.context("HTTPS is configured")?;
    Ok(Certificate {
        config,
        fingerprint: certificate_fingerprint(&der),
    })
}

fn create(certificate_path: &Path, private_key_path: &Path) -> Result<()> {
    let mut names = vec!["localhost".to_string(), "127.0.0.1".into(), "::1".into()];
    let host = super::host_name();
    if host.is_ascii() && !host.contains(char::is_whitespace) {
        names.push(host);
    }
    let mut params = CertificateParams::new(names)?;
    params
        .distinguished_name
        .push(DnType::CommonName, "LocalRouter remote control");
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    // Trust comes from the fingerprint, so expiry would only break it.
    params.not_before = date_time_ymd(2025, 1, 1);
    params.not_after = date_time_ymd(2125, 1, 1);
    let key = KeyPair::generate()?;
    let certificate = params.self_signed(&key)?;

    let _ = std::fs::remove_file(private_key_path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let pem = zeroize::Zeroizing::new(key.serialize_pem());
    options.open(private_key_path)?.write_all(pem.as_bytes())?;
    std::fs::write(certificate_path, certificate.pem())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_certificate_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create(dir.path()).unwrap();
        let again = load_or_create(dir.path()).unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);
        std::fs::remove_file(dir.path().join(DIR).join("key.pem")).unwrap();
        let new = load_or_create(dir.path()).unwrap();
        assert_ne!(first.fingerprint, new.fingerprint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let key = std::fs::metadata(dir.path().join(DIR).join("key.pem")).unwrap();
            assert_eq!(key.permissions().mode() & 0o777, 0o600);
        }
    }
}
