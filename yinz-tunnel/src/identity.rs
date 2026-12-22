//! One-time identities and the verifier that pins the peer's.

use std::{fmt, str::FromStr};

use anyhow::Context;
use rcgen::CertifiedKey;
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{verify_tls13_signature, CryptoProvider, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, PeerIncompatible,
    SignatureScheme,
};
use sha2::{Digest, Sha256};

use crate::SERVER_NAME;

/// The SHA-256 digest of a certificate's DER encoding. It is public: it identifies a certificate
/// and gives no access to its key.
///
/// Its text form is 64 hex digits, written in lowercase and read in either case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    fn of(certificate: &CertificateDer<'_>) -> Self {
        Self(Sha256::digest(certificate).into())
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FromStr for Fingerprint {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> anyhow::Result<Self> {
        decode_hex(text)
            .and_then(|bytes| bytes.try_into().ok())
            .map(Self)
            .context("A certificate fingerprint must be exactly 64 hex digits")
    }
}

/// None if `text` is anything but pairs of hex digits.
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return None;
    };
    pairs
        .iter()
        .map(|&[high, low]| Some((digit(high)? << 4 | digit(low)?) as u8))
        .collect()
}

/// A self-signed certificate and its private key, generated for one endpoint and kept only in
/// memory.
///
/// Building an endpoint consumes the identity, so read its [`fingerprint`](Self::fingerprint)
/// first. It has no `Debug`, `Display` or `Clone`, so the key cannot be logged or copied by
/// accident. [`to_secret_line`](Self::to_secret_line) is the only way to get it out.
pub struct Identity {
    pub(crate) certificate: CertificateDer<'static>,
    pub(crate) key: PrivateKeyDer<'static>,
}

impl Identity {
    pub fn generate() -> anyhow::Result<Self> {
        let CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed([SERVER_NAME.to_owned()])
                .context("Failed to generate a self-signed tunnel certificate")?;
        Ok(Self {
            certificate: cert.into(),
            key: PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        })
    }

    /// What the peer must be given to accept this identity.
    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.certificate)
    }

    /// The certificate and private key as one line of text without a line ending, for the process
    /// that builds the endpoint.
    ///
    /// The line contains the private key. Send it only through a private pipe, never in an
    /// argument, the environment or a log.
    pub fn to_secret_line(&self) -> String {
        let hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
        format!("{} {}", hex(&self.certificate), hex(self.key.secret_der()))
    }

    /// Reads what [`to_secret_line`](Self::to_secret_line) wrote. Errors do not repeat the line.
    ///
    /// This checks only the encoding. Building an endpoint fails if the two parts are not a
    /// certificate and its key.
    pub fn from_secret_line(line: &str) -> anyhow::Result<Self> {
        let (certificate, key) = line
            .split_once(' ')
            .and_then(|(certificate, key)| Some((decode_hex(certificate)?, decode_hex(key)?)))
            .filter(|(certificate, key)| !certificate.is_empty() && !key.is_empty())
            .context("A tunnel identity must be a certificate and a key in hex")?;
        Ok(Self {
            certificate: certificate.into(),
            key: PrivatePkcs8KeyDer::from(key).into(),
        })
    }
}

/// Accepts one certificate, by fingerprint, from a peer that proves it holds the private key.
///
/// The certificate's name and validity dates are ignored on purpose: the pin is the whole trust
/// decision, and the two hosts' clocks may differ. The handshake signature is always verified.
/// Without that check, anyone who has seen the certificate could impersonate its owner.
#[derive(Debug)]
pub(crate) struct PinnedPeer {
    fingerprint: Fingerprint,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PinnedPeer {
    pub(crate) fn new(fingerprint: Fingerprint, provider: &CryptoProvider) -> Self {
        Self {
            fingerprint,
            algorithms: provider.signature_verification_algorithms,
        }
    }

    fn check(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> Result<(), Error> {
        if intermediates.is_empty() && Fingerprint::of(end_entity) == self.fingerprint {
            Ok(())
        } else {
            Err(CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn check_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, certificate, signature, &self.algorithms)
    }
}

/// QUIC requires TLS 1.3, so no TLS 1.2 signature is ever acceptable.
fn refuse_tls12() -> Result<HandshakeSignatureValid, Error> {
    Err(PeerIncompatible::Tls12NotOffered.into())
}

impl ServerCertVerifier for PinnedPeer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(end_entity, intermediates)
            .map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        refuse_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

impl ClientCertVerifier for PinnedPeer {
    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(end_entity, intermediates)
            .map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        refuse_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
#[path = "unit/identity.rs"]
mod tests;
