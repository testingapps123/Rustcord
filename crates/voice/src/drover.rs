//! Drover-style networking for voice, as RustCord's Drover settings set it:
//!
//! - the voice and Go Live WebSockets can go through an HTTP or SOCKS5 proxy
//!   (the local proxy of a VPN/proxy app), like the rest of RustCord's
//!   Discord traffic;
//! - voice audio stays on direct UDP, and a small random "junk" packet is sent
//!   to the voice server before IP discovery, so the start of the flow doesn't
//!   look like Discord voice to networks that block it by that pattern.

use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

#[derive(Clone, Debug)]
struct Proxy {
    socks: bool,
    host: String,
    port: u16,
}

static PROXY: OnceLock<Proxy> = OnceLock::new();
static UDP_JUNK: AtomicBool = AtomicBool::new(true);

/// Open voice WebSockets through this proxy (SOCKS5 when `socks`, else HTTP
/// CONNECT). Set once at start-up.
pub fn set_proxy(socks: bool, host: String, port: u16) {
    let _ = PROXY.set(Proxy { socks, host, port });
}

/// Send a junk UDP packet before voice IP discovery (on by default).
pub fn set_udp_junk(on: bool) {
    UDP_JUNK.store(on, Ordering::Relaxed);
}

pub(crate) fn proxied() -> bool {
    PROXY.get().is_some()
}

/// The Drover UDP trick: 1–8 random bytes to the voice server, ahead of the
/// discovery request. The server ignores it.
pub(crate) async fn send_junk(socket: &UdpSocket) {
    // Voice servers are public addresses; a loopback peer is the test server.
    if !UDP_JUNK.load(Ordering::Relaxed) || socket.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
        return;
    }
    let mut junk = [0u8; 9];
    if getrandom::fill(&mut junk).is_ok() {
        let len = 1 + (junk[8] as usize % 8);
        let _ = socket.send(&junk[..len]).await;
    }
}

/// A TCP connection to `host:port` through the proxy (None when none is set).
pub(crate) async fn connect(host: &str, port: u16) -> Option<io::Result<TcpStream>> {
    let p = PROXY.get()?;
    let work = async {
        let mut s = TcpStream::connect((p.host.as_str(), p.port)).await?;
        let _ = s.set_nodelay(true);
        if p.socks {
            socks5(&mut s, host, port).await?;
        } else {
            http_connect(&mut s, host, port).await?;
        }
        Ok(s)
    };
    Some(match tokio::time::timeout(Duration::from_secs(15), work).await {
        Ok(r) => r,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "the proxy didn't answer")),
    })
}

async fn http_connect(s: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
    s.write_all(format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n").as_bytes()).await?;
    let mut reply = Vec::new();
    let mut byte = [0u8; 1];
    while !reply.ends_with(b"\r\n\r\n") {
        if s.read(&mut byte).await? == 0 || reply.len() > 8192 {
            return Err(io::Error::other("the proxy closed the connection"));
        }
        reply.push(byte[0]);
    }
    let status = String::from_utf8_lossy(&reply);
    if status.split_whitespace().nth(1) == Some("200") {
        Ok(())
    } else {
        Err(io::Error::other(format!("the proxy refused: {}", status.lines().next().unwrap_or(""))))
    }
}

async fn socks5(s: &mut TcpStream, host: &str, port: u16) -> io::Result<()> {
    if host.len() > 255 {
        return Err(io::Error::other("host name too long"));
    }
    s.write_all(&[5, 1, 0]).await?;
    let mut r = [0u8; 2];
    s.read_exact(&mut r).await?;
    if r != [5, 0] {
        return Err(io::Error::other("the SOCKS5 proxy needs a login, which isn't supported"));
    }
    let mut req = vec![5, 1, 0, 3, host.len() as u8];
    req.extend_from_slice(host.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await?;
    if head[1] != 0 {
        return Err(io::Error::other(format!("the SOCKS5 proxy refused the connection (code {})", head[1])));
    }
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len).await?;
            len[0] as usize
        }
        _ => return Err(io::Error::other("bad SOCKS5 reply")),
    };
    let mut rest = vec![0u8; skip + 2];
    s.read_exact(&mut rest).await?;
    Ok(())
}
