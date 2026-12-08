//! Drover: RustCord's connection settings for networks that block or slow
//! Discord, like Discord Drover. Kept in `drover.json` next to the other
//! preferences and read once at start-up (a change takes a restart).
//!
//! - **Proxy:** Discord traffic (sign-in, the API, the gateway, pictures and
//!   media, voice set-up) goes through an HTTP or SOCKS5 proxy, such as the
//!   local proxy of a VPN/proxy app.
//! - **UDP trick:** voice audio stays direct, and a small junk packet goes to
//!   the voice server first, so networks that spot Discord voice by how a flow
//!   starts let it through.

use std::path::Path;
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DroverSettings {
    /// "socks5://127.0.0.1:10808", "http://127.0.0.1:8080" or empty (direct).
    pub proxy: String,
    /// Send the junk UDP packet before voice IP discovery.
    pub udp_trick: bool,
}

impl Default for DroverSettings {
    fn default() -> Self {
        Self { proxy: String::new(), udp_trick: true }
    }
}

/// The settings this run started with.
static STARTED: OnceLock<DroverSettings> = OnceLock::new();

fn file(dir: &Path) -> std::path::PathBuf {
    dir.join("drover.json")
}

pub fn load() -> DroverSettings {
    crate::paths::config_dir()
        .and_then(|d| std::fs::read_to_string(file(&d)).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(settings: &DroverSettings) {
    let Some(d) = crate::paths::config_dir() else { return };
    let _ = std::fs::create_dir_all(&d);
    if let Ok(s) = serde_json::to_string_pretty(settings) {
        let f = file(&d);
        let tmp = f.with_extension("json.tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &f);
        }
    }
}

/// Read the saved settings and apply them; before any connection is made.
pub fn init() {
    let s = load();
    let proxy = s.proxy.trim();
    discord::proxy::init((!proxy.is_empty()).then_some(proxy));
    if let Some(p) = discord::proxy::get() {
        voice::set_proxy(p.socks, p.host.clone(), p.port);
    } else if !proxy.is_empty() {
        log::warn!("drover: the saved proxy address isn't valid, connecting directly");
    }
    voice::set_udp_junk(s.udp_trick);
    let _ = STARTED.set(s);
}

/// The settings this run uses (what a change is compared to).
pub fn started() -> DroverSettings {
    STARTED.get().cloned().unwrap_or_default()
}

/// The proxy for web pages (the sign-in page, the CAPTCHA, embedded players).
pub fn web_proxy() -> Option<wry::ProxyConfig> {
    let p = discord::proxy::get()?;
    let ep = wry::ProxyEndpoint { host: p.host.clone(), port: p.port.to_string() };
    Some(if p.socks { wry::ProxyConfig::Socks5(ep) } else { wry::ProxyConfig::Http(ep) })
}
