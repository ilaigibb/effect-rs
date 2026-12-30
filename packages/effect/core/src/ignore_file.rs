//! `effect/IgnoreFile`: parses `.gitignore` and `.dockerignore` into a [`PathFilter`]. You find
//! and read the files.
//!
//! In both, the last matching line wins and `!` adds an exception. A Git line without a `/` matches
//! at any depth, and nothing inside an excluded directory comes back. A Docker line is anchored at
//! the root, and an exception can bring back a path inside an excluded directory.
//!
//! Names match by character, where Git matches by byte, and always by case. A `/` inside a Git
//! bracket class makes its line match nothing.

use std::fmt;

use crate::glob::{Automaton, Class, Node, Token, posix_class};
use crate::path_filter::{PathFilter, PathFilterError, PathMatcher, Rule, exclude_matcher};
use crate::path_filter::{include_matcher, parse_scope};

/// Why Docker would refuse a `.dockerignore` line, or read it as a regular expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// Counted from 1, with blank and comment lines.
    pub line: usize,
    /// The line, without the space around it.
    pub pattern: String,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}, `{}`: {}",
            self.line, self.pattern, self.message
        )
    }
}

impl std::error::Error for ParseError {}

/// `IgnoreFile.gitignore` for the file at the root. A malformed line matches nothing, as in Git.
pub fn gitignore(source: &str) -> PathFilter {
    PathFilter::new(git_rules(source))
}

/// [`gitignore`] for the file in the directory `scope`, `/`-separated and relative to the root.
/// Combine nested files with [`PathFilter::concat`], from the root down.
///
/// ```ignore
/// let filter = gitignore("*.log\n").concat(gitignore_in("logs", "!/keep.log\n")?)?;
/// assert!(!filter.excludes("logs/keep.log", false));
/// ```
pub fn gitignore_in(scope: &str, source: &str) -> Result<PathFilter, PathFilterError> {
    // Checked even when the source has no rules.
    parse_scope(scope)?;
    let rules: Result<Vec<Rule>, _> = git_rules(source)
        .map(|rule| rule.with_scope(scope))
        .collect();
    Ok(PathFilter::new(rules?))
}

/// `IgnoreFile.dockerignore`. Fails on a line Docker rejects, such as an unclosed `[`, and on one
/// that Docker reads as a regular expression, with the spelling that works.
pub fn dockerignore(source: &str) -> Result<PathFilter, ParseError> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut rules = Vec::new();
    for (index, line) in source.split('\n').enumerate() {
        let trimmed = line.trim();
        if line.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        let rule = docker_rule(trimmed).map_err(|message| ParseError {
            line: index + 1,
            pattern: trimmed.to_owned(),
            message,
        })?;
        rules.extend(rule);
    }
    Ok(PathFilter::new(rules))
}

fn git_rules(source: &str) -> impl Iterator<Item = Rule> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    source
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.starts_with('#'))
        .filter_map(git_rule)
}

fn git_rule(line: &str) -> Option<Rule> {
    let line = trim_trailing_spaces(line);
    let (negated, pattern) = match line.strip_prefix('!') {
        Some(pattern) => (true, pattern),
        None => (false, line),
    };
    let (directory_only, pattern) = match pattern.strip_suffix('/') {
        Some(pattern) => (true, pattern),
        None => (false, pattern),
    };
    if pattern.is_empty() {
        return None;
    }
    let mut nodes = Vec::new();
    if pattern.contains('/') {
        let segments = split_git_segments(pattern.strip_prefix('/').unwrap_or(pattern));
        for (index, segment) in segments.iter().enumerate() {
            match *segment {
                "" | "." => return None,
                // A trailing `/**` matches everything inside, not the directory itself.
                "**" if index == segments.len() - 1 => {
                    nodes.extend([Node::segment(vec![Token::Star]), Node::Globstar]);
                }
                "**" => {
                    if !matches!(nodes.last(), Some(Node::Globstar)) {
                        nodes.push(Node::Globstar);
                    }
                }
                segment => nodes.push(git_segment(segment)?),
            }
        }
    } else {
        nodes.extend([Node::Globstar, git_segment(pattern)?]);
    }
    // The rule, not the automaton, restricts a trailing `/` to directories.
    nodes.push(Node::End {
        directory_only: false,
    });
    let rule = Rule::from_automaton(negated, Automaton::from_nodes(nodes, [0]), true);
    Some(if directory_only {
        rule.directories()
    } else {
        rule
    })
}

