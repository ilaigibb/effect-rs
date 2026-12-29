//! `effect/http/Url` for the URLs a client requests: `http` and `https`, read as JavaScript's
//! `URL` reads them, into the [`Uri`] hyper connects to. A `Uri` has no fragment, and a fragment is
//! never sent, so there is no `hash`.
//!
//! Host names must be ASCII (an international name in its `xn--` form), which keeps Unicode's
//! tables out of every build.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use http::Uri;

use crate::http::UrlParams;

/// Why a URL cannot be requested. It leaves out the URL, which may hold a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrlError(&'static str);

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for UrlError {}

/// `Url.make`: an absolute URL with `params` after the query it already has.
pub fn make(url: &str, params: &UrlParams) -> Result<Uri, UrlError> {
    let url = from_string(url, None)?;
    if params.is_empty() {
        return Ok(url);
    }
    let joint = match url.query() {
        None => "?",
        Some("") => "",
        Some(_) => "&",
    };
    parse(&format!("{url}{joint}{params}"))
}

/// `Url.fromString`: reads `url`, relative to `base` when it is not absolute.
pub fn from_string(url: &str, base: Option<&Uri>) -> Result<Uri, UrlError> {
    let url: String = url
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let url = url.split('#').next().unwrap_or_default();
    let (address, query) = match url.split_once('?') {
        Some((address, query)) => (address, Some(query)),
        None => (url, None),
    };
    // Browsers and Node read `\` as `/`, so a `\\evil.test` that looks like a path is a host.
    let address = address.replace('\\', "/");
    let (scheme, rest) = match split_scheme(&address) {
        Some((scheme, rest)) => (Some(scheme.to_ascii_lowercase()), rest),
        None => (None, address.as_str()),
    };
    if scheme
        .as_deref()
        .is_some_and(|s| s != "http" && s != "https")
    {
        return Err(UrlError("only http and https URLs can be requested"));
    }
    let base = base
        .and_then(|base| Some((base, base.scheme_str()?, base.authority()?.as_str())))
        // `https:path` is relative to an https base, and absolute without one.
        .filter(|(_, base, _)| scheme.as_ref().is_none_or(|s| s.eq_ignore_ascii_case(base)));

    if rest.starts_with("//") || (scheme.is_some() && base.is_none()) {
        let scheme = scheme.or_else(|| Some(base?.1.to_ascii_lowercase()));
        let scheme = scheme.ok_or(UrlError("a relative URL needs a base"))?;
        let rest = rest.trim_start_matches('/');
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        return assemble(&scheme, host, path, query);
    }
    let (base, scheme, authority) = base.ok_or(UrlError("a relative URL needs a base"))?;
    let directory = &base.path()[..base.path().rfind('/').map_or(0, |end| end + 1)];
    let (path, query) = match rest {
        "" => (base.path().to_owned(), query.or(base.query())),
        rest if rest.starts_with('/') => (rest.to_owned(), query),
        rest => (format!("{directory}{rest}"), query),
    };
    assemble(&scheme.to_ascii_lowercase(), authority, &path, query)
}

/// Whether an [`HttpClient`](crate::http::HttpClient) can send a request here.
pub(crate) fn check(url: &Uri) -> Result<(), UrlError> {
    match url.scheme_str() {
        _ if url.host().is_none_or(str::is_empty) => Err(UrlError("it has no host")),
        Some("http") => Ok(()),
        Some("https") if cfg!(feature = "tls") => Ok(()),
        Some("https") => Err(UrlError("https needs the `tls` feature of rsfx")),
        _ => Err(UrlError("it is not http or https")),
    }
}

/// Whether two URLs share an origin: the same scheme, host and port, however they are written.
pub(crate) fn same_origin(a: &Uri, b: &Uri) -> bool {
    let origin = |url: &Uri| {
        let scheme = url.scheme_str()?.to_ascii_lowercase();
        let port = url.port_u16().or_else(|| default_port(&scheme));
        Some((scheme, url.host()?.to_ascii_lowercase(), port))
    };
    origin(a).is_some_and(|a| Some(a) == origin(b))
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn split_scheme(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once(':')?;
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    valid.then_some((scheme, rest))
}

fn assemble(
    scheme: &str,
    authority: &str,
    path: &str,
    query: Option<&str>,
) -> Result<Uri, UrlError> {
    let mut url = format!("{scheme}://{}", normal_authority(scheme, authority)?);
    percent_encode(&mut url, &without_dots(path), b"\"#<>?^`{}");
    if let Some(query) = query {
        url.push('?');
        percent_encode(&mut url, query, b"\"#<>'");
    }
    parse(&url)
}

fn parse(url: &str) -> Result<Uri, UrlError> {
    url.parse()
        .map_err(|_| UrlError("the URL is too long or has an invalid character"))
}

fn normal_authority(scheme: &str, authority: &str) -> Result<String, UrlError> {
    let (userinfo, address) = authority.rsplit_once('@').unwrap_or(("", authority));
    let host_end = address.rfind(']').map_or(0, |end| end + 1);
    let (host, port) = match address[host_end..].find(':') {
        Some(colon) => {
            let colon = host_end + colon;
            (&address[..colon], &address[colon + 1..])
        }
        None => (address, ""),
    };
    let mut out = String::new();
    if !userinfo.is_empty() {
        let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        percent_encode(&mut out, user, USERINFO);
        if !password.is_empty() {
            out.push(':');
            percent_encode(&mut out, password, USERINFO);
        }
        out.push('@');
    }
    out.push_str(&normal_host(host)?);
    if !port.is_empty() {
        let port = Some(port)
            .filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|port| port.parse::<u16>().ok())
            .ok_or(UrlError("the port is not a number up to 65535"))?;
        if Some(port) != default_port(scheme) {
            out.push_str(&format!(":{port}"));
        }
    }
    Ok(out)
}

