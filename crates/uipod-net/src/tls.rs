//! Custom `rustls` (`ring` crypto provider + `webpki-roots`) transport connector for `ureq`.
//!
//! Provides two TLS configurations without pulling `aws-lc-rs`:
//! 1. **Strict (`allow_self_signed = false`):** Standard `webpki-roots` Mozilla CA verification
//!    plus SAN hostname/IP verification.
//! 2. **Self-Signed / LAN (`allow_self_signed = true`):** Custom `ServerCertVerifier` that
//!    verifies TLS 1.2 / 1.3 handshake signatures via `ring` while accepting self-signed
//!    homelab certificates and raw LAN IP (`https://192.168.x.x`) endpoints.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme, StreamOwned};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport,
    TransportAdapter,
};

/// Custom `ServerCertVerifier` for user-opted-in `allow_self_signed = true` LAN / homelab servers.
///
/// Cryptographic TLS handshake signatures (`verify_tls12_signature` / `verify_tls13_signature`)
/// are still verified using `ring`, while self-signed certificates and raw IP literals succeed.
#[derive(Debug)]
pub struct AllowSelfSignedVerifier {
    provider: Arc<CryptoProvider>,
}

impl AllowSelfSignedVerifier {
    pub fn new(provider: Arc<CryptoProvider>) -> Self {
        Self { provider }
    }
}

impl ServerCertVerifier for AllowSelfSignedVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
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
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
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

pub fn build_strict_client_config() -> Arc<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut root_store = RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.2 and 1.3")
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Arc::new(cfg)
}

pub fn build_self_signed_client_config() -> Arc<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(AllowSelfSignedVerifier::new(Arc::clone(&provider)));

    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.2 and 1.3")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Arc::new(cfg)
}

#[derive(Clone)]
pub struct UipodTlsConnector {
    client_config: Arc<ClientConfig>,
}

impl fmt::Debug for UipodTlsConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UipodTlsConnector").finish()
    }
}

impl UipodTlsConnector {
    pub fn new(allow_self_signed: bool) -> Self {
        let client_config = if allow_self_signed {
            build_self_signed_client_config()
        } else {
            build_strict_client_config()
        };
        Self { client_config }
    }
}

impl<In: Transport> Connector<In> for UipodTlsConnector {
    type Out = Either<In, UipodTlsTransport<In>>;

    fn connect(
        &self,
        details: &ConnectionDetails<'_>,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Ok(None);
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }

        let host_raw = details
            .uri
            .host()
            .ok_or_else(|| ureq::Error::Tls("Missing TLS host"))?;
        // Strip IPv6 brackets if present (`[::1]` -> `::1`)
        let host_clean = host_raw
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host_raw);

        let server_name: ServerName<'static> = ServerName::try_from(host_clean.to_owned())
            .map_err(|_| ureq::Error::Tls("Invalid TLS ServerName"))?;

        let conn = ClientConnection::new(Arc::clone(&self.client_config), server_name)
            .map_err(|_| ureq::Error::Tls("Failed to initialize rustls ClientConnection"))?;

        let mut adapter = TransportAdapter::new(transport, Arc::clone(&details.current_time));
        adapter.set_timeout(details.timeout);

        let mut stream = StreamOwned::new(conn, adapter);
        // Complete the TLS handshake within the connect timeout so certificate errors surface immediately
        while stream.conn.is_handshaking() {
            match stream.conn.complete_io(&mut stream.sock) {
                Ok(_) => {}
                Err(e) => return Err(map_io_or_tls_err(e)),
            }
        }

        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );

        Ok(Some(Either::B(UipodTlsTransport { buffers, stream })))
    }
}

pub struct UipodTlsTransport<T: Transport> {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter<T>>,
}

impl<T: Transport> fmt::Debug for UipodTlsTransport<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UipodTlsTransport").finish()
    }
}

fn map_io_or_tls_err(err: std::io::Error) -> ureq::Error {
    if matches!(err.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) {
        return ureq::Error::Timeout(ureq::Timeout::Global);
    }
    if let Some(inner) = err.get_ref() {
        if inner.is::<TlsError>() {
            return ureq::Error::Tls("TLS certificate or handshake verification failed");
        }
    }
    let msg = err.to_string();
    if msg.contains("InvalidCertificate")
        || msg.contains("UnknownIssuer")
        || msg.contains("NotValidForName")
        || msg.contains("certificate")
        || msg.contains("AlertReceived")
        || msg.contains(" HandshakeFailure")
    {
        return ureq::Error::Tls("TLS certificate or handshake verification failed");
    }
    ureq::Error::Io(err)
}

impl<T: Transport> Transport for UipodTlsTransport<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.sock.set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream
            .write_all(output)
            .map_err(map_io_or_tls_err)?;
        self.stream.flush().map_err(map_io_or_tls_err)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.sock.set_timeout(timeout);
        let buf = self.buffers.input_append_buf();
        if buf.is_empty() {
            return Ok(false);
        }
        let n = match self.stream.read(buf) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::UnexpectedEof && self.buffers.can_use_input() => 0,
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
                // Peers occasionally close TCP without TLS close_notify after sending full HTTP body
                0
            }
            Err(e) => return Err(map_io_or_tls_err(e)),
        };
        self.buffers.input_appended(n);
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.sock.get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}
