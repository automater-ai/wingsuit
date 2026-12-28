//! Centralized `rustls` + `webpki-roots` + `ring` TLS client connector boundary.
//!
//! Keeps all `rustls`, `tokio-rustls`, and `webpki-roots` dependencies isolated
//! inside `automater-std`.

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use tokio::net::TcpStream as AsyncTcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

pub type SyncTlsStream = StreamOwned<ClientConnection, TcpStream>;
pub type AsyncTlsStream = TlsStream<AsyncTcpStream>;

static CLIENT_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();

pub fn client_config() -> Arc<ClientConfig> {
    CLIENT_CONFIG
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            #[allow(deprecated)]
            let cfg = ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .expect("valid TLS protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
            Arc::new(cfg)
        })
        .clone()
}

pub fn server_name(host: &str) -> io::Result<ServerName<'static>> {
    ServerName::try_from(host.to_string())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("invalid TLS host `{host}`")))
}

pub fn wrap_sync(stream: TcpStream, host: &str) -> io::Result<SyncTlsStream> {
    let sn = server_name(host)?;
    let conn = ClientConnection::new(client_config(), sn)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    Ok(StreamOwned::new(conn, stream))
}

pub fn connect_sync(host: &str, port: u16, timeout: Duration) -> io::Result<SyncTlsStream> {
    let mut last_err = None;
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(tcp) => {
                let _ = tcp.set_read_timeout(Some(timeout));
                let _ = tcp.set_write_timeout(Some(timeout));
                return wrap_sync(tcp, host);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no resolved address")))
}

pub async fn wrap_async(
    stream: AsyncTcpStream,
    host: &str,
) -> io::Result<AsyncTlsStream> {
    let sn = server_name(host)?;
    let connector = TlsConnector::from(client_config());
    connector.connect(sn, stream).await
}

pub async fn connect_async(host: &str, port: u16) -> io::Result<AsyncTlsStream> {
    let tcp = AsyncTcpStream::connect((host, port)).await?;
    wrap_async(tcp, host).await
}
