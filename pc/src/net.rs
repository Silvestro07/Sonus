//! HTTP with two lessons from 1.x: some PCs need ~20 s to look up a new YouTube server, so the Windows DNS races with
//! Google's and Cloudflare's; and YouTube links only work from the IPv4 address that asked for them.
use anyhow::Result;
use std::{collections::HashMap, net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs}, sync::{LazyLock, Mutex, mpsc}, time::{Duration, Instant}};
use ureq::{Agent, config::{Config, IpFamily}, http::Uri, tls::{RootCerts, TlsConfig, TlsProvider},
    unversioned::{resolver::{ResolvedSocketAddrs, Resolver}, transport::{DefaultConnector, NextTimeout}}};

static AGENT: LazyLock<Agent> = LazyLock::new(|| Agent::with_parts(config(), DefaultConnector::default(), RacingResolver));
/// Only for the DNS servers, reached by their address: it must not use the racing resolver itself.
static DNS_AGENT: LazyLock<Agent> = LazyLock::new(|| config().into());
static KNOWN: LazyLock<Mutex<HashMap<String, (Instant, Vec<IpAddr>)>>> = LazyLock::new(Default::default);

fn config() -> Config {
    Agent::config_builder().ip_family(IpFamily::Ipv4Only).user_agent("Mozilla/5.0").http_status_as_error(true)
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .timeout_resolve(Some(Duration::from_secs(8))).timeout_connect(Some(Duration::from_secs(4)))
        .timeout_recv_response(Some(Duration::from_secs(6))).timeout_per_read(Some(Duration::from_secs(8))).max_idle_connections_per_host(4).build()
}
pub fn agent() -> &'static Agent { &AGENT }

pub fn get_bytes(url: &str, limit: u64) -> Result<Vec<u8>> {
    Ok(agent().get(url).config().timeout_global(Some(Duration::from_secs(20))).build().call()?.into_body().with_config().limit(limit).read_to_vec()?)
}
pub fn get_json(url: &str) -> Result<serde_json::Value> {
    Ok(serde_json::from_slice(&get_bytes(url, 32 << 20)?)?)
}

#[derive(Debug)]
struct RacingResolver;

impl Resolver for RacingResolver {
    fn resolve(&self, uri: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("http") { 80 } else { 443 });
        let mut result = self.empty();
        for address in lookup(host).into_iter().take(8) { result.push(SocketAddr::new(address, port)); }
        if result.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(result) }
    }
}

fn lookup(host: &str) -> Vec<IpAddr> {
    if let Ok(address) = host.trim_matches(['[', ']']).parse() { return vec![address]; }
    if let Some((time, addresses)) = KNOWN.lock().unwrap_or_else(|error| error.into_inner()).get(host) && time.elapsed() < Duration::from_secs(600) { return addresses.clone(); }
    let (sender, answers) = mpsc::channel::<Vec<IpAddr>>();
    let start = |job: Box<dyn FnOnce() -> Vec<IpAddr> + Send>| {
        let sender = sender.clone();
        std::thread::spawn(move || { let _ = sender.send(job()); });
    };
    let name = host.to_owned();
    start(Box::new(move || (name.as_str(), 443).to_socket_addrs().map(|found| found.map(|address| address.ip()).filter(IpAddr::is_ipv4).collect()).unwrap_or_default()));
    let mut waiting = 1;
    // Windows usually answers in milliseconds: the other servers are only asked when it does not
    if host != "localhost" && let Ok(addresses) = answers.recv_timeout(Duration::from_millis(250)) {
        if !addresses.is_empty() { return remember(host, addresses); }
        waiting = 0;
    }
    if host != "localhost" {
        for url in [format!("https://8.8.8.8/resolve?name={host}&type=A"), format!("https://1.1.1.1/dns-query?name={host}&type=A")] {
            start(Box::new(move || ask_dns(&url).unwrap_or_default()));
            waiting += 1;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    for _ in 0..waiting {
        match answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(addresses) if !addresses.is_empty() => return remember(host, addresses),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Vec::new()
}
fn remember(host: &str, addresses: Vec<IpAddr>) -> Vec<IpAddr> {
    let mut known = KNOWN.lock().unwrap_or_else(|error| error.into_inner());
    if known.len() > 500 { known.clear(); }
    known.insert(host.to_owned(), (Instant::now(), addresses.clone()));
    addresses
}
fn ask_dns(url: &str) -> Result<Vec<IpAddr>> {
    let answer: serde_json::Value = serde_json::from_slice(&DNS_AGENT.get(url).header("Accept", "application/dns-json").call()?.into_body().read_to_vec()?)?;
    Ok(answer["Answer"].as_array().into_iter().flatten().filter(|record| record["type"] == 1)
        .filter_map(|record| record["data"].as_str()?.parse::<Ipv4Addr>().ok().map(IpAddr::V4)).collect())
}
/// Finds the server in the background, so the first request does not wait for it.
pub fn warm(url: &str) {
    if let Some(host) = url.parse::<Uri>().ok().and_then(|uri| uri.host().map(str::to_owned)) { std::thread::spawn(move || lookup(&host)); }
}
