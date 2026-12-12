//! SSRF guard for any code path that fetches or connects to a
//! caller-supplied URL: "send media by URL" (`handlers::messages`), webhook
//! registration + delivery (`handlers::webhooks`, `state.rs`), and the call
//! audio-URL playback path (`handlers::calls`).
//!
//! Two layers, because a single up-front string check is not enough — the
//! attacker doesn't need a URL that already points at 169.254.169.254, they
//! just need one whose DNS answer changes between our check and the actual
//! connection (a "DNS rebind"):
//!
//! - [`validate_public_url`]: cheap fail-fast check (scheme + one DNS
//!   resolution) for validating input eagerly, e.g. at webhook registration
//!   time so a bad URL is rejected immediately instead of silently never
//!   firing.
//! - [`SsrfSafeResolver`]: a `reqwest::dns::Resolve` implementation that
//!   performs the same address check on *every* DNS resolution reqwest
//!   actually makes for a request, including redirect hops (each hop
//!   re-resolves its target host). Wired into [`safe_http_client`], this is
//!   what actually closes the DNS-rebind and redirect-to-internal-host
//!   bypasses — `validate_public_url` alone cannot, since the resolution it
//!   saw is not necessarily the one the HTTP client will use moments later.
//!
//! Both reject: non-`http(s)` schemes, and any resolved address in a
//! loopback, link-local (this also covers the `169.254.169.254` cloud
//! metadata endpoint), private (RFC1918), unique-local (RFC4193), CGNAT
//! (RFC6598), multicast, broadcast, "this network" (0.0.0.0/8), or
//! unspecified range.
//!
//! ## Webhook allowlist
//!
//! Webhooks to a receiver on the same LAN are a legitimate homelab use case,
//! so webhook registration and delivery have their own opt-in:
//! `WAXUM_PRIVATE_WEBHOOK_CIDRS=192.168.0.0/16,10.0.0.0/8` names the
//! networks a webhook may target. It is scoped to webhooks only
//! ([`validate_webhook_url`] + [`WebhookSafeResolver`]); media-by-URL, link
//! previews and the cloud flows/admin calls keep using the strict guard.
//! Link-local addresses (`169.254.0.0/16`, `fe80::/10`) stay blocked even
//! when a listed CIDR would match them, so the metadata endpoint is never
//! reachable.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use once_cell::sync::Lazy;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// A CIDR network in the webhook allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// Parses `addr/prefix`, e.g. `192.168.0.0/16` or `fd00::/8`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        let (addr, prefix) = raw
            .split_once('/')
            .ok_or_else(|| format!("'{raw}' is not a CIDR (expected addr/prefix)"))?;
        let addr: IpAddr = addr
            .parse()
            .map_err(|_| format!("invalid address in '{raw}'"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix: u8 = prefix
            .parse()
            .map_err(|_| format!("invalid prefix in '{raw}'"))?;
        if prefix > max {
            return Err(format!("prefix /{prefix} is too large for '{raw}'"));
        }
        Ok(Self { addr, prefix })
    }

    /// Reports whether ip falls inside this network.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => v4_contains(net, self.prefix, ip),
            (IpAddr::V6(net), IpAddr::V6(ip)) => v6_contains(net, self.prefix, ip),
            (IpAddr::V4(net), IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
                Some(ip) => v4_contains(net, self.prefix, ip),
                None => false,
            },
            (IpAddr::V6(_), IpAddr::V4(_)) => false,
        }
    }
}

fn v4_contains(net: Ipv4Addr, prefix: u8, ip: Ipv4Addr) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    (u32::from(net) & mask) == (u32::from(ip) & mask)
}

fn v6_contains(net: Ipv6Addr, prefix: u8, ip: Ipv6Addr) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - u32::from(prefix))
    };
    (u128::from(net) & mask) == (u128::from(ip) & mask)
}

/// Parses a comma-separated CIDR list. Empty entries are ignored.
pub fn parse_cidrs(raw: &str) -> Result<Vec<Cidr>, String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Cidr::parse)
        .collect()
}

