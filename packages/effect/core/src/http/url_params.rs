//! `application/x-www-form-urlencoded`, as `URLSearchParams` reads and writes it. Effect uses it
//! for form bodies and for the query strings its client sends.

use std::fmt;

/// Effect's `UrlParams`: the pairs of a query string or a form, in order. A name may repeat. Its
/// `Display` is the encoded text, as `UrlParams.toString`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UrlParams(Vec<(String, String)>);

impl UrlParams {
    /// Reads a query string or a form body, as [`parse`] does.
    pub fn parse(input: &str) -> Self {
        Self(parse(input))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(key, value)| (&**key, &**value))
    }

    pub fn get_all(&self, key: &str) -> impl Iterator<Item = &str> {
        self.iter().filter(move |(k, _)| *k == key).map(|(_, v)| v)
    }

    pub fn get_first(&self, key: &str) -> Option<&str> {
        self.get_all(key).next()
    }

    pub fn get_last(&self, key: &str) -> Option<&str> {
        self.get_all(key).last()
    }

    /// Replaces every value of `key` with one at the end, as Effect's does.
    pub fn set(&mut self, key: impl Into<String>, value: impl ToString) {
        let key = key.into();
        self.remove(&key);
        self.append(key, value);
    }

    pub fn append(&mut self, key: impl Into<String>, value: impl ToString) {
        self.0.push((key.into(), value.to_string()));
    }

    pub fn remove(&mut self, key: &str) {
        self.0.retain(|(k, _)| k != key);
    }
}

impl fmt::Display for UrlParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&encode(self.iter()))
    }
}

/// `UrlParams.appendAll`.
impl<K: Into<String>, V: ToString> Extend<(K, V)> for UrlParams {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, pairs: I) {
        for (key, value) in pairs {
            self.append(key, value);
        }
    }
}

/// `UrlParams.fromInput`.
impl<K: Into<String>, V: ToString> FromIterator<(K, V)> for UrlParams {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(pairs: I) -> Self {
        let mut params = Self::default();
        params.extend(pairs);
        params
    }
}

/// The names `UrlParams.CurrentRedactedNames` starts with: the signatures of signed URLs.
const REDACTED_NAMES: [&str; 7] = [
    "X-Amz-Signature",
    "X-Amz-Credential",
    "X-Amz-Security-Token",
    "AWSAccessKeyId",
    "Signature",
    "sig",
    "X-Goog-Signature",
];

/// `UrlParams.redactUrl`: hides a URL's user and password, and the values of the params that sign
/// it, for logs and errors. The rest of the text stays as it is, valid URL or not.
pub fn redact_url(url: &str) -> String {
    let url = redact_userinfo(url);
    let (address, rest) = match url.find(['?', '#']) {
        Some(at) if url[at..].starts_with('?') => url.split_at(at + 1),
        _ => return url,
    };
    let (query, hash) = rest.split_at(rest.find('#').unwrap_or(rest.len()));
    let query: Vec<String> = query
        .split('&')
        .map(|pair| {
            let key = pair.split_once('=').map(|(key, _)| key);
            // A URL parser skips these, so they do not hide a name.
            let read = |key: &str| decode(&key.replace(['\t', '\n', '\r'], ""));
            match key.map(|key| (key, read(key))) {
                Some((key, name))
                    if REDACTED_NAMES.iter().any(|n| n.eq_ignore_ascii_case(&name)) =>
                {
                    format!("{key}=REDACTED")
                }
                _ => pair.to_owned(),
            }
        })
        .collect();
    format!("{address}{}{hash}", query.join("&"))
}

fn redact_userinfo(url: &str) -> String {
    // What a URL parser skips, so a password behind it is still found.
    let read: Vec<(usize, char)> = url
        .char_indices()
        .filter(|(_, c)| !matches!(c, '\t' | '\n' | '\r'))
        .skip_while(|(_, c)| *c <= ' ')
        .collect();
    let slash = |c: char| c == '/' || c == '\\';
    let start = match read
        .iter()
        .position(|(_, c)| !c.is_ascii_alphanumeric() && !"+-.".contains(*c))
    {
        Some(at) if read[at].1 == ':' => at + 1,
        Some(at) if slash(read[at].1) && read.get(at + 1).is_some_and(|(_, c)| slash(*c)) => at,
        _ => return url.to_owned(),
    };
    let authority = read[start..].iter().skip_while(|(_, c)| slash(*c));
    let authority: Vec<_> = authority
        .take_while(|(_, c)| !slash(*c) && !"?#".contains(*c))
        .collect();
    match (
        authority.first(),
        authority.iter().rfind(|(_, c)| *c == '@'),
    ) {
        (Some((from, _)), Some((to, _))) => {
            format!("{}REDACTED:REDACTED{}", &url[..*from], &url[*to..])
        }
        _ => url.to_owned(),
    }
}

