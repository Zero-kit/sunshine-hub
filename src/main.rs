mod access;
mod api;
mod automatic_mouse;
mod config;
mod discovery;
mod management;
mod pairing;
mod stream_pages;
mod web_stream;
mod wire;

use anyhow::{Context, Result, bail, ensure};
use axum::{Router, body::Body};
use config::{Settings, TlsFiles};
use http_body_util::Full;
use hyper::{Request, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    env,
    fs::File,
    io::BufReader,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Sunshine Hub：{error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let mut config = env::var_os("HUB_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| "hub.json".into());
    let mut health = false;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") => config = args.next().context("--config 需要文件路径")?.into(),
            Some("--healthcheck") => health = true,
            Some("-h" | "--help") => {
                println!("Sunshine Hub\n用法: moonlight-hub [--config FILE] [--healthcheck]");
                return Ok(());
            }
            _ => bail!("未知选项，请使用 --help 查看用法"),
        }
    }
    let settings = Settings::load(config)?;
    if health {
        return healthcheck(&settings).await;
    }
    let tls = settings.tls_files().map(tls_acceptor).transpose()?;
    let address = SocketAddr::new(settings.config.bind, settings.config.port);
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("无法监听 {address}"))?;
    let (_gateway, gateway_config) = match web_stream::ManagedGateway::start(&settings) {
        Ok(Some((gateway, config))) => (Some(gateway), Some(config)),
        Ok(None) => (None, None),
        Err(error) => {
            eprintln!("无法启动内置网页串流网关：{error:#}");
            (None, None)
        }
    };
    let app = api::App::router(settings, tls.is_some(), gateway_config)?;
    eprintln!(
        "Hub 正在监听 {}://{address}",
        if tls.is_some() { "https" } else { "http" }
    );

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            result = listener.accept() => result?,
            _ = &mut shutdown => break,
        };
        let app = app.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            if let Some(tls) = tls {
                if let Ok(Ok(stream)) = timeout(Duration::from_secs(8), tls.accept(stream)).await {
                    serve(stream, peer, app).await;
                }
            } else {
                serve(stream, peer, app).await;
            }
        });
    }
    Ok(())
}

async fn serve(
    stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    peer: SocketAddr,
    app: Router,
) {
    let service = service_fn(move |request: Request<Incoming>| {
        let mut request = request.map(Body::new);
        request.extensions_mut().insert(peer);
        tower_service::Service::call(&mut app.clone(), request)
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(8))
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}

fn tls_acceptor(files: TlsFiles) -> Result<TlsAcceptor> {
    let open = |path: &std::path::Path| {
        File::open(path)
            .map(BufReader::new)
            .with_context(|| format!("无法读取 {}", path.display()))
    };
    let certificates =
        rustls_pemfile::certs(&mut open(&files.cert)?).collect::<Result<Vec<_>, _>>()?;
    let key =
        rustls_pemfile::private_key(&mut open(&files.key)?)?.context("Hub TLS 文件没有私钥")?;
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, key)?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

async fn healthcheck(settings: &Settings) -> Result<()> {
    let bind = settings.config.bind;
    let ip = match bind {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => bind,
    };
    let address = SocketAddr::new(ip, settings.config.port);
    let request = wire::request(address, "/healthz").body(Full::default())?;
    let budget = Duration::from_secs(3);
    let (status, body) = timeout(budget, async {
        if settings.config.tls.is_some() {
            let (stream, _) = wire::connect_tls(address).await?;
            wire::exchange(stream, request, budget, 4096).await
        } else {
            wire::exchange(TcpStream::connect(address).await?, request, budget, 4096).await
        }
    })
    .await??;
    ensure!(
        status == 200
            && serde_json::from_slice::<serde_json::Value>(&body)?
                == serde_json::json!({"status": "ok"}),
        "健康检查响应无效"
    );
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