/// Git's `trim_trailing_spaces`, which keeps escaped ones.
fn trim_trailing_spaces(line: &str) -> &str {
    let mut end = 0;
    let mut chars = line.char_indices();
    while let Some((index, char)) = chars.next() {
        match char {
            ' ' => continue,
            '\\' => match chars.next() {
                Some((index, escaped)) => end = index + escaped.len_utf8(),
                None => return line,
            },
            _ => end = index + char.len_utf8(),
        }
    }
    &line[..end]
}

/// Git reads an escaped `\/` as a separator too.
fn split_git_segments(pattern: &str) -> Vec<&str> {
    let mut segments: Vec<&str> = pattern.split('/').collect();
    let last = segments.len() - 1;
    for segment in &mut segments[..last] {
        let escapes = segment.len() - segment.trim_end_matches('\\').len();
        if escapes % 2 == 1 {
            *segment = &segment[..segment.len() - 1];
        }
    }
    segments
}

/// One segment, where `**` is a plain `*`, or `None` when Git gives up on the line.
fn git_segment(segment: &str) -> Option<Node> {
    let chars: Vec<char> = segment.chars().collect();
    let mut tokens = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i += 1;
                tokens.push(Token::Char(*chars.get(i)?));
            }
            '*' => {
                if tokens.last() != Some(&Token::Star) {
                    tokens.push(Token::Star);
                }
            }
            '?' => tokens.push(Token::Any),
            '[' => {
                let (class, end) = git_class(&chars, i)?;
                tokens.push(Token::Class(class));
                i = end;
            }
            char => tokens.push(Token::Char(char)),
        }
        i += 1;
    }
    Some(Node::segment(tokens))
}

/// wildmatch's bracket parser: the class that opens at `open` and the index of its closing `]`. An
/// unknown class name or an unclosed class is `None`.
fn git_class(chars: &[char], open: usize) -> Option<(Class, usize)> {
    let mut i = open + 1;
    let negated = matches!(chars.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut ranges = Vec::new();
    // The member a `-` after it would start a range from.
    let mut previous = None;
    let mut first = true;
    loop {
        let char = *chars.get(i)?;
        if char == ']' && !first {
            return Some((Class { ranges, negated }, i));
        }
        first = false;
        let mut member = Some(char);
        if char == '\\' {
            i += 1;
            member = Some(*chars.get(i)?);
        } else if let ('-', Some(from), Some(&next)) = (char, previous, chars.get(i + 1))
            && next != ']'
        {
            i += 1;
            let mut to = next;
            if to == '\\' {
                i += 1;
                to = *chars.get(i)?;
            }
            ranges.push((from, to));
            member = None;
        } else if char == '[' && chars.get(i + 1) == Some(&':') {
            let name = &chars[i + 2..];
            let close = name.iter().position(|char| *char == ']')?;
            // Without a closing `:` it is no class name, so `[` is a member.
            if let Some((':', name)) = name[..close].split_last() {
                let members = git_class_ranges(&String::from_iter(name))?;
                ranges.extend(members.iter().map(|&(from, to)| (from.into(), to.into())));
                i += 2 + close;
                member = None;
            }
        }
        ranges.extend(member.map(|member| (member, member)));
        previous = member;
        i += 1;
    }
}

fn git_class_ranges(name: &str) -> Option<&'static [(u8, u8)]> {
    match name {
        // Git's `isspace` leaves out vertical tab and form feed.
        "space" => Some(&[(b'\t', b'\n'), (b'\r', b'\r'), (b' ', b' ')]),
        "word" => None,
        name => posix_class(name),
    }
}

/// Go's `path.Clean`.
fn clean(path: &str) -> String {
    let rooted = path.starts_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." if segments.last().is_some_and(|last| *last != "..") => {
                segments.pop();
            }
            ".." if rooted => {}
            segment => segments.push(segment),
        }
    }
    match (rooted, segments.join("/")) {
        (true, path) => format!("/{path}"),
        (false, path) if path.is_empty() => ".".to_owned(),
        (false, path) => path,
    }
}

/// One line as `ignorefile.ReadAll` and then `patternmatcher.New` read it.
fn docker_rule(line: &str) -> Result<Option<Rule>, String> {
    let (excepted, pattern) = match line.strip_prefix('!') {
        Some(pattern) => ("!", pattern.trim()),
        None => ("", line),
    };
    let mut pattern = pattern.to_owned();
    if !pattern.is_empty() {
        pattern = clean(&pattern);
        if pattern.len() > 1 && pattern.starts_with('/') {
            pattern.remove(0);
        }
    }
    // `New` trims and cleans the result again before it reads a leading `!`, so `!/` is a bare
    // `!`, `/ x` is `x` and `/!x` is an exception.
    let pattern = format!("{excepted}{pattern}");
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Ok(None);
    }
    let pattern = clean(pattern);
    Ok(Some(match pattern.strip_prefix('!') {
        Some("") => return Err("illegal exclusion pattern: \"!\"".to_owned()),
        Some(pattern) => include_matcher(DockerMatcher::new(pattern)?).inherit(),
        None => exclude_matcher(DockerMatcher::new(&pattern)?).inherit(),
    }))
}

