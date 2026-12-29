//! Path routing that matches requests the way `effect/http/FindMyWay` does with Effect's
//! default `RouterConfig`: case-insensitive route text, trailing and duplicate slashes ignored,
//! `;` `?` and `#` end the path, percent-decoded params of at most 100 UTF-16 units, and static
//! segments before `:params` before a trailing `*`.
//!
//! Only whole-segment params are supported (`/users/:id`, `/files/*`, `/upload/:name?`).
//! Anything else, such as `/files/pre-:name.png` or regex params, is rejected when the route is
//! added, because matching it differently from Effect would be silent.

use std::collections::HashMap;
use std::fmt;

use http::Method;

const MAX_PARAM_LENGTH: usize = 100;

/// A router from `(method, path)` to `T`.
#[derive(Clone)]
pub struct Router<T> {
    trees: HashMap<Method, Node>,
    routes: Vec<Route<T>>,
}

#[derive(Clone)]
struct Route<T> {
    value: T,
    names: Vec<String>,
}

#[derive(Clone, Default)]
struct Node {
    statics: HashMap<String, Node>,
    param: Option<Box<Node>>,
    wildcard: Option<usize>,
    route: Option<usize>,
}

/// A matched route: its value, its params by name (in path order), and the raw query string.
#[derive(Debug)]
pub struct Match<'a, T> {
    pub value: &'a T,
    pub params: Vec<(String, String)>,
    pub query: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteError(String);

impl fmt::Display for RouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RouteError {}

enum Segment {
    Static(String),
    Param(String),
    Wildcard,
}

impl<T> Default for Router<T> {
    fn default() -> Self {
        Self {
            trees: HashMap::new(),
            routes: Vec::new(),
        }
    }
}

impl<T> Router<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a route. `path` uses Effect's syntax: `/users/:id`, `/files/*`, `/upload/:name?`.
    /// A wildcard route also serves its bare prefix (`/files`), as Effect's `HttpRouter` does.
    pub fn add(&mut self, method: Method, path: &str, value: T) -> Result<(), RouteError>
    where
        T: Clone,
    {
        if let Some(stripped) = path.strip_suffix('?') {
            // `/a/:b?` is `/a/:b` and `/a`.
            let base = stripped.rfind('/').map_or("", |i| &stripped[..i]);
            if !stripped[base.len()..].starts_with("/:") {
                return Err(RouteError(format!(
                    "unsupported optional segment in path {path:?}"
                )));
            }
            self.insert(method.clone(), stripped, value.clone(), false)?;
            return self.insert(
                method,
                if base.is_empty() { "/" } else { base },
                value,
                false,
            );
        }
        if let Some(prefix) = path.strip_suffix("/*") {
            self.insert(method.clone(), path, value.clone(), false)?;
            return self.insert(
                method,
                if prefix.is_empty() { "/" } else { prefix },
                value,
                true,
            );
        }
        self.insert(method, path, value, false)
    }

    fn insert(
        &mut self,
        method: Method,
        path: &str,
        value: T,
        fallback: bool,
    ) -> Result<(), RouteError> {
        let segments = parse_route(path)?;
        let index = self.routes.len();
        let mut names = Vec::new();
        let mut node = self.trees.entry(method.clone()).or_default();
        for segment in &segments {
            node = match segment {
                Segment::Static(text) => node.statics.entry(text.clone()).or_default(),
                Segment::Param(name) => {
                    names.push(name.clone());
                    node.param.get_or_insert_with(Default::default)
                }
                Segment::Wildcard => {
                    names.push("*".to_owned());
                    if node.wildcard.is_some() {
                        return Err(RouteError(format!("duplicate route: {method} {path}")));
                    }
                    node.wildcard = Some(index);
                    self.routes.push(Route { value, names });
                    return Ok(());
                }
            };
        }
        match node.route {
            // The bare prefix of a wildcard route never replaces a route of its own.
            Some(_) if fallback => return Ok(()),
            Some(_) => return Err(RouteError(format!("duplicate route: {method} {path}"))),
            None => node.route = Some(index),
        }
        self.routes.push(Route { value, names });
        Ok(())
    }

    /// Finds the route for a request target (`path?query`). `HEAD` falls back to `GET`.
    pub fn find(&self, method: &Method, target: &str) -> Option<Match<'_, T>> {
        let found = self.find_exact(method, target);
        if found.is_none() && method == Method::HEAD {
            return self.find_exact(&Method::GET, target);
        }
        found
    }

    fn find_exact(&self, method: &Method, target: &str) -> Option<Match<'_, T>> {
        let tree = self.trees.get(method)?;
        let (path, query) = split_target(target);
        let segments = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(percent_decode)
            .collect::<Option<Vec<_>>>()?;
        let mut params = Vec::new();
        let index = find_in(tree, &segments, &mut params)?;
        let route = &self.routes[index];
        Some(Match {
            value: &route.value,
            params: route.names.iter().cloned().zip(params).collect(),
            query: query.to_owned(),
        })
    }
}

