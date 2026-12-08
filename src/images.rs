//! Author-embedded image cache: extraction, policy and fetching.
//!
//! AO3 does not host work images; chapter HTML points at arbitrary third-party
//! hosts. The reader's browser used to fetch them directly, which meant an
//! offline copy lost every picture. The instance now fetches the images of a
//! work the user cached, stores them in SQLite, and reuses the bytes for the
//! reader and the EPUB packager.
//!
//! Fetching is deliberately conservative:
//!
//! - only `http`/`https` URLs, and only on ports 80/443 for remote hosts;
//! - the host is resolved first and every address must be public (loopback,
//!   private, link-local, CGNAT and reserved ranges are refused), then the
//!   connection is pinned to that address — this is the SSRF guard;
//! - no cookies and no AO3 session: a separate reqwest client with an empty
//!   cookie store fetches images, so AO3 identity never reaches an image host;
//! - manual redirects (max [`consts::IMAGE_REDIRECT_LIMIT`]) with every hop
//!   re-validated;
//! - responses are size-capped and accepted only when the bytes sniff as PNG,
//!   JPEG, GIF or WebP — an HTML error page is never stored;
//! - one image at a time through the server's image job, with the configured
//!   request spacing.
//!
//! `AO3I_IMAGE_CACHE=off` disables the whole path; `AO3I_IMAGE_ALLOW_LOCAL=1`
//! is only for local test servers and weakens the SSRF guard.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use reqwest::Url;
use reqwest::header::{ACCEPT, REFERER};
use scraper::{Html, Selector};

use crate::consts;
use crate::store::sha256_hex;

const ACCEPT_VALUE: &str = "image/png,image/jpeg,image/gif,image/webp,image/*;q=0.8";

/// One `<img src>` reference in author HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageSource {
    /// Attribute value exactly as authored: the key used when rewriting HTML.
    pub raw: String,
    /// Absolute http(s) URL to fetch, when the value resolves to one.
    pub resolved: String,
    /// `sha256(resolved)`, the cache key.
    pub key: String,
}

/// Extracts the usable image references from an HTML fragment.
///
/// `data:` URIs and non-http(s) schemes are skipped (the reader's sanitizer
/// strips them too); relative values are resolved against `base_url`.
pub fn image_sources(html: &str, base_url: &str) -> Vec<ImageSource> {
    let Ok(selector) = Selector::parse("img") else {
        return Vec::new();
    };
    let Ok(base) = Url::parse(base_url) else {
        return Vec::new();
    };
    let document = Html::parse_fragment(html);
    let mut sources = Vec::new();
    let mut seen_raw = std::collections::HashSet::new();
    for element in document.select(&selector) {
        let Some(raw) = element.value().attr("src").map(str::trim) else {
            continue;
        };
        if raw.is_empty() || raw.len() > consts::IMAGE_MAX_URL_CHARS {
            continue;
        }
        if raw.starts_with("data:") || raw.starts_with("javascript:") {
            continue;
        }
        let Ok(mut url) = Url::parse(raw).or_else(|_| base.join(raw)) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
            continue;
        }
        if !url.username().is_empty() || url.password().is_some() {
            continue;
        }
        url.set_fragment(None);
        let resolved = url.to_string();
        if seen_raw.insert(raw.to_string()) {
            let key = sha256_hex(resolved.as_bytes());
            sources.push(ImageSource {
                raw: raw.to_string(),
                resolved,
                key,
            });
        }
    }
    sources
}

/// A fetched, validated image payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedImage {
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
}

/// Why an image could not be cached. Display strings are safe to log (they
/// never include cookies — none are sent — and URLs are normalised).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    InvalidUrl,
    /// The target is private/loopback, on a non-80/443 port, or does not
    /// resolve to a public address.
    BlockedHost,
    TooManyRedirects,
    TooLarge,
    Http(u16),
    /// The response body was not a PNG/JPEG/GIF/WebP image.
    Unsupported,
    Network(String),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl => write!(f, "invalid image URL"),
            Self::BlockedHost => write!(f, "image host is not public (SSRF guard)"),
            Self::TooManyRedirects => write!(f, "too many redirects"),
            Self::TooLarge => write!(f, "image exceeds the size cap"),
            Self::Http(status) => write!(f, "image host answered HTTP {status}"),
            Self::Unsupported => write!(f, "response is not a PNG/JPEG/GIF/WebP image"),
            Self::Network(message) => write!(f, "image fetch failed: {message}"),
        }
    }
}

/// Fetches one image URL with the policy described in the module docs.
#[derive(Debug, Clone)]
pub struct Fetcher {
    allow_local: bool,
    timeout: Duration,
    user_agent: String,
}

