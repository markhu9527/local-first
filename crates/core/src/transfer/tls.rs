use super::{ConnectError, Connection};
use crate::identity::{DeviceIdentity, device_id_from_spki};
use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{self, CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{
    AlertDescription, CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName,
    Error, PeerIncompatible, PeerMisbehaved, ServerConfig, SignatureScheme,
};
use std::{io, net::Ipv4Addr, sync::Arc};
use tokio::net::TcpStream;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

#[cfg(test)]
mod tests;

const ALPN: &[u8] = b"local-first/1";

pub(super) struct Tls {
    provider: Arc<CryptoProvider>,
    cert: Arc<SingleCertAndKey>,
    server: Arc<ServerConfig>,
}

impl Tls {
    pub(super) fn new(identity: &DeviceIdentity) -> io::Result<Self> {
        let provider = Arc::new(crypto::aws_lc_rs::default_provider());
        let der = PrivatePkcs8KeyDer::from(identity.pkcs8_der());
        let pair =
            KeyPair::from_pkcs8_der_and_sign_algo(&der, &PKCS_ED25519).map_err(io::Error::other)?;
        let leaf = CertificateParams::default()
            .self_signed(&pair)
            .map_err(io::Error::other)?;
        let key = CertifiedKey::from_der(vec![leaf.into()], der.clone_key().into(), &provider)
            .map_err(io::Error::other)?;
        let cert = Arc::new(SingleCertAndKey::from(key));

        let mut server = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .with_client_cert_verifier(Arc::new(VerifyClient {
                algorithms: provider.signature_verification_algorithms,
            }))
            .with_cert_resolver(cert.clone());
        server.alpn_protocols = vec![ALPN.to_vec()];
        server.send_tls13_tickets = 0;
        Ok(Self {
            provider,
            cert,
            server: Arc::new(server),
        })
    }

    fn client_config(&self, target_id: &str) -> io::Result<ClientConfig> {
        let mut client = ClientConfig::builder_with_provider(self.provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(io::Error::other)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(VerifyServer {
                target_id: target_id.to_owned(),
                algorithms: self.provider.signature_verification_algorithms,
            }))
            .with_client_cert_resolver(self.cert.clone());
        client.alpn_protocols = vec![ALPN.to_vec()];
        client.resumption = Resumption::disabled();
        client.enable_early_data = false;
        Ok(client)
    }

    pub(super) async fn connect(
        &self,
        tcp: TcpStream,
        ip: Ipv4Addr,
        target_id: &str,
    ) -> Result<Connection, ConnectError> {
        let config = self
            .client_config(target_id)
            .map_err(ConnectError::Handshake)?;
        let connector = TlsConnector::from(Arc::new(config));
        finish(
            connector
                .connect(ServerName::from(ip), tcp)
                .await
                .map(Into::into),
        )
    }

    pub(super) async fn accept(&self, tcp: TcpStream) -> Result<Connection, ConnectError> {
        let acceptor = TlsAcceptor::from(self.server.clone());
        finish(acceptor.accept(tcp).await.map(Into::into))
    }
}

fn finish(result: io::Result<TlsStream<TcpStream>>) -> Result<Connection, ConnectError> {
    let stream = result.map_err(handshake_error)?;
    let state = stream.get_ref().1;
    // 对端省略 ALPN 时 TLS 握手可能成功，仍然不能交付应用层。
    if state.alpn_protocol() != Some(ALPN) {
        return Err(ConnectError::IncompatibleVersion);
    }
    let peer_id = state
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or(Error::NoCertificatesPresented)
        .and_then(peer_id)
        .map_err(|e| ConnectError::Handshake(io::Error::other(e)))?;
    Ok(Connection { peer_id, stream })
}

fn handshake_error(err: io::Error) -> ConnectError {
    match err.get_ref().and_then(|e| e.downcast_ref::<Error>()) {
        Some(Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)) => {
            ConnectError::IdentityMismatch
        }
        Some(
            Error::NoApplicationProtocol
            | Error::AlertReceived(
                AlertDescription::NoApplicationProtocol | AlertDescription::ProtocolVersion,
            )
            | Error::PeerIncompatible(
                PeerIncompatible::Tls12NotOfferedOrEnabled
                | PeerIncompatible::SupportedVersionsExtensionRequired,
            ),
        ) => ConnectError::IncompatibleVersion,
        _ => ConnectError::Handshake(err),
    }
}

fn peer_id(cert: &CertificateDer<'_>) -> Result<String, Error> {
    let spki = ParsedCertificate::try_from(cert)?.subject_public_key_info();
    Ok(device_id_from_spki(spki.as_ref()))
}

// 离线设备以公钥识别对端。证书用于携带公钥，私钥持有证明由 CertificateVerify 校验。
#[derive(Debug)]
struct VerifyServer {
    target_id: String,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for VerifyServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if peer_id(end_entity)? != self.target_id {
            return Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(PeerIncompatible::Tls12NotOfferedOrEnabled.into())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_ed25519(message, cert, signature, &self.algorithms)
    }
}

#[derive(Debug)]
struct VerifyClient {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for VerifyClient {
    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        ParsedCertificate::try_from(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(PeerIncompatible::Tls12NotOfferedOrEnabled.into())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_ed25519(message, cert, signature, &self.algorithms)
    }
}

fn verify_ed25519(
    message: &[u8],
    cert: &CertificateDer<'_>,
    signature: &DigitallySignedStruct,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<HandshakeSignatureValid, Error> {
    if signature.scheme != SignatureScheme::ED25519 {
        return Err(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
    }
    crypto::verify_tls13_signature(message, cert, signature, algorithms)
}