/// Parses form-urlencoded text: `+` is a space, bad escapes stay as written, and invalid UTF-8
/// becomes U+FFFD.
pub fn parse(input: &str) -> Vec<(String, String)> {
    input
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.find('=') {
            Some(i) => (decode(&part[..i]), decode(&part[i + 1..])),
            None => (decode(part), String::new()),
        })
        .collect()
}

fn decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let digit = |at: usize| bytes.get(at).copied().and_then(hex);
                match (digit(i + 1), digit(i + 2)) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

/// Serializes pairs the way `URLSearchParams.toString()` does.
pub fn encode<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for (key, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        encode_component(&mut out, key);
        out.push('=');
        encode_component(&mut out, value);
    }
    out
}

fn encode_component(out: &mut String, text: &str) {
    for byte in text.bytes() {
        match byte {
            b' ' => out.push('+'),
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
}

/// `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'!'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b'a'..=b'z' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_like_url_search_params() {
        assert_eq!(
            encode([("search", "a b&c/é"), ("tag", "y z")]),
            "search=a+b%26c%2F%C3%A9&tag=y+z"
        );
        assert_eq!(encode([("a", "1 2"), ("b", "&=")]), "a=1+2&b=%26%3D");
        let p = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(
            parse("a=1&b=two+words&c&&d=%zz&e=%C3%A9%26"),
            vec![
                p("a", "1"),
                p("b", "two words"),
                p("c", ""),
                p("d", "%zz"),
                p("e", "é&"),
            ]
        );
        assert_eq!(parse("x=%FF"), vec![p("x", "\u{FFFD}")]);
        assert_eq!(encode_uri_component("a/b c?d%"), "a%2Fb%20c%3Fd%25");
    }

    #[test]
    fn params_keep_order_and_repeats() {
        let mut params = UrlParams::from_iter([("a", "1"), ("b", "2"), ("a", "3")]);
        assert_eq!(params.get_first("a"), Some("1"));
        assert_eq!(params.get_last("a"), Some("3"));
        assert_eq!(params.get_all("a").collect::<Vec<_>>(), ["1", "3"]);
        assert_eq!(params.get_first("c"), None);
        params.set("a", 4);
        params.append("b", true);
        assert_eq!(params.to_string(), "b=2&a=4&b=true");
        params.remove("b");
        assert_eq!(params, UrlParams::parse("a=4"));
    }

    /// Effect's own cases, from `UrlParams.test.ts`.
    #[test]
    fn redacts_urls_as_effect_does() {
        for (url, expected) in [
            (
                "https://api.test/path?sig=secret&page=1#sig=fragment",
                "https://api.test/path?sig=REDACTED&page=1#sig=fragment",
            ),
            (
                "ftp://api.test/file?si\ng=secret&page=1",
                "ftp://api.test/file?si\ng=REDACTED&page=1",
            ),
            (
                "/path?%73ig=a&Sig=b&sig&page=1",
                "/path?%73ig=REDACTED&Sig=REDACTED&sig&page=1",
            ),
            (
                "/file?X-Amz-Credential=a&X-Amz-Expires=60&X-Amz-Security-Token=b&X-Amz-Signature=c",
                "/file?X-Amz-Credential=REDACTED&X-Amz-Expires=60&X-Amz-Security-Token=REDACTED&X-Amz-Signature=REDACTED",
            ),
            ("/path/@user?page=a@b", "/path/@user?page=a@b"),
            (
                "https://user:password@api.test/path",
                "https://REDACTED:REDACTED@api.test/path",
            ),
            (
                " https://user:password@api.test/path",
                " https://REDACTED:REDACTED@api.test/path",
            ),
            (
                "https:////user:password@api.test/path",
                "https:////REDACTED:REDACTED@api.test/path",
            ),
            (
                "ht\ttps:\n//user:password@api.test/path",
                "ht\ttps:\n//REDACTED:REDACTED@api.test/path",
            ),
            (
                "https:/\\user:password@api.test/path",
                "https:/\\REDACTED:REDACTED@api.test/path",
            ),
            ("#a?sig=b", "#a?sig=b"),
        ] {
            assert_eq!(redact_url(url), expected);
        }
    }
}
