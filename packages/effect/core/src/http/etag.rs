//! `effect/http/Etag`: the version of what a response holds, and the headers a client compares it
//! in.

use std::fmt;
use std::time::UNIX_EPOCH;

use crate::file_system::FileInfo;

/// Its `Display` is the header's value, such as `W/"a-18c"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Etag {
    /// Two versions mean the same, though their bytes may differ.
    Weak(String),
    /// Two versions are the same bytes, so a client may join ranges of them.
    Strong(String),
}

impl fmt::Display for Etag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Weak(value) => write!(f, "W/\"{value}\""),
            Self::Strong(value) => write!(f, "\"{value}\""),
        }
    }
}

impl Etag {
    /// Effect's `Etag.layerWeak`: a file's size and time. Weak, since a file can change twice
    /// within what the disk's clock can tell apart.
    pub fn weak(file: &FileInfo) -> Self {
        Self::Weak(of_file(file))
    }

    /// Effect's `Etag.layer`: as [`weak`](Self::weak), for files that never change that fast.
    pub fn strong(file: &FileInfo) -> Self {
        Self::Strong(of_file(file))
    }

    fn value(&self) -> &str {
        match self {
            Self::Weak(value) | Self::Strong(value) => value,
        }
    }

    /// Whether an `If-None-Match` header names this version, so the client's copy is still good.
    /// A weak tag matches its strong twin.
    pub fn matches_if_none_match(&self, header: &str) -> bool {
        header.trim() == "*"
            || tags(header).is_some_and(|tags| tags.iter().any(|(_, tag)| *tag == self.value()))
    }

    /// Whether an `If-Match` header names this version, so the client may go on. A weak tag never
    /// matches.
    pub fn matches_if_match(&self, header: &str) -> bool {
        header.trim() == "*" || self.is_strong_in(header)
    }

    /// Whether an `If-Range` header names this version, so the client may ask for the rest of its
    /// copy. A weak tag never matches, nor does a date.
    pub fn matches_if_range(&self, header: &str) -> bool {
        matches!(tags(header).as_deref(), Some([_])) && self.is_strong_in(header)
    }

    fn is_strong_in(&self, header: &str) -> bool {
        let Self::Strong(value) = self else {
            return false;
        };
        tags(header).is_some_and(|tags| tags.contains(&(false, value)))
    }
}

fn of_file(file: &FileInfo) -> String {
    let modified = file
        .mtime
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    format!(
        "{:x}-{:x}",
        file.size,
        modified.map_or(0, |time| time.as_millis())
    )
}

/// The tags of a header's list, and whether each is weak. Tags may hold commas, so it is read
/// whole, and a malformed list is `None`.
fn tags(header: &str) -> Option<Vec<(bool, &str)>> {
    let separator = |c: char| c == ',' || c.is_ascii_whitespace();
    let mut tags = Vec::new();
    let mut rest = header.trim_start_matches(separator);
    while !rest.is_empty() {
        let (weak, quoted) = match rest.strip_prefix("W/") {
            Some(quoted) => (true, quoted),
            None => (false, rest),
        };
        let (tag, after) = quoted.strip_prefix('"')?.split_once('"')?;
        tags.push((weak, tag));
        let after = after.trim_start();
        if !after.is_empty() && !after.starts_with(',') {
            return None;
        }
        rest = after.trim_start_matches(separator);
    }
    Some(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_as_the_rfc_says() {
        let strong = Etag::Strong("v1,part".into());
        let weak = Etag::Weak("v1,part".into());
        assert_eq!(strong.to_string(), "\"v1,part\"");
        assert_eq!(weak.to_string(), "W/\"v1,part\"");
        for (header, if_none_match, if_match) in [
            ("\"v1,part\"", true, true),
            ("W/\"v1,part\"", true, false),
            ("*", true, true),
            (" * ", true, true),
            ("\"stale\", W/\"v1,part\"", true, false),
            ("\"other\" , \"v1,part\",", true, true),
            (",, \"v1,part\"", true, true),
            // One tag that holds a comma is not two.
            ("\"v1\", \"part\"", false, false),
            ("w/\"v1,part\"", false, false),
            ("v1,part", false, false),
            ("\"v1,part\" \"x\"", false, false),
            ("\"v1,part\", \"open", false, false),
            ("\"", false, false),
            ("W/", false, false),
            ("", false, false),
        ] {
            assert_eq!(
                strong.matches_if_none_match(header),
                if_none_match,
                "{header}"
            );
            assert_eq!(
                weak.matches_if_none_match(header),
                if_none_match,
                "{header}"
            );
            assert_eq!(strong.matches_if_match(header), if_match, "{header}");
            assert_eq!(
                weak.matches_if_match(header),
                header.trim() == "*",
                "{header}"
            );
        }
        assert!(strong.matches_if_range("\"v1,part\""));
        assert!(!strong.matches_if_range("*"));
        assert!(!strong.matches_if_range("Sun, 06 Nov 1994 10:00:00 GMT"));
        assert!(!strong.matches_if_range("\"a\", \"v1,part\""));
        assert!(!weak.matches_if_range("W/\"v1,part\""));
    }
}
