//! Which servers the client trusts (network.md, section 3.1), and the
//! configuration of TLS.

use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::time_provider::TimeProvider;
use rustls::{CertificateError, ClientConfig, RootCertStore};

use crate::clock::Timestamp;
use crate::message::Message;
use crate::say;

/// The configuration of the connections to `https` servers at the moment
/// `now`: TLS 1.2 and 1.3 with the cryptography of `ring`. It trusts the
/// certificates of `ca` alone, or the roots that the runtime carries and
/// those of `store`, the certificate store of the machine.
pub(super) fn config(
    ca: Option<&str>,
    store: &[u8],
    now: Timestamp,
) -> Result<ClientConfig, rustls::Error> {
    let mut roots = RootCertStore::empty();
    match ca {
        Some(ca) => add(&mut roots, ca.as_bytes()),
        None => {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            add(&mut roots, store);
        }
    }
    // rustls marks this provider as deprecated because ring has no key
    // exchange that resists a quantum computer. The design keeps it
    // (design/runtime.md, section 6): ssh uses ring too, and the other
    // provider would add a second and larger library of C.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    Ok(
        ClientConfig::builder_with_details(Arc::new(provider), Arc::new(Now(now)))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// Adds the certificates of a PEM text. One that cannot be read is passed
/// over.
fn add(roots: &mut RootCertStore, pem: &[u8]) {
    roots.add_parsable_certificates(CertificateDer::pem_slice_iter(pem).flatten());
}

/// Whether a PEM text has a certificate that the client can trust.
pub(crate) fn usable(pem: &str) -> bool {
    let mut roots = RootCertStore::empty();
    add(&mut roots, pem.as_bytes());
    !roots.is_empty()
}

/// The time at which certificates are verified, from the clock of the run.
#[derive(Debug)]
struct Now(Timestamp);

impl TimeProvider for Now {
    fn current_time(&self) -> Option<UnixTime> {
        let secs = u64::try_from(self.0.secs).ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_secs(secs)))
    }
}

/// Why a certificate is not trusted, by the kind of the error. The texts of
/// rustls can hold the name of the server, which can be a secret.
pub(super) fn why(error: &CertificateError) -> Message {
    use CertificateError as E;
    match error {
        // A root with the same name and another key gives a bad signature.
        E::UnknownIssuer | E::BadSignature => "it leads to no certificate that is trusted".into(),
        E::NotValidForName | E::NotValidForNameContext { .. } => {
            "it is not for the name of the server".into()
        }
        E::Expired | E::ExpiredContext { .. } => "it has expired".into(),
        E::NotValidYet | E::NotValidYetContext { .. } => "it is not valid yet".into(),
        E::Revoked => "it was revoked".into(),
        E::BadEncoding => "it cannot be read".into(),
        E::InvalidPurpose | E::InvalidPurposeContext { .. } => "it is not for a server".into(),
        E::Other(other) => say!("it is not usable: {}", other.to_string()),
        _ => "it is not usable".into(),
    }
}
