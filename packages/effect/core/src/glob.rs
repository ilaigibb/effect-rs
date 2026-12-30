//! `effect/Glob`: matches `/`-separated paths against patterns, without reading the disk.
//!
//! Patterns use `/` on every OS, and `\` makes the next character literal. A path given as text is
//! `/`-separated too, so a `\` in it is an ordinary character. A [`Path`] is read as its OS writes
//! it (see [`GlobPath`]), so pass Windows paths as a `Path`, never as text. Case counts on every OS.

mod automaton;

use std::borrow::Cow;
use std::fmt;
use std::path::{Component, Path, PathBuf, Prefix};

pub(crate) use automaton::{AbsolutePattern, Automaton, Class, Node, States, Token, posix_class};

/// A compiled glob pattern. Compile once, match many.
///
/// - `*` matches any run of characters in one segment, `?` one character, and `[...]` one from a
///   set: `!` or `^` first negates it, and it may hold classes such as `[[:digit:]]`.
/// - `{a,b}` matches either alternative and may nest. `{1..3}` matches `1`, `2` and `3`.
/// - A segment that is exactly `**` matches zero or more segments.
/// - A trailing `/` matches only directories, which are the paths that end in `/`.
///
/// Wildcards skip names that start with `.` unless their segment does too, or
/// [`with_dot`](Self::with_dot) is on. Malformed syntax, such as an unclosed `[`, matches
/// literally, and so do braces that would expand to more than 10,000 patterns. UNC patterns and
/// paths, such as `//server/share`, never match.
///
/// ```ignore
/// use rsfx::glob::Glob;
///
/// let sources = Glob::new("src/**/*.{ts,tsx}");
/// assert!(sources.is_match("src/ui/Button.tsx"));
/// assert!(!sources.is_match("src/.cache/index.ts"));
/// ```
#[derive(Clone)]
pub struct Glob {
    pattern: String,
    dot: bool,
    automaton: Automaton,
}

impl Glob {
    /// `Glob.make`. Every pattern is valid.
    pub fn new(pattern: impl Into<String>) -> Self {
        let pattern = pattern.into();
        Self {
            automaton: Automaton::compile(&pattern),
            pattern,
            dot: false,
        }
    }

    /// Whether wildcards and `**` match names that start with `.`. Off by default.
    pub fn with_dot(mut self, dot: bool) -> Self {
        self.dot = dot;
        self
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    pub fn dot(&self) -> bool {
        self.dot
    }

    /// `Glob.match`. Empty and `.` segments in the path are ignored, and a trailing `/` marks a
    /// directory.
    pub fn is_match(&self, path: impl GlobPath) -> bool {
        self.automaton.is_match(&path.glob_path(), self.dot)
    }
}

impl fmt::Display for Glob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.pattern)
    }
}

impl fmt::Debug for Glob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Glob")
            .field("pattern", &self.pattern)
            .field("dot", &self.dot)
            .finish()
    }
}

/// `Glob.escape`: the pattern that matches only `input` itself.
pub fn escape(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for char in input.chars() {
        if matches!(char, '\\' | '*' | '?' | '[' | ']' | '{' | '}') {
            escaped.push('\\');
        }
        escaped.push(char);
    }
    escaped
}

/// A path that globs and filters can match, as `/`-separated text.
///
/// Text is taken as it is. On Windows a [`Path`]'s `\` becomes `/`, and the `\\?\C:\` that
/// `fs::canonicalize` answers becomes `C:/`. What is not Unicode in a `Path` becomes U+FFFD.
pub trait GlobPath: sealed::Sealed {
    fn glob_path(&self) -> Cow<'_, str>;
}

mod sealed {
    use std::path::{Component, Path, PathBuf};

    pub trait Sealed {
        /// Whether this is a [`Path`] with a root or a drive. Text never is.
        fn is_rooted(&self) -> bool {
            false
        }
    }

    impl Sealed for str {}
    impl Sealed for String {}

    impl Sealed for Path {
        fn is_rooted(&self) -> bool {
            matches!(
                self.components().next(),
                Some(Component::Prefix(_) | Component::RootDir)
            )
        }
    }

    impl Sealed for PathBuf {
        fn is_rooted(&self) -> bool {
            self.as_path().is_rooted()
        }
    }

    impl<T: Sealed + ?Sized> Sealed for &T {
        fn is_rooted(&self) -> bool {
            (**self).is_rooted()
        }
    }
}

impl GlobPath for str {
    fn glob_path(&self) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

impl GlobPath for String {
    fn glob_path(&self) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

impl GlobPath for Path {
    fn glob_path(&self) -> Cow<'_, str> {
        let text = self.to_string_lossy();
        if !cfg!(windows) || !text.contains('\\') {
            return text;
        }
        let verbatim_disk = matches!(
            self.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_))
        );
        let start = if verbatim_disk { r"\\?\".len() } else { 0 };
        Cow::Owned(text[start..].replace('\\', "/"))
    }
}

impl GlobPath for PathBuf {
    fn glob_path(&self) -> Cow<'_, str> {
        self.as_path().glob_path()
    }
}

