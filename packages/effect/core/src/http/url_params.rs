//! `application/x-www-form-urlencoded`, as `URLSearchParams` reads and writes it. Effect uses it
//! for form bodies and for the query strings its client sends.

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
}
