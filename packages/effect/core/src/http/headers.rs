//! Request headers as Effect's `Headers`: lowercase names, in first-seen order.

#[cfg(feature = "http")]
use chrono::{DateTime, NaiveDateTime, Utc};

/// `Headers.parseHttpDate`: the three forms of RFC 9110 §5.6.7, all in UTC.
#[cfg(feature = "http")]
pub(crate) fn parse_http_date(text: &str) -> Option<DateTime<Utc>> {
    [
        "%a, %d %b %Y %H:%M:%S GMT",
        "%A, %d-%b-%y %H:%M:%S GMT",
        "%a %b %e %H:%M:%S %Y",
    ]
    .iter()
    .find_map(|format| NaiveDateTime::parse_from_str(text.trim(), format).ok())
    .map(|date| date.and_utc())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.0
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Sets a header; a later value replaces an earlier one in place, as a JavaScript object does.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into().to_ascii_lowercase();
        let value = value.into();
        match self.0.iter_mut().find(|(key, _)| *key == name) {
            Some(entry) => entry.1 = value,
            None => self.0.push((name, value)),
        }
    }

    /// Removes a header, as `Headers.remove`.
    pub fn remove(&mut self, name: &str) {
        let name = name.to_ascii_lowercase();
        self.0.retain(|(key, _)| *key != name);
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// As `Headers.fromInput` with a list: a repeated name joins its values with `, `.
impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for Headers {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut headers = Self::new();
        for (key, value) in iter {
            let key = key.into().to_ascii_lowercase();
            let value = value.into();
            match headers.0.iter_mut().find(|(name, _)| *name == key) {
                Some(entry) => {
                    entry.1.push_str(", ");
                    entry.1.push_str(&value);
                }
                None => headers.0.push((key, value)),
            }
        }
        headers
    }
}