fn find_in(node: &Node, segments: &[String], params: &mut Vec<String>) -> Option<usize> {
    let Some((first, rest)) = segments.split_first() else {
        return node.route;
    };
    if let Some(child) = node.statics.get(&first.to_lowercase())
        && let Some(found) = find_in(child, rest, params)
    {
        return Some(found);
    }
    if let Some(child) = &node.param
        && first.encode_utf16().count() <= MAX_PARAM_LENGTH
    {
        params.push(first.clone());
        if let Some(found) = find_in(child, rest, params) {
            return Some(found);
        }
        params.pop();
    }
    let index = node.wildcard?;
    params.push(segments.join("/"));
    Some(index)
}

fn parse_route(path: &str) -> Result<Vec<Segment>, RouteError> {
    if !path.starts_with('/') {
        return Err(RouteError(format!(
            "route path must start with '/': {path:?}"
        )));
    }
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let last = parts.len().saturating_sub(1);
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            if *part == "*" {
                return if i == last {
                    Ok(Segment::Wildcard)
                } else {
                    Err(RouteError(format!("'*' must be the last segment of {path:?}")))
                };
            }
            if let Some(name) = part.strip_prefix(':') {
                return if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    Ok(Segment::Param(name.to_owned()))
                } else {
                    Err(RouteError(format!(
                        "unsupported param segment {part:?} in {path:?}: only whole-segment `:name` params are supported"
                    )))
                };
            }
            if part.contains([':', '*', '(', ')']) {
                return Err(RouteError(format!(
                    "unsupported segment {part:?} in {path:?}: params must fill a whole segment"
                )));
            }
            percent_decode(part)
                .map(|text| Segment::Static(text.to_lowercase()))
                .ok_or_else(|| RouteError(format!("malformed escape in {path:?}")))
        })
        .collect()
}

/// Splits a request target into its path and query string. `?`, `;` and `#` all end the path.
fn split_target(target: &str) -> (&str, &str) {
    let target = match target.find("://") {
        Some(scheme) if !target.starts_with('/') => {
            let rest = &target[scheme + 3..];
            rest.find('/').map_or("/", |i| &rest[i..])
        }
        _ => target,
    };
    match target
        .char_indices()
        .skip(1)
        .find(|(_, c)| matches!(c, '?' | ';' | '#'))
    {
        Some((i, _)) => (&target[..i], &target[i + 1..]),
        None => (target, ""),
    }
}

/// `decodeURIComponent`, returning `None` where it would throw.
pub fn percent_decode(input: &str) -> Option<String> {
    if !input.contains('%') {
        return Some(input.to_owned());
    }
    String::from_utf8(percent_decode_bytes(input)?).ok()
}

/// [`percent_decode`] for text in any charset.
pub(crate) fn percent_decode_bytes(input: &str) -> Option<Vec<u8>> {
    let mut bytes = input.bytes();
    let mut out = Vec::with_capacity(input.len());
    let digit = |byte: Option<u8>| char::from(byte?).to_digit(16);
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'%' => (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8,
            other => other,
        });
    }
    Some(out)
}