/// The configured webhook allowlist. Empty (the default) keeps webhooks on
/// public addresses only. An invalid value is logged and ignored.
pub fn private_webhook_cidrs() -> &'static [Cidr] {
    static CIDRS: Lazy<Vec<Cidr>> = Lazy::new(|| {
        let raw = std::env::var("WAXUM_PRIVATE_WEBHOOK_CIDRS").unwrap_or_default();
        if raw.trim().is_empty() {
            return Vec::new();
        }
        match parse_cidrs(&raw) {
            Ok(cidrs) => {
                tracing::info!(
                    count = cidrs.len(),
                    "WAXUM_PRIVATE_WEBHOOK_CIDRS: private webhook targets allowed"
                );
                cidrs
            }
            Err(e) => {
                tracing::error!("ignoring WAXUM_PRIVATE_WEBHOOK_CIDRS: {e}");
                Vec::new()
            }
        }
    });
    &CIDRS
}

/// Normalizes IPv4-mapped IPv6 addresses to IPv4 for range checks.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => ip,
        },
        _ => ip,
    }
}

/// Addresses that are never a legitimate webhook target, even when a listed
/// CIDR matches: link-local (cloud metadata), unspecified, multicast and
/// broadcast.
fn is_always_blocked(ip: IpAddr) -> bool {
    match canonical(ip) {
        IpAddr::V4(v4) => {
            v4.is_link_local() || v4.is_unspecified() || v4.is_multicast() || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            v6.is_unspecified() || v6.is_multicast() || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Reports whether a webhook may target ip: public addresses always may,
/// and private ones only when a configured CIDR contains them.
pub fn target_allowed(ip: IpAddr, cidrs: &[Cidr]) -> bool {
    if is_always_blocked(ip) {
        return false;
    }
    if is_globally_routable(ip) {
        return true;
    }
    cidrs.iter().any(|c| c.contains(ip))
}

/// Validates `raw_url`'s scheme and resolves its host, rejecting anything
/// that isn't a publicly-routable `http`/`https` target. Intended for
/// eager validation (e.g. at webhook registration); does not by itself
/// protect a later fetch from DNS rebinding — pair with [`safe_http_client`]
/// for that.
pub async fn validate_public_url(raw_url: &str) -> Result<url::Url, String> {
    validate_url(raw_url, &[]).await
}

/// Like [`validate_public_url`], but additionally accepts targets inside
/// `WAXUM_PRIVATE_WEBHOOK_CIDRS`. Used for webhook registration only.
pub async fn validate_webhook_url(raw_url: &str) -> Result<url::Url, String> {
    validate_url(raw_url, private_webhook_cidrs()).await
}

async fn validate_url(raw_url: &str, cidrs: &[Cidr]) -> Result<url::Url, String> {
    let url = url::Url::parse(raw_url).map_err(|e| format!("invalid URL: {e}"))?;

    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "unsupported URL scheme '{other}', only http/https are allowed"
            ))
        }
    }

    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?
        .to_string();
    let port = url.port_or_known_default().unwrap_or(80);

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|e| format!("failed to resolve host '{host}': {e}"))?
        .collect();

    check_addrs(&host, &addrs, cidrs)?;

    Ok(url)
}

fn check_addrs(host: &str, addrs: &[SocketAddr], cidrs: &[Cidr]) -> Result<(), String> {
    if addrs.is_empty() {
        return Err(format!("host '{host}' did not resolve to any address"));
    }
    for addr in addrs {
        if !target_allowed(addr.ip(), cidrs) {
            return Err(format!(
                "'{host}' resolves to a non-public address ({}), refusing",
                addr.ip()
            ));
        }
    }
    Ok(())
}

/// A `reqwest::dns::Resolve` that rejects any resolution landing on a
/// non-public address. Reqwest calls this for the initial request and again
/// for every redirect hop, so wiring it into a client (see
/// [`safe_http_client`]) closes both the "URL looked fine at registration,
/// then someone repointed the DNS record" and "the server 302'd us to
/// 169.254.169.254" bypasses that a one-time string check cannot.
#[derive(Debug, Default, Clone, Copy)]
pub struct SsrfSafeResolver;