const USERINFO: &[u8] = b"\"#/:;<=>?@[\\]^`{|}";

fn normal_host(host: &str) -> Result<String, UrlError> {
    if let Some(address) = host.strip_prefix('[') {
        return address
            .strip_suffix(']')
            .and_then(|address| address.parse::<Ipv6Addr>().ok())
            .map(|address| format!("[{address}]"))
            .ok_or(UrlError("the IPv6 address is invalid"));
    }
    if host.is_empty() {
        return Err(UrlError("the URL has no host"));
    }
    let allowed = |b: u8| b.is_ascii_graphic() && !b"\"#%/:<>?@[\\]^`{|}".contains(&b);
    if !host.bytes().all(allowed) {
        return Err(UrlError("the host has an invalid character"));
    }
    // `2130706433` and `0x7f.1` are ways to write 127.0.0.1 that a resolver may accept and a
    // check of the host would miss.
    let last = host.trim_end_matches('.').rsplit('.').next().unwrap_or("");
    let hex = last.strip_prefix("0x").or(last.strip_prefix("0X"));
    let is_number = hex.map_or(
        !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()),
        |hex| hex.bytes().all(|b| b.is_ascii_hexdigit()),
    );
    if is_number && host.parse::<Ipv4Addr>().is_err() {
        return Err(UrlError("the IPv4 address is not four decimal numbers"));
    }
    Ok(host.to_ascii_lowercase())
}

/// `path` with its `.` and `..` segments applied, also when they are written `%2e`.
fn without_dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut segments = path.strip_prefix('/').unwrap_or(path).split('/').peekable();
    while let Some(segment) = segments.next() {
        let dots = match segment.len() {
            1..=6 => segment.to_ascii_lowercase().replace("%2e", "."),
            _ => String::new(),
        };
        match dots.as_str() {
            "." => {}
            ".." => {
                out.pop();
            }
            _ => {
                out.push(segment);
                continue;
            }
        }
        if segments.peek().is_none() {
            out.push("");
        }
    }
    format!("/{}", out.join("/"))
}

