use anyhow::{Context, Result, ensure};
use axum::body::Bytes;
use base64::{Engine, engine::general_purpose::STANDARD};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{HeaderMap, Request, StatusCode, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use rustls::{
    ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

pub const MAX_RESPONSE: usize = 65_536;
pub type RequestBody = Full<Bytes>;

pub fn basic_auth(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        STANDARD.encode(format!("{username}:{password}"))
    )
}

#[derive(Debug)]
struct PeerIdentity(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for PeerIdentity {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        // The caller checks the exact certificate on this connection before writing HTTP.
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, signature, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

pub async fn connect_tls(address: SocketAddr) -> Result<(TlsStream<TcpStream>, String)> {
    static CONNECTOR: OnceLock<TlsConnector> = OnceLock::new();
    let connector = CONNECTOR.get_or_init(|| {
        let builder = ClientConfig::builder();
        let verifier = PeerIdentity(builder.crypto_provider().signature_verification_algorithms);
        let mut config = builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        config.resumption = rustls::client::Resumption::disabled();
        TlsConnector::from(Arc::new(config))
    });
    let tcp = TcpStream::connect(address).await?;
    let name = ServerName::IpAddress(address.ip().into());
    let stream = connector.connect(name, tcp).await.context("TLS 握手失败")?;
    let certificate = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .context("连接未返回服务端证书")?;
    let fingerprint = hex::encode(Sha256::digest(certificate.as_ref()));
    Ok((stream, fingerprint))
}

pub fn request(address: impl Into<SocketAddr>, path: &str) -> hyper::http::request::Builder {
    Request::builder()
        .uri(path)
        .header(header::HOST, address.into().to_string())
        .header(header::CONNECTION, "close")
}

pub async fn exchange(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    request: Request<RequestBody>,
    budget: Duration,
    limit: usize,
) -> Result<(StatusCode, Bytes)> {
    let (status, _, body) = exchange_with_headers(stream, request, budget, limit).await?;
    Ok((status, body))
}

pub async fn exchange_with_headers(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    request: Request<RequestBody>,
    budget: Duration,
    limit: usize,
) -> Result<(StatusCode, HeaderMap, Bytes)> {
    let response = timeout(budget, async {
        let (mut sender, driver) = http1::handshake(TokioIo::new(stream)).await?;
        let mut task = JoinSet::new();
        task.spawn(driver);
        let response = sender.send_request(request).await?;
        let (parts, body) = response.into_parts();
        let body = Limited::new(body, limit)
            .collect()
            .await
            .map_err(|error| anyhow::anyhow!("HTTP 响应读取失败: {error}"))?
            .to_bytes();
        ensure!(parts.status.as_u16() >= 200, "收到了无效的 HTTP 响应");
        Ok::<_, anyhow::Error>((parts.status, parts.headers, body))
    })
    .await??;
    Ok(response)
}