enum DockerToken {
    Char(char),
    /// One character other than `/`.
    Any,
    Class(Class),
    /// Zero or more characters other than `/`.
    Star,
    /// Zero or more characters other than a line feed, Go's `.*`.
    StarAll,
    /// Starts the optional group `(.*/)?`, whose body is the next token.
    GroupStart,
    GroupBody,
}

/// How a pattern matches, with the string fast paths of moby/patternmatcher: they also match a
/// line feed, which its regular expressions do not.
enum DockerPattern {
    Exact(String),
    Prefix(String),
    Suffix(String),
    Tokens(Vec<DockerToken>),
}

struct DockerMatcher {
    pattern: DockerPattern,
    /// The folder the pattern starts with, when it has no wildcards before a last `/*` or `/**`.
    folder: Option<String>,
    /// Whether the pattern ends in `/**`, which matches at any depth.
    deep: bool,
}

impl DockerMatcher {
    fn new(pattern: &str) -> Result<Self, String> {
        // One of the two only: `d/*/**` starts with `d/*`, since `d/x` may hold a match.
        let folder = pattern
            .strip_suffix("/**")
            .or_else(|| pattern.strip_suffix("/*"))
            .unwrap_or(pattern);
        Ok(Self {
            pattern: docker_pattern(pattern)?,
            folder: (!folder.contains(['*', '[', ']', '?', '^', '\\'])).then(|| folder.to_owned()),
            deep: pattern.ends_with("/**"),
        })
    }
}

impl PathMatcher for DockerMatcher {
    fn matches(&self, path: &str, _: bool) -> bool {
        self.pattern.matches(path)
    }

