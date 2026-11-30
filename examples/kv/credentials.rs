use rustls::pki_types::{CertificateDer, PrivateKeyDer};

pub struct Credentials {
    pub cert: CertificateDer<'static>,
    pub key: PrivateKeyDer<'static>,
}

/// ### Generating a self-signed certificate
mod generate;

/// ### Storing credentials on disk
mod store;

/// ### Loading credentials from disk
mod load;

pub use generate::NETWORK_NAME;