/// Appends `text`, escaping `unsafe_bytes`, spaces, controls and everything not ASCII. A `%` stays,
/// so what is escaped already is not escaped twice.
fn percent_encode(out: &mut String, text: &str, unsafe_bytes: &[u8]) {
    for byte in text.bytes() {
        if byte.is_ascii_graphic() && !unsafe_bytes.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(url: &str, base: &str) -> Option<String> {
        let base = base.parse().unwrap();
        from_string(url, Some(&base))
            .ok()
            .map(|url| url.to_string())
    }

    /// Each answer is Node's own `new URL(url, base).href` without its hash.
    #[test]
    fn reads_urls_as_node_does() {
        let cases = [
            ("https://example.com", Some("https://example.com/")),
            ("HTTPS://Example.COM:443/x", Some("https://example.com/x")),
            ("http://example.com:80/", Some("http://example.com/")),
            ("http://example.com:8080/", Some("http://example.com:8080/")),
            ("http://example.com:/x", Some("http://example.com/x")),
            ("https:////example.com/x", Some("https://example.com/x")),
            ("https:example", Some("https://origin.test/a/b/example")),
            ("https:/abs", Some("https://origin.test/abs")),
            ("http:other.test/x", Some("http://other.test/x")),
            ("//cdn.test/x", Some("https://cdn.test/x")),
            ("\\\\cdn.test\\x", Some("https://cdn.test/x")),
            ("/\\cdn.test/x", Some("https://cdn.test/x")),
            ("/x", Some("https://origin.test/x")),
            ("\\x", Some("https://origin.test/x")),
            ("x", Some("https://origin.test/a/b/x")),
            ("./x", Some("https://origin.test/a/b/x")),
            ("../x", Some("https://origin.test/a/x")),
            ("../../../../x", Some("https://origin.test/x")),
            ("..", Some("https://origin.test/a/")),
            (".", Some("https://origin.test/a/b/")),
            ("%2e%2E/x", Some("https://origin.test/a/x")),
            ("x/.%2e/y", Some("https://origin.test/a/b/y")),
            ("x/..", Some("https://origin.test/a/b/")),
            ("x//y", Some("https://origin.test/a/b/x//y")),
            ("?q=1", Some("https://origin.test/a/b/c?q=1")),
            ("?", Some("https://origin.test/a/b/c?")),
            ("", Some("https://origin.test/a/b/c?old=1")),
            ("#h", Some("https://origin.test/a/b/c?old=1")),
            ("x#h?no", Some("https://origin.test/a/b/x")),
            ("/x?a=b\\c#d", Some("https://origin.test/x?a=b\\c")),
            (" \t/x\n ", Some("https://origin.test/x")),
            (
                "/a b/é?q=é x'\"<>",
                Some("https://origin.test/a%20b/%C3%A9?q=%C3%A9%20x%27%22%3C%3E"),
            ),
            ("/%zz%41", Some("https://origin.test/%zz%41")),
            (
                "/caf%E9?q=caf%E9&sig=a%20b&flag#new",
                Some("https://origin.test/caf%E9?q=caf%E9&sig=a%20b&flag"),
            ),
            (
                "https://user:pa ss@example.com/",
                Some("https://user:pa%20ss@example.com/"),
            ),
            (
                "https://user@example.com/",
                Some("https://user@example.com/"),
            ),
            (
                "https://a@b@example.com/",
                Some("https://a%40b@example.com/"),
            ),
            ("https://[::1]:3000/x", Some("https://[::1]:3000/x")),
            ("https://[0:0::1]/", Some("https://[::1]/")),
            ("https://example.com?x", Some("https://example.com/?x")),
            (
                "https://example.com\\@evil.test/x",
                Some("https://example.com/@evil.test/x"),
            ),
            (
                "https://evil.test\\.example.com/",
                Some("https://evil.test/.example.com/"),
            ),
            (
                "/{a}|^`[b]~",
                Some("https://origin.test/%7Ba%7D|%5E%60[b]~"),
            ),
            (
                "https://example.com/../..//x",
                Some("https://example.com//x"),
            ),
            ("http://exa mple.com/", None),
            ("http://%", None),
            ("http://", None),
            ("http://a:99999/", None),
            ("http://a:1x/", None),
            ("http://[::1", None),
            ("http://[zz]/", None),
            ("http://a|b/", None),
            ("http://a:1:2/", None),
            ("https://exam\tple.com/", Some("https://example.com/")),
        ];
        for (url, expected) in cases {
            assert_eq!(
                read(url, "https://origin.test/a/b/c?old=1").as_deref(),
                expected,
                "{url:?}"
            );
        }
    }

    #[test]
    fn refuses_what_it_cannot_request() {
        for url in [
            "ftp://a/",
            "mailto:a@b.c",
            "file:///etc/passwd",
            "localhost:3000/x",
            "http://é.test/",
        ] {
            assert_eq!(read(url, "https://origin.test/"), None, "{url}");
        }
        // Node rewrites these to 127.0.0.1; a caller that checks hosts must not be handed them.
        for host in [
            "2130706433",
            "0x7f.1",
            "127.1",
            "0177.0.0.1",
            "0x7F000001",
            "127.0.0.1.",
        ] {
            assert_eq!(
                read(&format!("http://{host}/"), "https://origin.test/"),
                None,
                "{host}"
            );
        }
        let error = from_string("??", None).unwrap_err();
        assert_eq!(error.to_string(), "a relative URL needs a base");
        assert!(from_string("//host/x", None).is_err());
        assert!(from_string("https:host/x", None).is_ok());
        assert!(from_string("/x", Some(&"/only/a/path".parse().unwrap())).is_err());
    }

    #[test]
    fn make_adds_params_after_the_query() {
        let params = UrlParams::from_iter([("foo", "bar"), ("foo", "b z&")]);
        let made = |url| make(url, &params).unwrap().to_string();
        assert_eq!(
            made("https://example.com/test?existing=true#hash"),
            "https://example.com/test?existing=true&foo=bar&foo=b+z%26"
        );
        assert_eq!(
            made("https://example.com"),
            "https://example.com/?foo=bar&foo=b+z%26"
        );
        assert_eq!(
            made("https://example.com?"),
            "https://example.com/?foo=bar&foo=b+z%26"
        );
        // What the caller escaped is sent as written, such as a signed URL.
        let signed = "https://example.com/?sig=a%20b&flag";
        assert_eq!(make(signed, &UrlParams::default()).unwrap(), signed);
        assert!(make("http://%", &params).is_err());
    }

    #[test]
    fn an_origin_is_scheme_host_and_port() {
        let same = |a: &str, b: &str| same_origin(&a.parse().unwrap(), &b.parse().unwrap());
        assert!(same("https://a.test/x", "HTTPS://A.test:443/y"));
        assert!(same("http://u:p@a.test:80/", "http://a.test/"));
        assert!(!same("https://a.test/", "http://a.test/"));
        assert!(!same("https://a.test/", "https://a.test:8443/"));
        assert!(!same("https://a.test/", "https://b.a.test/"));
        assert!(!same("/a", "/a"));
    }
}