impl Fetcher {
    pub fn new(allow_local: bool, user_agent: &str) -> Self {
        Self {
            allow_local,
            timeout: consts::IMAGE_REQUEST_TIMEOUT,
            user_agent: user_agent.to_string(),
        }
    }

    /// Fetches and validates one image. `referer` is the AO3 page the image was
    /// embedded in (the browser would send the same page URL).
    pub async fn fetch(&self, url: &str, referer: &str) -> Result<FetchedImage, ImageError> {
        let mut current = Url::parse(url).map_err(|_| ImageError::InvalidUrl)?;
        if !is_http_url(&current) {
            return Err(ImageError::InvalidUrl);
        }
        for _ in 0..=consts::IMAGE_REDIRECT_LIMIT {
            if !is_http_url(&current) {
                return Err(ImageError::InvalidUrl);
            }
            let addresses = self.resolve(&current).await?;
            let response = self.get(&current, &addresses, referer).await?;
            let status = response.status().as_u16();
            if (300..400).contains(&status) {
                let Some(location) = response.headers().get(reqwest::header::LOCATION) else {
                    return Err(ImageError::Http(status));
                };
                let Ok(location) = location.to_str() else {
                    return Err(ImageError::InvalidUrl);
                };
                current = current.join(location).map_err(|_| ImageError::InvalidUrl)?;
                continue;
            }
            if status != 200 {
                return Err(ImageError::Http(status));
            }
            let bytes = read_capped(response).await?;
            let Some(content_type) = sniff_image(&bytes) else {
                return Err(ImageError::Unsupported);
            };
            return Ok(FetchedImage {
                content_type,
                bytes,
            });
        }
        Err(ImageError::TooManyRedirects)
    }

    /// Resolves and validates the URL; returns the addresses to try.
    async fn resolve(&self, url: &Url) -> Result<Vec<SocketAddr>, ImageError> {
        let Some(host) = url.host_str() else {
            return Err(ImageError::InvalidUrl);
        };
        let port = url.port_or_known_default().ok_or(ImageError::InvalidUrl)?;
        if !self.allow_local && !matches!(port, 80 | 443) {
            return Err(ImageError::BlockedHost);
        }
        let addresses: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else {
            tokio::net::lookup_host((host, port))
                .await
                .map_err(|error| ImageError::Network(format!("resolve {host}: {error}")))?
                .collect()
        };
        if addresses.is_empty() {
            return Err(ImageError::Network("host resolved to no addresses".into()));
        }
        if !self.allow_local && addresses.iter().any(|address| !is_public_ip(address.ip())) {
            return Err(ImageError::BlockedHost);
        }
        Ok(addresses)
    }

    /// One GET, pinned to a validated address so DNS rebinding cannot redirect
    /// the connection to a private host after the check.
    async fn get(
        &self,
        url: &Url,
        addresses: &[SocketAddr],
        referer: &str,
    ) -> Result<reqwest::Response, ImageError> {
        let host = url.host_str().ok_or(ImageError::InvalidUrl)?.to_string();
        let mut last_error = None;
        for address in addresses {
            let mut builder = reqwest::Client::builder()
                .connect_timeout(consts::CONNECT_TIMEOUT)
                .timeout(self.timeout)
                .redirect(reqwest::redirect::Policy::none());
            if host.parse::<IpAddr>().is_err() {
                builder = builder.resolve(&host, *address);
            }
            let client = builder
                .build()
                .map_err(|error| ImageError::Network(format!("build image client: {error}")))?;
            let request = client
                .get(url.clone())
                .header(ACCEPT, ACCEPT_VALUE)
                .header(REFERER, referer)
                .header(reqwest::header::USER_AGENT, self.user_agent.as_str());
            match request.send().await {
                Ok(response) => return Ok(response),
                Err(error) => last_error = Some(error.to_string()),
            }
        }
        Err(ImageError::Network(
            last_error.unwrap_or_else(|| "no usable address".to_string()),
        ))
    }
}