    /// BuildKit skips a folder only when the pattern starts with other names.
    fn matches_below(&self, directory: &str) -> bool {
        let is_in = |path: &str, folder: &str| {
            path.strip_prefix(folder)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        self.folder.as_deref().is_none_or(|folder| {
            directory.is_empty()
                || is_in(folder, directory)
                || (self.deep && is_in(directory, folder))
        })
    }
}

impl DockerPattern {
    fn matches(&self, path: &str) -> bool {
        match self {
            Self::Exact(pattern) => path == pattern,
            Self::Prefix(prefix) => path.starts_with(prefix),
            // `**/foo` also matches `foo`.
            Self::Suffix(suffix) => {
                path.ends_with(suffix) || suffix.strip_prefix('/').is_some_and(|name| path == name)
            }
            Self::Tokens(tokens) => match_docker_tokens(tokens, path),
        }
    }
}

/// `Pattern.compile` of moby/patternmatcher, with tokens in place of its regular expression.
fn docker_pattern(pattern: &str) -> Result<DockerPattern, String> {
    enum Kind {
        Exact,
        Prefix,
        Suffix,
        Tokens,
    }
    let chars: Vec<char> = pattern.chars().collect();
    if go_match_syntax(&chars).is_err() {
        return Err("syntax error in pattern".to_owned());
    }
    let mut kind = Kind::Exact;
    let mut tokens = Vec::new();
    // `text/scanner` skips a leading BOM; the string fast paths keep it.
    let start = usize::from(chars.first() == Some(&'\u{feff}'));
    let mut i = start;
    while i < chars.len() {
        let char = chars[i];
        let first = i == start;
        i += 1;
        match char {
            '*' if chars.get(i) == Some(&'*') => {
                i += 1;
                if chars.get(i) == Some(&'/') {
                    i += 1;
                }
                if i < chars.len() {
                    tokens.extend([DockerToken::GroupStart, DockerToken::GroupBody]);
                    kind = Kind::Tokens;
                } else if matches!(kind, Kind::Exact) {
                    kind = Kind::Prefix;
                } else {
                    tokens.push(DockerToken::StarAll);
                    kind = Kind::Tokens;
                }
                if first {
                    kind = Kind::Suffix;
                }
                continue;
            }
            '*' => tokens.push(DockerToken::Star),
            '?' => tokens.push(DockerToken::Any),
            '\\' => {
                let Some(&escaped) = chars.get(i) else {
                    return Err(
                        "a trailing backslash is regular expression syntax in Docker; \
                         escape it as \"\\\\\" to match a literal backslash"
                            .to_owned(),
                    );
                };
                i += 1;
                tokens.push(DockerToken::Char(docker_escape(escaped)?));
            }
            '[' => {
                let (class, end) = docker_class(&chars, i - 1)?;
                tokens.push(DockerToken::Class(class));
                i = end + 1;
            }
            ']' => tokens.push(DockerToken::Char(char)),
            '^' => {
                return Err(
                    "\"^\" outside a bracket class is regular expression syntax in Docker; \
                     escape it as \"\\^\" to match it literally"
                        .to_owned(),
                );
            }
            char => {
                tokens.push(DockerToken::Char(char));
                continue;
            }
        }
        kind = Kind::Tokens;
    }
    Ok(match kind {
        Kind::Exact => DockerPattern::Exact(pattern.to_owned()),
        Kind::Prefix => DockerPattern::Prefix(chars[..chars.len() - 2].iter().collect()),
        Kind::Suffix => DockerPattern::Suffix(chars[2..].iter().collect()),
        Kind::Tokens => DockerPattern::Tokens(tokens),
    })
}

/// The character that a backslash escapes. Before a letter or digit it is Go regular expression
/// syntax, such as `\d`, and before a character that is not ASCII Go rejects it.
fn docker_escape(char: char) -> Result<char, String> {
    if char.is_ascii_alphanumeric() {
        Err(format!(
            "\"\\{char}\" is regular expression syntax in Docker, not an escaped \"{char}\"; \
             write \"{char}\" without the backslash to match it literally"
        ))
    } else if !char.is_ascii() {
        Err(format!(
            "\"\\{char}\" is not a valid escape in Docker; \
             write \"{char}\" without the backslash to match it literally"
        ))
    } else {
        Ok(char)
    }
}

const ASCII: &[(u8, u8)] = &[(0x00, 0x7f)];

const DOCKER_CLASSES: &str = "alnum, alpha, ascii, blank, cntrl, digit, graph, lower, print, \
     punct, space, upper, word, xdigit";

/// The class that opens at `open`, as Go's regular expressions read it, and the index of its
/// closing `]`.
fn docker_class(chars: &[char], open: usize) -> Result<(Class, usize), String> {
    // A member and the index after it.
    let member = |i: usize| match chars.get(i) {
        Some(char @ ('*' | '?')) => Err(format!(
            "\"{char}\" inside a bracket class is regular expression syntax in Docker; \
             escape it as \"\\{char}\" to match it literally"
        )),
        Some('\\') => match chars.get(i + 1) {
            Some(&escaped) => Ok((docker_escape(escaped)?, i + 2)),
            None => Err("missing closing ]".to_owned()),
        },
        Some(&char) => Ok((char, i + 1)),
        None => Err("missing closing ]".to_owned()),
    };
    let mut i = open + 1;
    let negated = chars.get(i) == Some(&'^');
    if negated {
        i += 1;
    }
    let mut ranges = Vec::new();
    let mut first = true;
    loop {
        if chars.get(i) == Some(&']') && !first {
            return Ok((Class { ranges, negated }, i));
        }
        first = false;
        if chars.get(i) == Some(&'[')
            && chars.get(i + 1) == Some(&':')
            && let Some(close) = chars[i + 2..]
                .windows(2)
                .position(|pair| pair == [':', ']'])
        {
            let name = String::from_iter(&chars[i + 2..i + 2 + close]);
            let members = match name.strip_prefix('^').unwrap_or(&name) {
                "ascii" => Some(ASCII),
                name => posix_class(name),
            };
            let Some(members) = members else {
                return Err(format!(
                    "unknown character class \"[:{name}:]\"; the supported names are {DOCKER_CLASSES}"
                ));
            };
            if name.starts_with('^') {
                ranges.extend(complement(members));
            } else {
                ranges.extend(members.iter().map(|&(from, to)| (from.into(), to.into())));
            }
            i += close + 4;
            continue;
        }
        let (from, after) = member(i)?;
        i = after;
        let mut to = from;
        if chars.get(i) == Some(&'-') && chars.get(i + 1).is_some_and(|next| *next != ']') {
            (to, i) = member(i + 1)?;
            if to < from {
                return Err("invalid character class range".to_owned());
            }
        }
        ranges.push((from, to));
    }
}

/// What sorted, separate ASCII ranges leave out.
fn complement(ranges: &[(u8, u8)]) -> Vec<(char, char)> {
    let mut left_out = Vec::new();
    let mut next = 0;
    for &(from, to) in ranges {
        if from > next {
            left_out.push((next.into(), (from - 1).into()));
        }
        next = to + 1;
    }
    left_out.push((next.into(), char::MAX));
    left_out
}

/// Runs every live state at once, so a match costs path length times token count. A path is matched
/// once per ancestor, which adds a depth factor.
fn match_docker_tokens(tokens: &[DockerToken], path: &str) -> bool {
    struct Live {
        states: Vec<usize>,
        seen: Vec<bool>,
    }
    impl Live {
        fn new(tokens: &[DockerToken]) -> Self {
            Self {
                states: Vec::new(),
                seen: vec![false; tokens.len() + 1],
            }
        }

        // Tokens that match nothing lead only forward, so this ends.
        fn add(&mut self, tokens: &[DockerToken], state: usize) {
            let mut pending = vec![state];
            while let Some(state) = pending.pop() {
                if std::mem::replace(&mut self.seen[state], true) {
                    continue;
                }
                self.states.push(state);
                match tokens.get(state) {
                    Some(DockerToken::Star | DockerToken::StarAll) => pending.push(state + 1),
                    Some(DockerToken::GroupStart) => pending.extend([state + 2, state + 1]),
                    _ => {}
                }
            }
        }

        fn clear(&mut self) {
            for state in self.states.drain(..) {
                self.seen[state] = false;
            }
        }
    }

    let mut current = Live::new(tokens);
    let mut next = Live::new(tokens);
    current.add(tokens, 0);
    for char in path.chars() {
        for &state in &current.states {
            let (stays, moves) = match tokens.get(state) {
                Some(DockerToken::Char(expected)) => (false, *expected == char),
                Some(DockerToken::Any) => (false, char != '/'),
                Some(DockerToken::Class(class)) => (false, class.matches(char)),
                Some(DockerToken::Star) => (char != '/', false),
                Some(DockerToken::StarAll) => (char != '\n', false),
                Some(DockerToken::GroupBody) => (char != '\n', char == '/'),
                Some(DockerToken::GroupStart) | None => (false, false),
            };
            if stays {
                next.add(tokens, state);
            }
            if moves {
                next.add(tokens, state + 1);
            }
        }
        if next.states.is_empty() {
            return false;
        }
        std::mem::swap(&mut current, &mut next);
        next.clear();
    }
    current.seen[tokens.len()]
}

struct BadSyntax;

/// Go's `filepath.Match(pattern, ".")`, which `PatternMatcher` rejects bad syntax with. It checks
/// only the chunks it reaches before a mismatch.
fn go_match_syntax(pattern: &[char]) -> Result<(), BadSyntax> {
    let mut name: &[char] = &['.'];
    let mut rest = pattern;
    'pattern: while !rest.is_empty() {
        let stars = rest.iter().take_while(|char| **char == '*').count();
        rest = &rest[stars..];
        let mut end = 0;
        let mut in_range = false;
        while end < rest.len() {
            match rest[end] {
                '\\' if end + 1 < rest.len() => end += 1,
                '[' => in_range = true,
                ']' => in_range = false,
                '*' if !in_range => break,
                _ => {}
            }
            end += 1;
        }
        let chunk;
        (chunk, rest) = rest.split_at(end);
        if stars > 0 && chunk.is_empty() {
            return Ok(());
        }
        if let Some(matched) = go_match_chunk(chunk, name)?
            && (matched == name.len() || !rest.is_empty())
        {
            name = &name[matched..];
            continue;
        }
        if stars > 0 {
            for skipped in 1..=name.len() {
                let after = &name[skipped..];
                if let Some(matched) = go_match_chunk(chunk, after)?
                    && (matched == after.len() || !rest.is_empty())
                {
                    name = &after[matched..];
                    continue 'pattern;
                }
            }
        }
        return Ok(());
    }
    Ok(())
}