impl<T: GlobPath + ?Sized> GlobPath for &T {
    fn glob_path(&self) -> Cow<'_, str> {
        (**self).glob_path()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// Effect's `Glob.test.ts`: a pattern, what it matches and what it does not.
    const CASES: &[(&str, &[&str], &[&str])] = &[
        ("a.ts", &["a.ts", "./a.ts"], &["b.ts", "dir/a.ts"]),
        ("*.ts", &["a.ts", "a.b.ts"], &[".a.ts", "dir/a.ts", "a.js"]),
        ("?.ts", &["a.ts"], &["ab.ts", ".ts"]),
        ("**/*.ts", &["a.ts", "a/b/c.ts"], &[".a.ts", "a/.b/c.ts"]),
        ("a/**", &["a", "a/b/c"], &["ab"]),
        ("a/**/b", &["a/b", "a/x/y/b"], &["a/x"]),
        (".*", &[".env"], &["env", ".", ".."]),
        ("[!a-c]x", &["dx"], &["ax", "/x"]),
        ("[[:digit:]]x", &["1x"], &["ax"]),
        ("[😀-😂]x", &["😁x"], &["😃x"]),
        ("{a,{b,c}d}", &["a", "bd", "cd"], &["b", "d"]),
        ("{a,b/c}/x", &["a/x", "b/c/x"], &["b/x"]),
        ("{a}", &["{a}"], &["a"]),
        ("[{a,b}]", &["{", ",", "}", "a", "b"], &["[a]", "c"]),
        ("[]{a,b}]", &["]", "{", "b"], &["[]a]", "c"]),
        ("{[,]x,b}", &[",x", "b"], &["[", "]x"]),
        ("dist/api{1..3}.js", &["dist/api2.js"], &["dist/api4.js"]),
        ("{3..1}", &["1", "3"], &["4"]),
        ("{01..03}", &["{01..03}"], &["2"]),
        ("[ab", &["[ab"], &["a"]),
        ("\\*.ts", &["*.ts"], &["a.ts"]),
        ("!(a)", &["!(a)"], &["b"]),
        ("dir/", &["dir/"], &["dir", "dir/a"]),
        ("a/.", &["a/"], &["a"]),
        ("**/.", &[], &["a", "a/", "a/b"]),
        ("**/..", &[], &["..", "a/.."]),
        ("/abs/*.ts", &["/abs/a.ts"], &["abs/a.ts"]),
        ("C:/x/*", &["C:/x/a"], &["x/a"]),
        (
            "//server/share/*",
            &[],
            &["//server/share/a", "/server/share/a"],
        ),
        (
            "/server/share/*",
            &["/server/share/a"],
            &["//server/share/a"],
        ),
        ("**", &["a/b"], &["/a", "C:/a"]),
    ];

    fn assert_matches(glob: &Glob, matches: &[&str], rejects: &[&str]) {
        for path in matches {
            assert!(glob.is_match(path), "expected {glob:?} to match {path}");
        }
        for path in rejects {
            assert!(
                !glob.is_match(path),
                "expected {glob:?} not to match {path}"
            );
        }
    }

    #[test]
    fn matches_as_effect_does() {
        for (pattern, matches, rejects) in CASES {
            assert_matches(&Glob::new(*pattern), matches, rejects);
        }
        let dot = Glob::new("*").with_dot(true);
        assert_matches(&dot, &[".env", "a"], &[".", "..", "a/b"]);
    }

    #[test]
    fn matches_braces_literally_past_ten_thousand_alternatives() {
        assert!(Glob::new("{a,b}".repeat(13)).is_match("b".repeat(13)));
        let pattern = "{a,b}".repeat(20);
        let glob = Glob::new(&pattern);
        assert!(!glob.is_match("a".repeat(20)));
        assert!(glob.is_match(&pattern));
        assert!(Glob::new("{1..101}{1..100}").is_match("{1..101}{1..100}"));
    }

    #[test]
    fn repeated_wildcards_do_not_backtrack_exponentially() {
        let glob = Glob::new("*a".repeat(15) + "b");
        let start = Instant::now();
        assert!(!glob.is_match("a".repeat(30)));
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn compiles_adversarial_patterns() {
        let brackets = "[{".repeat(20_000);
        assert!(Glob::new(&brackets).is_match(&brackets));
        let nested = format!("{}b{}", "{a,".repeat(100), "}".repeat(100));
        assert!(Glob::new(&nested).is_match(&nested));
        let ranges = format!("{}{{1..3}}{}", "{a,".repeat(64), "}".repeat(64));
        assert!(Glob::new(&ranges).is_match(&ranges));
    }

    #[test]
    fn escape_makes_special_characters_literal() {
        let input = "a*b?c[d]{e,f}\\g";
        let glob = Glob::new(escape(input));
        assert!(glob.is_match(input));
        assert!(!glob.is_match("axbxcdeg"));
    }

    #[test]
    fn a_backslash_separates_only_in_a_windows_path() {
        let glob = Glob::new("src/*.rs");
        assert!(glob.is_match(Path::new("src").join("lib.rs")));
        assert!(!glob.is_match("src\\lib.rs"));
        assert_eq!(glob.is_match(Path::new("src\\lib.rs")), cfg!(windows));
    }

    #[cfg(windows)]
    #[test]
    fn a_canonical_windows_path_matches_its_drive() {
        let glob = Glob::new("C:/x/**/*.rs");
        assert!(glob.is_match(Path::new(r"C:\x\y\a.rs")));
        assert!(glob.is_match(Path::new(r"\\?\C:\x\y\a.rs")));
        assert!(!glob.is_match(Path::new(r"\\server\share\a.rs")));
        assert!(!Glob::new("**").is_match(Path::new(r"\\?\UNC\server\share\a.rs")));
    }
}