/// Parses a query string the way find-my-way's `querystring` does: `+` is a space, a key
/// without `=` has an empty value, and a component that fails to decode is kept as written.
pub fn parse_query(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in input.split('&') {
        let (key, value, has_value) = match part.find('=') {
            Some(i) => (&part[..i], &part[i + 1..], true),
            None => (part, "", false),
        };
        if !has_value && key.is_empty() {
            continue;
        }
        out.push((
            decode_query_component(key),
            if has_value {
                decode_query_component(value)
            } else {
                String::new()
            },
        ));
    }
    out
}

fn decode_query_component(raw: &str) -> String {
    let spaced = raw.replace('+', " ");
    match percent_decode(&spaced) {
        Some(decoded) if !decoded.is_empty() => decoded,
        _ => spaced,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding_needs_two_hex_digits() {
        assert_eq!(percent_decode("a%20%C3%a9").as_deref(), Some("a é"));
        for input in ["%", "%4", "%+1", "% 1", "%zz", "%é", "%ff"] {
            assert_eq!(percent_decode(input), None, "{input}");
        }
    }

    fn router() -> Router<&'static str> {
        let mut router = Router::new();
        router.add(Method::GET, "/users/:id", "user").unwrap();
        router.add(Method::GET, "/users", "users").unwrap();
        router.add(Method::GET, "/hook/static", "static").unwrap();
        router.add(Method::GET, "/hook/:id", "hook").unwrap();
        router.add(Method::GET, "/files/*", "files").unwrap();
        router.add(Method::GET, "/upload/:name?", "upload").unwrap();
        router
    }

    fn find(
        router: &Router<&'static str>,
        target: &str,
    ) -> Option<(&'static str, Vec<(String, String)>)> {
        router
            .find(&Method::GET, target)
            .map(|m| (*m.value, m.params))
    }

    #[test]
    fn matches_like_effect_default_config() {
        let router = router();
        let id = |v: &str| vec![("id".to_owned(), v.to_owned())];
        assert_eq!(find(&router, "/users/1"), Some(("user", id("1"))));
        assert_eq!(find(&router, "/USERS/Ab/"), Some(("user", id("Ab"))));
        assert_eq!(find(&router, "//users//1;x"), Some(("user", id("1"))));
        assert_eq!(find(&router, "/%75sers/a%2Fb"), Some(("user", id("a/b"))));
        assert_eq!(find(&router, "/users/%E0%A4%A"), None);
        assert_eq!(find(&router, "/hook/static"), Some(("static", vec![])));
        assert_eq!(
            find(&router, "/files/a/b%20c"),
            Some(("files", vec![("*".into(), "a/b c".into())]))
        );
        assert_eq!(find(&router, "/files"), Some(("files", vec![])));
        assert_eq!(find(&router, "/upload"), Some(("upload", vec![])));
        assert_eq!(find(&router, &format!("/users/{}", "a".repeat(101))), None);
        assert_eq!(
            router.find(&Method::HEAD, "/users").map(|m| *m.value),
            Some("users")
        );
    }

    #[test]
    fn rejects_what_it_cannot_match_like_effect() {
        let mut router = Router::new();
        assert!(router.add(Method::GET, "/files/pre-:name.png", ()).is_err());
        assert!(router.add(Method::GET, "/a/:id(^\\d+)", ()).is_err());
        router.add(Method::GET, "/a/:id", ()).unwrap();
        assert!(router.add(Method::GET, "/a/:other", ()).is_err());
    }

    #[test]
    fn parses_queries_like_find_my_way() {
        let pairs = |q: &str| parse_query(q);
        let p = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(
            pairs("a=1&a=2&b"),
            vec![p("a", "1"), p("a", "2"), p("b", "")]
        );
        assert_eq!(
            pairs("q=A+B&r=%41&bad=%E0%A4%A"),
            vec![p("q", "A B"), p("r", "A"), p("bad", "%E0%A4%A")]
        );
        assert_eq!(pairs("&&=x"), vec![p("", "x")]);
    }
}