/// How much of `name` a chunk without `*` matches, or `None` on a mismatch. A mismatch still reads
/// the rest of the chunk's syntax.
fn go_match_chunk(chunk: &[char], name: &[char]) -> Result<Option<usize>, BadSyntax> {
    // A class member, which more of the chunk must follow, and the index after it.
    let member = |mut at: usize| {
        if matches!(chunk.get(at), None | Some('-' | ']')) {
            return Err(BadSyntax);
        }
        if chunk[at] == '\\' {
            at += 1;
        }
        if at + 1 < chunk.len() {
            Ok((chunk[at], at + 1))
        } else {
            Err(BadSyntax)
        }
    };
    let mut names = name.iter();
    let mut failed = false;
    let mut c = 0;
    while c < chunk.len() {
        // The character to match, until something does not.
        let char = if failed { None } else { names.next().copied() };
        let matched = match chunk[c] {
            '[' => {
                c += 1;
                let negated = chunk.get(c) == Some(&'^');
                if negated {
                    c += 1;
                }
                let mut matched = false;
                let mut first = true;
                while first || chunk.get(c) != Some(&']') {
                    first = false;
                    let (from, after) = member(c)?;
                    c = after;
                    let mut to = from;
                    if chunk[c] == '-' {
                        (to, c) = member(c + 1)?;
                    }
                    matched |= char.is_some_and(|char| from <= char && char <= to);
                }
                matched != negated
            }
            '?' => char != Some('/'),
            '\\' => {
                c += 1;
                char.as_ref() == Some(chunk.get(c).ok_or(BadSyntax)?)
            }
            expected => char == Some(expected),
        };
        c += 1;
        failed |= char.is_none() || !matched;
    }
    Ok((!failed).then(|| name.len() - names.len()))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// The tables write a directory with a trailing `/`, which only this reads.
    fn excludes(filter: &PathFilter, path: &str) -> bool {
        match path.strip_suffix('/') {
            Some(directory) => filter.excludes(directory, true),
            None => filter.excludes(path, false),
        }
    }

    fn assert_ignores(filter: &PathFilter, source: &str, ignored: &[&str], kept: &[&str]) {
        for path in ignored {
            assert!(
                excludes(filter, path),
                "expected {source:?} to ignore {path:?}"
            );
        }
        for path in kept {
            assert!(
                !excludes(filter, path),
                "expected {source:?} to keep {path:?}"
            );
        }
    }

    // The tables below are those of Effect's `IgnoreFile.test.ts`, which took them from
    // `git check-ignore` and from moby/patternmatcher.
    type Case = (
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
    );

    #[rustfmt::skip]
    const GIT: &[Case] = &[
        ("node_modules\n!node_modules/keep.txt\n", &["node_modules/", "node_modules/keep.txt"], &[]),
        ("d/x\n!/d\n", &["d/x"], &["d/"]),
        ("/*\n!/foo\n/foo/*\n!/foo/bar\n", &["a", "foo/baz"], &["foo/", "foo/bar/", "foo/bar/x"]),
        ("hello.*\n", &["hello.c", "a/hello.c"], &[]),
        ("/hello.*\n", &["hello.c"], &["a/hello.c"]),
        ("doc/frotz/\n", &["doc/frotz/"], &["a/doc/frotz/"]),
        ("frotz/\n", &["a/frotz/"], &["b/frotz"]),
        ("foo/*\n", &["foo/bar"], &["foo/", "a/foo/bar"]),
        ("abc/**\n", &["abc/x"], &["abc/"]),
        ("**/foo\n", &["foo", "a/b/foo"], &[]),
        ("a/**/b\n", &["a/b", "a/x/y/b"], &[]),
        ("a**b\n", &["axb"], &["ax/b"]),
        ("#x\n\\#y\n\\!z\n", &["#y", "!z"], &["#x"]),
        ("a\\ \nb \n", &["a ", "b"], &["a", "b "]),
        ("{a,b}\n", &["{a,b}"], &["a"]),
        ("[!a]\n", &["b"], &["a"]),
        ("c\\\n", &[], &["c", "c\\"]),
        ("\u{feff}bom\r\ncrlf\r\n", &["bom", "crlf"], &[]),
        ("./foo\na//b\n[ab\n", &[], &["foo", "a/b", "[ab"]),
        ("*\n", &[".env"], &[]),
        ("[[:word:]]\n", &[], &["_"]),
        ("[[:toString:]]\n", &[], &["t"]),
        // Where Effect differs from Git: a `/` in a class, and characters rather than bytes.
        ("[x/]y\n", &[], &["xy"]),
        ("?\n", &["é"], &[]),
        ("[!a]x\n", &["éx"], &[]),
    ];

    #[test]
    fn gitignore_reads_lines_as_git_does() {
        for (source, ignored, kept) in GIT {
            assert_ignores(&gitignore(source), source, ignored, kept);
        }
    }

    #[test]
    fn a_nested_gitignore_applies_below_its_directory() -> Result<(), PathFilterError> {
        let source = "sub\n*.txt\n";
        let filter = gitignore_in("sub", source)?;
        assert_ignores(
            &filter,
            source,
            &["sub/a.txt", "sub/sub"],
            &["a.txt", "sub/"],
        );
        assert_ignores(&gitignore_in("[a]", "x\n")?, "x\n", &["[a]/x"], &["a/x"]);

        let nested = gitignore_in("arch/foo/kernel", "!/vmlinux*\n")?;
        assert_ignores(
            &gitignore("vmlinux*\n").concat(nested)?,
            "vmlinux*",
            &[
                "vmlinux.o",
                "arch/vmlinux.o",
                "arch/foo/kernel/sub/vmlinux.x",
            ],
            &["arch/foo/kernel/vmlinux.lds"],
        );

        for scope in ["a//b", "./a", "a/.."] {
            assert!(gitignore_in(scope, "x\n").is_err(), "{scope}");
        }
        assert!(gitignore_in("..", "").is_err());
        Ok(())
    }

    const WHEEL: &str = "dist/proxy.py-2.4.0rc3.dev36+g08acad9-py3-none-any.whl";

    #[rustfmt::skip]
    const DOCKER_REFERENCE: &[(&str, &str, bool)] = &[
        ("**", "file", true),
        ("**", "file/", true),
        ("**/", "file", true),
        ("**/", "file/", true),
        ("**", "dir/file", true),
        ("**/", "dir/file", true),
        ("**", "dir/file/", true),
        ("**/", "dir/file/", true),
        ("**/**", "dir/file", true),
        ("**/**", "dir/file/", true),
        ("dir/**", "dir/file", true),
        ("dir/**", "dir/file/", true),
        ("dir/**", "dir/dir2/file", true),
        ("dir/**", "dir/dir2/file/", true),
        ("**/dir", "dir", true),
        ("**/dir", "dir/file", true),
        ("**/dir2/*", "dir/dir2/file", true),
        ("**/dir2/*", "dir/dir2/file/", true),
        ("**/dir2/**", "dir/dir2/dir3/file", true),
        ("**/dir2/**", "dir/dir2/dir3/file/", true),
        ("**file", "file", true),
        ("**file", "dir/file", true),
        ("**/file", "dir/file", true),
        ("**file", "dir/dir/file", true),
        ("**/file", "dir/dir/file", true),
        ("**/file*", "dir/dir/file", true),
        ("**/file*", "dir/dir/file.txt", true),
        ("**/file*txt", "dir/dir/file.txt", true),
        ("**/file*.txt", "dir/dir/file.txt", true),
        ("**/file*.txt*", "dir/dir/file.txt", true),
        ("**/**/*.txt", "dir/dir/file.txt", true),
        ("**/**/*.txt2", "dir/dir/file.txt", false),
        ("**/*.txt", "file.txt", true),
        ("**/**/*.txt", "file.txt", true),
        ("a**/*.txt", "a/file.txt", true),
        ("a**/*.txt", "a/dir/file.txt", true),
        ("a**/*.txt", "a/dir/dir/file.txt", true),
        ("a/*.txt", "a/dir/file.txt", false),
        ("a/*.txt", "a/file.txt", true),
        ("a/*.txt**", "a/file.txt", true),
        ("a[b-d]e", "ae", false),
        ("a[b-d]e", "ace", true),
        ("a[b-d]e", "aae", false),
        ("a[^b-d]e", "aze", true),
        (".*", ".foo", true),
        (".*", "foo", false),
        ("abc.def", "abcdef", false),
        ("abc.def", "abc.def", true),
        ("abc.def", "abcZdef", false),
        ("abc?def", "abcZdef", true),
        ("abc?def", "abcdef", false),
        ("a\\\\", "a\\", true),
        ("**/foo/bar", "foo/bar", true),
        ("**/foo/bar", "dir/foo/bar", true),
        ("**/foo/bar", "dir/dir2/foo/bar", true),
        ("abc/**", "abc", false),
        ("abc/**", "abc/def", true),
        ("abc/**", "abc/def/ghi", true),
        ("**/.foo", ".foo", true),
        ("**/.foo", "bar.foo", false),
        ("a(b)c/def", "a(b)c/def", true),
        ("a(b)c/def", "a(b)c/xyz", false),
        ("a.|)$(}+{bc", "a.|)$(}+{bc", true),
        (WHEEL, WHEEL, true),
        ("dist/*.whl", WHEEL, true),
        ("**\n!util/docker/web", "util/docker/web/foo", false),
        ("**\n!util/docker/web\nutil/docker/web/foo", "util/docker/web/foo", true),
        ("**\n!dist/proxy.py-2.4.0rc3.dev36+g08acad9-py3-none-any.whl", WHEEL, false),
        ("**\n!dist/*.whl", WHEEL, false),
        ("abc", "abc", true),
        ("*", "abc", true),
        ("*c", "abc", true),
        ("a*", "a", true),
        ("a*", "abc", true),
        ("a*", "ab/c", true),
        ("a*/b", "abc/b", true),
        ("a*/b", "a/c/b", false),
        ("a*b*c*d*e*/f", "axbxcxdxe/f", true),
        ("a*b*c*d*e*/f", "axbxcxdxexxx/f", true),
        ("a*b*c*d*e*/f", "axbxcxdxe/xxx/f", false),
        ("a*b*c*d*e*/f", "axbxcxdxexxx/fff", false),
        ("a*b?c*x", "abxbbxdbxebxczzx", true),
        ("a*b?c*x", "abxbbxdbxebxczzy", false),
        ("ab[c]", "abc", true),
        ("ab[b-d]", "abc", true),
        ("ab[e-g]", "abc", false),
        ("ab[^c]", "abc", false),
        ("ab[^b-d]", "abc", false),
        ("ab[^e-g]", "abc", true),
        ("a\\*b", "a*b", true),
        ("a\\*b", "ab", false),
        ("a?b", "a☺b", true),
        ("a[^a]b", "a☺b", true),
        ("a???b", "a☺b", false),
        ("a[^a][^a][^a]b", "a☺b", false),
        ("[a-ζ]*", "α", true),
        ("*[a-ζ]", "A", false),
        ("a?b", "a/b", false),
        ("a*b", "a/b", false),
        ("[\\]a]", "]", true),
        ("[\\-]", "-", true),
        ("[x\\-]", "x", true),
        ("[x\\-]", "-", true),
        ("[x\\-]", "z", false),
        ("[\\-x]", "x", true),
        ("[\\-x]", "-", true),
        ("[\\-x]", "a", false),
        ("*x", "xxx", true),
    ];

    #[rustfmt::skip]
    const DOCKER: &[Case] = &[
        ("d/x\n!/d\n", &["d/x"], &["d/"]),
        (
            "node_modules\n!node_modules/keep.txt\n",
            &["node_modules/", "node_modules/x"],
            &["node_modules/keep.txt"],
        ),
        ("*.md\n!README*.md\nREADME-secret.md\n", &["x.md", "README-secret.md"], &["README.md"]),
        ("*.md\nREADME-secret.md\n!README*.md\n", &["x.md"], &["README.md", "README-secret.md"]),
        ("temp?\n", &["tempa"], &["a/tempa"]),
        ("*/temp*\n", &["a/temp1"], &["temp1", "a/b/temp1"]),
        ("d\n!d/keep\nd\n", &["d/", "d/x"], &["d/keep"]),
        (
            "node_modules\n!node_modules/keep\n**/node_modules\n",
            &["node_modules/x"],
            &["node_modules/keep"],
        ),
        ("a\n!a\na\n", &["a/", "a/x"], &[]),
        ("#x\n  #y\n\\#z\n", &["#y", "#z"], &["#x"]),
        ("\u{feff}bom\r\ncrlf\r\n", &["bom", "crlf"], &[]),
        ("./a\n/b\nc/\nd/../e\n.\n", &["a", "b", "c", "e"], &["d", "x"]),
        ("*\n!  keep\n", &["other"], &["keep"]),
        ("[!a]x\n", &["ax", "!x"], &["bx"]),
        ("{a,b}\n", &["{a,b}"], &["a"]),
        ("*\n", &[".env"], &[]),
        ("?\n", &["😀"], &[]),
        ("a**/b\n", &["a\r/b"], &["a\n/b"]),
        ("**\n", &["a\nb"], &[]),
        ("**file\n", &["a\nfile", "dir/xfile"], &[]),
        ("**file*\n", &[], &["dir/xfile"]),
        ("[[:digit:]]\n[[:word:]]x\n", &["7", "_x"], &[]),
    ];

    #[test]
    fn dockerignore_matches_as_moby_does() -> Result<(), ParseError> {
        for (source, path, ignored) in DOCKER_REFERENCE {
            let filter = dockerignore(source)?;
            assert_eq!(excludes(&filter, path), *ignored, "{source:?} on {path:?}");
        }
        for (source, ignored, kept) in DOCKER {
            assert_ignores(&dockerignore(source)?, source, ignored, kept);
        }
        Ok(())
    }

    #[test]
    fn dockerignore_fails_where_docker_does_or_reads_a_regular_expression() {
        let rejected = [
            "!", "[", "[^", "[^bc", "a[", "a\\", "[]a]", "[-]", "[x-]", "[-x]", "[a-b-c]",
        ];
        let leaks = [
            "\\d",
            "a^b*",
            "[*]",
            "[?]",
            "a*\\",
            "[[:foo:]]",
            "[[:toString:]]",
        ];
        for source in rejected.into_iter().chain(leaks) {
            assert!(dockerignore(source).is_err(), "expected {source:?} to fail");
        }
        let error = dockerignore("ok\n\n[\n").unwrap_err();
        assert_eq!((error.line, error.pattern.as_str()), (3, "["));
    }

    #[test]
    fn dockerignore_is_linear_on_hostile_lines() -> Result<(), ParseError> {
        let start = Instant::now();
        dockerignore(&format!("x{}y", " ".repeat(40_000)))?;
        let filter = dockerignore(&format!("{}b", "*a".repeat(30)))?;
        assert!(!filter.excludes("a".repeat(5_000), false));
        assert!(start.elapsed() < Duration::from_millis(500));
        Ok(())
    }
}
