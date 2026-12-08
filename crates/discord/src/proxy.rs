//! Drover-style proxy: send RustCord's connections to Discord (REST API, the
//! gateway, pictures and media) through an HTTP or SOCKS5 proxy, for example
//! the local proxy of a VPN/proxy app. Voice audio stays on direct UDP, with
//! the junk-packet trick in the voice crate, as Discord Drover does.
//!
//! Set once at start-up with [`init`]; changing it takes a restart.

use std::io;
use std::sync::OnceLock;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proxy {
    pub socks: bool,
    pub host: String,
    pub port: u16,
}

impl Proxy {
    /// The proxy as a URL: `socks5h://host:port` or `http://host:port`.
    pub fn url(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("{}://{}:{}", if self.socks { "socks5h" } else { "http" }, host, self.port)
    }
}

static PROXY: OnceLock<Option<Proxy>> = OnceLock::new();

/// "socks5://127.0.0.1:10808", "socks5h://…", "http://127.0.0.1:8080" or
/// "127.0.0.1:8080" (HTTP). None for an empty or invalid address.
pub fn parse(url: &str) -> Option<Proxy> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let (socks, rest) = if lower.starts_with("socks5h://") {
        (true, &url[10..])
    } else if lower.starts_with("socks5://") {
        (true, &url[9..])
    } else if lower.starts_with("http://") {
        (false, &url[7..])
    } else if lower.starts_with("https://") {
        (false, &url[8..])
    } else if url.contains("://") {
        return None;
    } else {
        (false, url)
    };
    let rest = rest.trim_end_matches('/');
    let (host, port) = rest.rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    let host = host.trim_matches(['[', ']']);
    (!host.is_empty() && !host.contains(['/', '@', ' '])).then(|| Proxy { socks, host: host.to_string(), port })
}

/// Call once at start-up with the saved setting (None or "" for direct).
pub fn init(url: Option<&str>) {
    let p = url.and_then(parse);
    if let Some(p) = &p {
        log::info!("proxy: sending Discord traffic through {} proxy {}:{}", if p.socks { "SOCKS5" } else { "HTTP" }, p.host, p.port);
    }
    let _ = PROXY.set(p);
}

/// The proxy in use, if any.
pub fn get() -> Option<&'static Proxy> {
    PROXY.get().and_then(|p| p.as_ref())
}

/// An HTTP client builder that goes through the proxy when one is set.
pub fn apply(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    match get().and_then(|p| reqwest::Proxy::all(p.url()).ok()) {
        Some(px) => builder.proxy(px),
        None => builder,
    }
}

/// A TCP connection to `host:port`, tunnelled through the proxy if one is set.
pub async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    let Some(p) = get() else { return TcpStream::connect((host, port)).await };
    tunnel(p, host, port).await
}

/// A TCP connection to `host:port` through `proxy`.
pub async fn tunnel(proxy: &Proxy, host: &str, port: u16) -> io::Result<TcpStream> {
    let work = async {
        let mut s = TcpStream::connect((proxy.host.as_str(), proxy.port)).await?;
        let _ = s.set_nodelay(true);
        if proxy.socks {
            socks5(&mut s, host, port).await?;
        } else {
            http_connect(&mut s, host, port).await?;
        }
        Ok(s)
    };
    match tokio::time::timeout(Duration::from_secs(15), work).await {
        Ok(r) => r,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "the proxy didn't answer")),
    }
}

fn bad(msg: String) -> io::Error {
    io::Error::other(msg)
}

async fn http_connect(s: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
    s.write_all(format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n").as_bytes()).await?;
    let mut reply = Vec::new();
    let mut byte = [0u8; 1];
    while !reply.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte).await? == 0 || reply.len() > 8192 {
            return Err(bad("the proxy closed the connection".into()));
        }
        reply.push(byte[0]);
    }
    let status = String::from_utf8_lossy(&reply);
    if status.split_whitespace().nth(1) == Some("200") {
        Ok(())
    } else {
        Err(bad(format!("the proxy refused: {}", status.lines().next().unwrap_or(""))))
    }
}

async fn socks5(s: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
    if host.len() > 255 {
        return Err(bad("host name too long".into()));
    }
    s.write_all(&[5, 1, 0]).await?; // version 5, one method: no authentication
    let mut r = [0u8; 2];
    s.read_exact(&mut r).await?;
    if r != [5, 0] {
        return Err(bad("the SOCKS5 proxy needs a login, which isn't supported".into()));
    }
    let mut req = vec![5, 1, 0, 3, host.len() as u8];
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await?;
    if head[1] != 0 {
        return Err(bad(format!("the SOCKS5 proxy refused the connection (code {})", head[1])));
    }
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len).await?;
            len[0] as usize
        }
        _ => return Err(bad("bad SOCKS5 reply".into())),
    };
    let mut rest = vec![0u8; skip + 2];
    s.read_exact(&mut rest).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_addresses() {
        assert_eq!(parse("socks5://127.0.0.1:10808"), Some(Proxy { socks: true, host: "127.0.0.1".into(), port: 10808 }));
        assert_eq!(parse("SOCKS5H://localhost:1080/"), Some(Proxy { socks: true, host: "localhost".into(), port: 1080 }));
        assert_eq!(parse("http://127.0.0.1:8080"), Some(Proxy { socks: false, host: "127.0.0.1".into(), port: 8080 }));
        assert_eq!(parse("127.0.0.1:8080"), Some(Proxy { socks: false, host: "127.0.0.1".into(), port: 8080 }));
        assert_eq!(parse("[::1]:9050").map(|p| p.url()), Some("http://[::1]:9050".into()));
        assert_eq!(parse(""), None);
        assert_eq!(parse("127.0.0.1"), None);
        assert_eq!(parse("ftp://127.0.0.1:21"), None);
        assert_eq!(parse("127.0.0.1:0"), None);
    }

    /// A one-connection proxy on loopback that answers the handshake, then
    /// echoes what it gets, so the tunnel's own bytes come back.
    async fn fake_proxy(socks: bool) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            if socks {
                let mut hello = [0u8; 3];
                s.read_exact(&mut hello).await.unwrap();
                s.write_all(&[5, 0]).await.unwrap();
                let mut head = [0u8; 5];
                s.read_exact(&mut head).await.unwrap();
                let mut rest = vec![0u8; head[4] as usize + 2];
                s.read_exact(&mut rest).await.unwrap();
                assert_eq!(&rest[..head[4] as usize], b"gateway.discord.gg");
                s.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
            } else {
                let mut got = Vec::new();
                let mut b = [0u8; 1];
                while !got.ends_with(b"\r\n\r\n") {
                    s.read_exact(&mut b).await.unwrap();
                    got.push(b[0]);
                }
                assert!(got.starts_with(b"CONNECT gateway.discord.gg:443 HTTP/1.1"));
                s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
            }
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.unwrap();
            s.write_all(&buf).await.unwrap();
        });
        port
    }

    #[tokio::test]
    async fn tunnels_through_http_and_socks5() {
        for socks in [false, true] {
            let port = fake_proxy(socks).await;
            let proxy = Proxy { socks, host: "127.0.0.1".into(), port };
            let mut s = tunnel(&proxy, "gateway.discord.gg", 443).await.unwrap();
            s.write_all(b"ping").await.unwrap();
            let mut back = [0u8; 4];
            s.read_exact(&mut back).await.unwrap();
            assert_eq!(&back, b"ping");
        }
    }
}