impl Resolve for SsrfSafeResolver {
    fn resolve(&self, name: Name) -> Resolving {
        resolve_addrs(name, &[])
    }
}

/// Webhook-delivery counterpart of [`SsrfSafeResolver`]: same checks, plus
/// the `WAXUM_PRIVATE_WEBHOOK_CIDRS` allowlist. Only webhook delivery uses it.
#[derive(Debug, Default, Clone, Copy)]
pub struct WebhookSafeResolver;

impl Resolve for WebhookSafeResolver {
    fn resolve(&self, name: Name) -> Resolving {
        resolve_addrs(name, private_webhook_cidrs())
    }
}

fn resolve_addrs(name: Name, cidrs: &'static [Cidr]) -> Resolving {
    let host = name.as_str().to_string();
    Box::pin(async move {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
            .await
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?
            .collect();

        check_addrs(&host, &addrs, cidrs).map_err(resolve_error)?;

        Ok(Box::new(addrs.into_iter()) as Addrs)
    })
}

fn resolve_error(msg: String) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(std::io::Error::other(msg))
}

/// Shared `reqwest::Client` for fetching caller-supplied URLs (media-by-URL,
/// link previews): SSRF-safe DNS resolution on every hop plus a bounded
/// timeout so a slow/hanging remote can't tie up a request indefinitely.
pub fn safe_http_client() -> &'static reqwest::Client {
    static CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
        reqwest::Client::builder()
            .dns_resolver(std::sync::Arc::new(SsrfSafeResolver))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("failed to build SSRF-safe HTTP client")
    });
    &CLIENT
}

fn is_globally_routable(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_globally_routable_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => is_globally_routable_v4(mapped),
            None => is_globally_routable_v6(v6),
        },
    }
}

/// Beyond std's `Ipv4Addr::is_private`/`is_loopback`/etc: also rejects the
/// rest of 0.0.0.0/8 ("this network", `is_unspecified` only covers the
/// single all-zero address) and 100.64.0.0/10 (RFC 6598 carrier-grade NAT,
/// used internally by many cloud/container networks but not covered by
/// `is_private`).
fn is_globally_routable_v4(ip: Ipv4Addr) -> bool {
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
    {
        return false;
    }
    let octets = ip.octets();
    if octets[0] == 0 {
        return false;
    }
    if octets[0] == 100 && (octets[1] & 0xc0) == 64 {
        return false;
    }
    true
}

