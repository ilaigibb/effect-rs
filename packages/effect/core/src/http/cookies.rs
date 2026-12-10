//! Reading the `cookie` request header as `effect/http/Cookies.parseHeader` does: the first
//! occurrence of a name wins, quoted values are unquoted, and `%` escapes are decoded when valid.

use crate::http::find_my_way::percent_decode;

pub fn parse_header(header: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut pos = 0;
    while pos <= header.len() {
        let end = header[pos..].find(';').map_or(header.len(), |i| pos + i);
        let Some(eq) = header[pos..].find('=').map(|i| pos + i) else {
            break;
        };
        if eq > end {
            pos = end + 1;
            continue;
        }
        let key = header[pos..eq].trim();
        if !out.iter().any(|(k, _)| k == key) {
            let mut value = header[eq + 1..end].trim();
            if value.starts_with('"') {
                value = value
                    .get(1..value.len().saturating_sub(1))
                    .unwrap_or("")
                    .trim();
            }
            let value = if value.contains('%') {
                percent_decode(value).unwrap_or_else(|| value.to_owned())
            } else {
                value.to_owned()
            };
            out.push((key.to_owned(), value));
        }
        if end == header.len() {
            break;
        }
        pos = end + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_like_effect() {
        let p = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(
            super::parse_header("a=b; session=x%20y; a=c; bad; q=\"v\""),
            vec![p("a", "b"), p("session", "x y"), p("q", "v")]
        );
    }
}
