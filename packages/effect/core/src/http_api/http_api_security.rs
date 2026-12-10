//! Security schemes, mirroring `effect/http-api/HttpApiSecurity`, and reading their credential
//! from a request the way `HttpApiBuilder.securityDecode` does. A missing or malformed
//! credential is an empty one; the middleware decides whether that is allowed.

use crate::http::{cookies, find_my_way};
use http::request::Parts;
use rsfx::Redacted;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpApiSecurity {
    /// `Authorization: <scheme> <token>`; `bearer()` is the `Bearer` scheme.
    Http { scheme: String },
    ApiKey {
        location: ApiKeyLocation,
        key: String,
    },
    /// `Authorization: Basic base64(user:password)`.
    Basic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeyLocation {
    Header,
    Query,
    Cookie,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// From `Http` and `ApiKey` schemes.
    Token(Redacted<String>),
    Basic {
        username: String,
        password: Redacted<String>,
    },
}

impl Credential {
    /// The token of an `Http` or `ApiKey` credential (empty for `Basic`).
    pub fn token(&self) -> &str {
        match self {
            Credential::Token(token) => token.value(),
            Credential::Basic { .. } => "",
        }
    }
}

impl HttpApiSecurity {
    pub fn bearer() -> Self {
        Self::http("Bearer")
    }

    pub fn http(scheme: impl Into<String>) -> Self {
        Self::Http {
            scheme: scheme.into(),
        }
    }

    pub fn api_key(location: ApiKeyLocation, key: impl Into<String>) -> Self {
        Self::ApiKey {
            location,
            key: key.into(),
        }
    }

    pub fn basic() -> Self {
        Self::Basic
    }

    pub fn decode(&self, parts: &Parts) -> Credential {
        let token =
            |value: Option<String>| Credential::Token(Redacted::new(value.unwrap_or_default()));
        match self {
            Self::Http { scheme } => token(authorization(parts, scheme)),
            Self::ApiKey {
                location: ApiKeyLocation::Header,
                key,
            } => {
                let values: Vec<_> = parts.headers.get_all(key.to_lowercase()).iter().collect();
                token(match values[..] {
                    [] => None,
                    _ => Some(
                        values
                            .iter()
                            .filter_map(|v| v.to_str().ok())
                            .collect::<Vec<_>>()
                            .join(", "),
                    ),
                })
            }
            Self::ApiKey {
                location: ApiKeyLocation::Query,
                key,
            } => {
                let query = find_my_way::parse_query(parts.uri.query().unwrap_or(""));
                let mut values = query.iter().filter(|(k, _)| k == key);
                token(match (values.next(), values.next()) {
                    (Some((_, value)), None) => Some(value.clone()),
                    _ => None,
                })
            }
            Self::ApiKey {
                location: ApiKeyLocation::Cookie,
                key,
            } => {
                let header = parts
                    .headers
                    .get(http::header::COOKIE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                token(
                    cookies::parse_header(header)
                        .into_iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v),
                )
            }
            Self::Basic => {
                let empty = || Credential::Basic {
                    username: String::new(),
                    password: Redacted::new(String::new()),
                };
                let Some(decoded) =
                    authorization(parts, "Basic").and_then(|encoded| base64_decode(&encoded))
                else {
                    return empty();
                };
                let decoded = String::from_utf8_lossy(&decoded).into_owned();
                match decoded.split_once(':') {
                    Some((username, password)) => Credential::Basic {
                        username: username.to_owned(),
                        password: Redacted::new(password.to_owned()),
                    },
                    None => empty(),
                }
            }
        }
    }
}

/// The credential after `<scheme> `: scheme case-insensitive, then one or more spaces.
fn authorization(parts: &Parts, scheme: &str) -> Option<String> {
    let header = parts
        .headers
        .get(http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let rest = header.get(scheme.len()..)?;
    if !header[..scheme.len()].eq_ignore_ascii_case(scheme) || !rest.starts_with(' ') {
        return None;
    }
    let credential = rest.trim_start_matches(' ');
    (!credential.is_empty()).then(|| credential.to_owned())
}

/// Effect's strict `Base64.decode`: CR/LF are ignored, the length is a multiple of 4, and `=`
/// only pads the end.
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let stripped: Vec<u8> = input
        .bytes()
        .filter(|b| *b != b'\r' && *b != b'\n')
        .collect();
    if !stripped.len().is_multiple_of(4) {
        return None;
    }
    let padding = stripped.iter().rev().take_while(|b| **b == b'=').count();
    if padding > 2 || stripped[..stripped.len() - padding].contains(&b'=') {
        return None;
    }
    let value = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let mut out = Vec::with_capacity(stripped.len() / 4 * 3);
    for chunk in stripped[..stripped.len() - padding].chunks(4) {
        let mut acc = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            acc |= u32::from(value(*b)?) << (18 - 6 * i);
        }
        let bytes = acc.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(headers: &[(&str, &str)], uri: &str) -> Parts {
        let mut request = http::Request::builder().uri(uri);
        for (k, v) in headers {
            request = request.header(*k, *v);
        }
        request.body(()).unwrap().into_parts().0
    }

    #[test]
    fn decodes_credentials_like_effect() {
        let bearer = HttpApiSecurity::bearer();
        assert_eq!(
            bearer
                .decode(&parts(&[("authorization", "bearer   tok")], "/"))
                .token(),
            "tok"
        );
        assert_eq!(
            bearer
                .decode(&parts(&[("authorization", "Bearertok")], "/"))
                .token(),
            ""
        );
        let query = HttpApiSecurity::api_key(ApiKeyLocation::Query, "k");
        assert_eq!(query.decode(&parts(&[], "/?k=a")).token(), "a");
        assert_eq!(query.decode(&parts(&[], "/?k=a&k=b")).token(), "");
        let basic = HttpApiSecurity::basic();
        let Credential::Basic { username, password } = basic.decode(&parts(
            &[("authorization", "Basic YWxpY2U6c2VjOnJldA==")],
            "/",
        )) else {
            panic!()
        };
        assert_eq!(
            (username.as_str(), password.value().as_str()),
            ("alice", "sec:ret")
        );
        assert_eq!(base64_decode("YWxpY2U"), None);
        assert_eq!(base64_decode("YQ=="), Some(b"a".to_vec()));
    }
}