/// Beyond std's `Ipv6Addr::is_loopback`/`is_unspecified`/`is_multicast`:
/// also rejects fc00::/7 (unique local, RFC 4193) and fe80::/10
/// (link-local) -- std doesn't expose stable checks for either yet.
fn is_globally_routable_v6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let seg0 = ip.segments()[0];
    if (seg0 & 0xfe00) == 0xfc00 {
        return false;
    }
    if (seg0 & 0xffc0) == 0xfe80 {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cidrs(raw: &str) -> Vec<Cidr> {
        parse_cidrs(raw).expect("valid CIDR list")
    }

    fn addrs(raw: &[&str]) -> Vec<SocketAddr> {
        raw.iter()
            .map(|s| SocketAddr::new(s.parse().unwrap(), 80))
            .collect()
    }

    #[test]
    fn public_v4_is_routable() {
        assert!(is_globally_routable("8.8.8.8".parse().unwrap()));
        assert!(is_globally_routable("1.1.1.1".parse().unwrap()));
    }

    /// Covers, in order: loopback, cloud metadata (link-local),
    /// RFC1918 x3, CGNAT, unspecified, multicast, broadcast.
    #[test]
    fn private_and_special_v4_ranges_are_blocked() {
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.5",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            assert!(
                !is_globally_routable(ip.parse().unwrap()),
                "{ip} should not be globally routable"
            );
        }
    }

    #[test]
    fn private_v6_ranges_and_mapped_v4_are_blocked() {
        for ip in [
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
        ] {
            assert!(
                !is_globally_routable(ip.parse().unwrap()),
                "{ip} should not be globally routable"
            );
        }
        assert!(is_globally_routable(
            "2606:4700:4700::1111".parse().unwrap()
        ));
    }

    #[test]
    fn cidr_parsing() {
        let list = cidrs("192.168.0.0/16, 10.0.0.0/8 ,,fd00::/8");
        assert_eq!(list.len(), 3);
        assert!(parse_cidrs("").unwrap().is_empty());
        assert!(Cidr::parse("192.168.0.0").is_err());
        assert!(Cidr::parse("192.168.0.0/33").is_err());
        assert!(Cidr::parse("nope/8").is_err());
        assert!(Cidr::parse("10.0.0.0/x").is_err());
    }

    #[test]
    fn cidr_contains() {
        let lan = Cidr::parse("192.168.0.0/16").unwrap();
        assert!(lan.contains("192.168.15.188".parse().unwrap()));
        assert!(!lan.contains("10.0.0.1".parse().unwrap()));
        // IPv4-mapped IPv6 matches the IPv4 network.
        assert!(lan.contains("::ffff:192.168.1.1".parse().unwrap()));
        // A /0 network matches everything of its family.
        let all4 = Cidr::parse("0.0.0.0/0").unwrap();
        assert!(all4.contains("8.8.8.8".parse().unwrap()));
        assert!(!all4.contains("2001:db8::1".parse().unwrap()));
        let all6 = Cidr::parse("::/0").unwrap();
        assert!(all6.contains("2001:db8::1".parse().unwrap()));
        // Prefix 0 must not overflow the mask shift.
        assert_eq!(all4.prefix, 0);
    }

    #[test]
    fn webhook_targets_follow_the_allowlist() {
        let public: IpAddr = "8.8.8.8".parse().unwrap();
        let lan: IpAddr = "192.168.15.18".parse().unwrap();
        let metadata: IpAddr = "169.254.169.254".parse().unwrap();
        let v6_metadata: IpAddr = "fe80::1".parse().unwrap();

        assert!(target_allowed(public, &[]));
        assert!(!target_allowed(lan, &[]));

        let allow_lan = cidrs("192.168.0.0/16");
        assert!(target_allowed(lan, &allow_lan));
        assert!(target_allowed(public, &allow_lan), "public stays allowed");
        assert!(
            !target_allowed(metadata, &allow_lan),
            "metadata is outside the allowlist"
        );

        // Even a catch-all allowlist never reaches link-local metadata.
        let allow_all = cidrs("0.0.0.0/0,::/0");
        assert!(!target_allowed(metadata, &allow_all));
        assert!(!target_allowed(v6_metadata, &allow_all));
        assert!(target_allowed("127.0.0.1".parse().unwrap(), &allow_all));
    }

    #[test]
    fn address_checks_apply_the_allowlist() {
        let lan = addrs(&["192.168.15.18"]);
        assert!(check_addrs("lan", &lan, &[]).is_err());
        assert!(check_addrs("lan", &lan, &cidrs("192.168.0.0/16")).is_ok());

        let metadata = addrs(&["169.254.169.254"]);
        assert!(check_addrs("md", &metadata, &cidrs("0.0.0.0/0")).is_err());

        assert!(check_addrs("none", &[], &[]).is_err());
    }

    #[tokio::test]
    async fn webhook_url_validation_uses_the_allowlist() {
        // No DNS needed: IP literals resolve to themselves.
        assert!(validate_url("http://127.0.0.1:8080/hook", &[])
            .await
            .is_err());
        assert!(
            validate_url("http://127.0.0.1:8080/hook", &cidrs("127.0.0.0/8"))
                .await
                .is_ok()
        );
        assert!(
            validate_url(
                "http://169.254.169.254/latest/meta-data",
                &cidrs("0.0.0.0/0")
            )
            .await
            .is_err(),
            "metadata must stay blocked"
        );
        assert!(validate_url("ftp://127.0.0.1/x", &cidrs("127.0.0.0/8"))
            .await
            .is_err());
        assert!(validate_url("http://8.8.8.8/", &[]).await.is_ok());
    }
}
