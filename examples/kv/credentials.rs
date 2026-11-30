use rustls::pki_types::{CertificateDer, PrivateKeyDer};

pub struct Credentials {
    pub cert: CertificateDer<'static>,
    pub key: PrivateKeyDer<'static>,
}

use anyhow::Result;
use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;

/// ### Generating a self-signed certificate
pub const NETWORK_NAME: &str = "kv.example.rumors.invalid";

impl Credentials {
    pub fn generate() -> Result<Self> {
        let mut params = CertificateParams::new([NETWORK_NAME.to_owned()])?;
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];

        let key = KeyPair::generate()?;
        let cert = params.self_signed(&key)?;

        Ok(Self {
            cert: cert.der().clone(),
            key: PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        })
    }
}

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::Context;
use pem::Pem;
use tempfile::NamedTempFile;
use tracing::info;

/// ### Storing credentials on disk
const CREDENTIALS_FILE: &str = "credentials.pem";

impl Credentials {
    pub fn store(&self, dir: &Path) -> Result<()> {
        let pem = pem::encode_many(&[
            Pem::new("CERTIFICATE", self.cert.to_vec()),
            Pem::new("PRIVATE KEY", self.key.secret_der()),
        ]);

        fs::create_dir_all(dir)?;
        let mut file = NamedTempFile::new_in(dir)?;
        file.write_all(pem.as_bytes())?;

        let path = dir.join(CREDENTIALS_FILE);
        match file.persist_noclobber(&path) {
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {}
            Ok(_) => info!(path = %path.display(), "created"),
            Err(error) => {
                return Err(error.error).with_context(|| format!("creating {}", path.display()));
            }
        }
        Ok(())
    }
}

use rustls::pki_types::pem::PemObject;

/// ### Loading credentials from disk
impl Credentials {
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        fn read_pem<T: PemObject>(path: &Path) -> Result<T> {
            T::from_pem_file(path).with_context(|| format!("reading {}", path.display()))
        }

        let path = dir.join(CREDENTIALS_FILE);
        if !path.exists() {
            Self::generate()?.store(dir)?;
        }

        Ok(Self {
            cert: read_pem(&path)?,
            key: read_pem(&path)?,
        })
    }
}