/// Streams the body with a hard cap; a lying `Content-Length` cannot make us
/// read a multi-gigabyte response.
async fn read_capped(mut response: reqwest::Response) -> Result<Vec<u8>, ImageError> {
    if let Some(length) = response.content_length()
        && length > consts::IMAGE_MAX_BYTES as u64
    {
        return Err(ImageError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ImageError::Network(format!("read image: {error}")))?
    {
        if bytes.len() + chunk.len() > consts::IMAGE_MAX_BYTES {
            return Err(ImageError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err(ImageError::Unsupported);
    }
    Ok(bytes)
}

/// The image formats the cache and EPUBs accept (EPUB core media types).
pub fn sniff_image(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// File extension for an accepted media type.
pub fn image_extension(content_type: &str) -> &'static str {
    match content_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    }
}

/// True when the cache may serve this media type back with that Content-Type.
pub fn is_allowed_media_type(content_type: &str) -> bool {
    matches!(
        content_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Public (globally routable) address check used by the SSRF guard.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_ipv4(ip),
        IpAddr::V6(ip) => is_public_ipv6(ip),
    }
}

fn is_public_ipv6(ip: std::net::Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_ipv4(mapped);
    }
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
    {
        return false;
    }
    let segments = ip.segments();
    // IPv4-compatible ::/96 (e.g. ::127.0.0.1) and NAT64 64:ff9b::/96 can
    // address IPv4 space from an IPv6 URL; refuse rather than reason about
    // each platform's routing.
    if segments[..6].iter().all(|segment| *segment == 0)
        || (segments[0] == 0x64 && segments[1] == 0xff9b)
    {
        return false;
    }
    // Documentation 2001:db8::/32, Teredo 2001::/32, deprecated site-local
    // fec0::/10.
    if segments[0] == 0x2001 && (segments[1] == 0x0db8 || segments[1] == 0x0000) {
        return false;
    }
    if segments[0] & 0xffc0 == 0xfec0 {
        return false;
    }
    // 6to4 2002::/16 embeds an IPv4 address; validate that address.
    if segments[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (segments[1] >> 8) as u8,
            segments[1] as u8,
            (segments[2] >> 8) as u8,
            segments[2] as u8,
        );
        return is_public_ipv4(embedded);
    }
    true
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_documentation()
    {
        return false;
    }
    // 0.0.0.0/8, CGNAT 100.64/10, IETF protocol assignments 192.0.0/24,
    // benchmarking 198.18/15 and reserved 240/4.
    !(octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || octets[0] >= 240)
}

/// The only URL shape the image fetcher accepts, before host validation.
fn is_http_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_normalizes_image_sources() {
        let html = r#"
            <p><img src="https://example.org/a.png" alt="a"></p>
            <p><img src="//cdn.example.org/b.jpg"></p>
            <p><img src="/images/c.gif"></p>
            <p><img src="data:image/png;base64,AAAA"></p>
            <p><img src="https://example.org/a.png"></p>
            <p><img alt="no src"></p>
        "#;
        let sources = image_sources(html, "https://archiveofourown.org");
        assert_eq!(sources.len(), 3, "{sources:?}");
        assert_eq!(sources[0].resolved, "https://example.org/a.png");
        assert_eq!(sources[1].resolved, "https://cdn.example.org/b.jpg");
        assert_eq!(
            sources[2].resolved,
            "https://archiveofourown.org/images/c.gif"
        );
        assert_eq!(sources[0].key, sha256_hex(b"https://example.org/a.png"));
        assert_eq!(sources[0].raw, "https://example.org/a.png");
    }

    #[test]
    fn skips_javascript_and_credentials() {
        let sources = image_sources(
            r#"<img src="javascript:alert(1)"><img src="https://user:pass@example.org/x.png">"#,
            "https://archiveofourown.org",
        );
        assert!(sources.is_empty(), "{sources:?}");
    }

    #[test]
    fn sniffs_the_four_accepted_formats() {
        assert_eq!(sniff_image(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(sniff_image(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff_image(b"GIF89a..."), Some("image/gif"));
        assert_eq!(sniff_image(b"RIFF....WEBP"), Some("image/webp"));
        assert_eq!(sniff_image(b"<html>not an image</html>"), None);
    }

    #[test]
    fn extension_matches_media_type() {
        assert_eq!(image_extension("image/png"), "png");
        assert_eq!(image_extension("image/jpeg"), "jpg");
        assert_eq!(image_extension("image/gif"), "gif");
        assert_eq!(image_extension("image/webp"), "webp");
    }

    #[test]
    fn private_and_reserved_addresses_are_not_public() {
        for blocked in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.7.7",
            "0.0.0.0",
            "100.64.0.1",
            "198.18.0.1",
            "240.0.0.1",
            "224.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "2001::1",
            "2001:db8::1",
            "fec0::1",
        ] {
            assert!(!is_public_ip(blocked.parse().unwrap()), "{blocked}");
        }
        for public in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public_ip(public.parse().unwrap()), "{public}");
        }
    }

    #[tokio::test]
    async fn loopback_hosts_are_refused_without_a_request() {
        let fetcher = Fetcher::new(false, "test-agent");
        for blocked in [
            "http://127.0.0.1:80/x.png",
            "http://localhost/x.png",
            "http://10.0.0.5/x.png",
            "http://example.org:8080/x.png",
        ] {
            let error = fetcher.fetch(blocked, "https://archiveofourown.org/").await;
            assert!(
                matches!(error, Err(ImageError::BlockedHost)),
                "{blocked}: {error:?}"
            );
        }
    }
}
