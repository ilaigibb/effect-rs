//! The engine behind globs and path filters, Effect's `internal/glob.ts`: every expanded pattern's
//! segments laid out in one list, where a match state is an index into it.

use std::collections::HashMap;
use std::iter;

const MAX_EXPANSIONS: u64 = 10_000;
const MAX_EXPANDED_LENGTH: u64 = 1 << 22;
const MAX_BRACE_DEPTH: usize = 64;

#[derive(Clone, PartialEq)]
pub(crate) enum Token {
    Char(char),
    Any,
    Star,
    Class(Class),
}

#[derive(Clone, PartialEq)]
pub(crate) struct Class {
    /// Inclusive. A range whose ends are swapped holds nothing.
    pub(crate) ranges: Vec<(char, char)>,
    pub(crate) negated: bool,
}

impl Class {
    pub(crate) fn matches(&self, char: char) -> bool {
        self.ranges
            .iter()
            .any(|&(from, to)| from <= char && char <= to)
            != self.negated
    }
}

#[derive(Clone)]
pub(crate) enum Node {
    Globstar,
    Literal(String),
    Wildcard(Wildcard),
    /// Ends one expanded pattern.
    End {
        directory_only: bool,
    },
}

#[derive(Clone)]
pub(crate) struct Wildcard {
    tokens: Vec<Token>,
    leading_dot: bool,
    /// Set when the segment is `prefix*suffix`, which needs no backtracking.
    affixes: Option<(String, String)>,
}

impl Node {
    /// A segment from its tokens: a literal unless one of them is a wildcard.
    pub(crate) fn segment(tokens: Vec<Token>) -> Self {
        let literal: Option<String> = tokens
            .iter()
            .map(|token| match token {
                Token::Char(char) => Some(*char),
                _ => None,
            })
            .collect();
        match literal {
            Some(literal) => Self::Literal(literal),
            None => Self::Wildcard(Wildcard {
                leading_dot: tokens.first() == Some(&Token::Char('.')),
                affixes: affixes(&tokens),
                tokens,
            }),
        }
    }
}

fn affixes(tokens: &[Token]) -> Option<(String, String)> {
    let mut prefix = String::new();
    let mut suffix: Option<String> = None;
    for token in tokens {
        match token {
            Token::Star if suffix.is_none() => suffix = Some(String::new()),
            Token::Char(char) => suffix.as_mut().unwrap_or(&mut prefix).push(*char),
            _ => return None,
        }
    }
    suffix.map(|suffix| (prefix, suffix))
}

impl Wildcard {
    // Backtracks only to the last `*`, which bounds the retries by tokens times characters.
    fn matches(&self, name: &str, dot: bool) -> bool {
        if name == "." || name == ".." || (name.starts_with('.') && !dot && !self.leading_dot) {
            return false;
        }
        if let Some((prefix, suffix)) = &self.affixes {
            return name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix.as_str())
                && name.ends_with(suffix.as_str());
        }
        let mut rest = name.chars();
        let mut token = 0;
        let mut star = None;
        loop {
            if self.tokens.get(token) == Some(&Token::Star) {
                token += 1;
                star = Some((token, rest.clone()));
                continue;
            }
            let Some(char) = rest.next() else {
                return token == self.tokens.len();
            };
            let matched = match self.tokens.get(token) {
                Some(Token::Char(expected)) => *expected == char,
                Some(Token::Any) => true,
                Some(Token::Class(class)) => class.matches(char),
                Some(Token::Star) | None => false,
            };
            if matched {
                token += 1;
            } else if let Some((after_star, resume)) = &mut star {
                resume.next();
                token = *after_star;
                rest = resume.clone();
            } else {
                return false;
            }
        }
    }
}

/// A set of indexes into an [`Automaton`]'s nodes. Up to 64 nodes it allocates nothing.
#[derive(Clone, Default)]
pub(crate) struct States {
    first: u64,
    rest: Vec<u64>,
}

impl States {
    fn for_nodes(nodes: usize) -> Self {
        Self {
            first: 0,
            rest: vec![0; nodes.saturating_sub(1) / 64],
        }
    }

    fn insert(&mut self, state: usize) {
        let word = match state / 64 {
            0 => &mut self.first,
            word => &mut self.rest[word - 1],
        };
        *word |= 1 << (state % 64);
    }

    fn iter(&self) -> impl Iterator<Item = usize> {
        iter::once(self.first)
            .chain(self.rest.iter().copied())
            .enumerate()
            .flat_map(|(word, mut bits)| {
                iter::from_fn(move || {
                    let bit = (bits != 0).then(|| bits.trailing_zeros() as usize)?;
                    bits &= bits - 1;
                    Some(word * 64 + bit)
                })
            })
    }
}

#[derive(Clone)]
pub(crate) struct Automaton {
    nodes: Vec<Node>,
    initial: States,
}

pub(crate) struct AbsolutePattern {
    /// `/`, or a drive such as `C:/`.
    pub(crate) root: String,
    /// Matches paths relative to `root`.
    pub(crate) below: Automaton,
    pub(crate) matches_root: bool,
}

impl Automaton {
    pub(crate) fn compile(pattern: &str) -> Self {
        Self::from_expansions(&expand_braces(pattern))
    }

    /// Compiles a pattern that names one path segment per entry below a root, or `None` when an
    /// expansion is absolute or has a `..` segment or an escaped `/`.
    pub(crate) fn compile_relative(pattern: &str) -> Option<Self> {
        let expansions = expand_braces(pattern);
        expansions
            .iter()
            .all(|expanded| !is_absolute(expanded) && names_segments(expanded))
            .then(|| Self::from_expansions(&expansions))
    }

    /// Compiles an absolute pattern to match the paths below its root, or answers `None` when it is
    /// relative or UNC, or has a `..` segment or an escaped `/`.
    pub(crate) fn compile_absolute(pattern: &str) -> Option<AbsolutePattern> {
        if !is_absolute(pattern) || is_unc(pattern) {
            return None;
        }
        let expansions = expand_braces(pattern);
        if !expansions.iter().all(|expanded| names_segments(expanded)) {
            return None;
        }
        let root = if pattern.starts_with('/') {
            "/"
        } else {
            &pattern[..3]
        };
        let whole = Self::from_expansions(&expansions);
        let below = whole.step(
            &whole.initial,
            root.strip_prefix('/').unwrap_or(root),
            false,
        );
        Some(AbsolutePattern {
            root: root.to_owned(),
            matches_root: whole.accepts(&below, true),
            below: Self::from_nodes(whole.nodes, below.iter()),
        })
    }

    fn from_expansions(expansions: &[String]) -> Self {
        let mut nodes = Vec::new();
        let mut starts = Vec::new();
        for expanded in expansions {
            let start = nodes.len();
            if compile_pattern(expanded, &mut nodes) {
                starts.push(start);
            }
        }
        Self::from_nodes(nodes, starts)
    }

    pub(crate) fn from_nodes(nodes: Vec<Node>, starts: impl IntoIterator<Item = usize>) -> Self {
        let mut automaton = Self {
            initial: States::for_nodes(nodes.len()),
            nodes,
        };
        for start in starts {
            enter(&automaton.nodes, &mut automaton.initial, start);
        }
        automaton
    }

    pub(crate) fn initial(&self) -> &States {
        &self.initial
    }

    /// The states after the segment `name`.
    pub(crate) fn step(&self, states: &States, name: &str, dot: bool) -> States {
        let mut next = States::for_nodes(self.nodes.len());
        // Only a literal segment can name the root of an absolute path.
        let root = is_root(name);
        let hidden = name == "." || name == ".." || (name.starts_with('.') && !dot);
        for state in states.iter() {
            match &self.nodes[state] {
                Node::Globstar if !root && !hidden => enter(&self.nodes, &mut next, state),
                Node::Literal(literal) if literal == name => {
                    enter(&self.nodes, &mut next, state + 1);
                }
                Node::Wildcard(wildcard) if !root && wildcard.matches(name, dot) => {
                    enter(&self.nodes, &mut next, state + 1);
                }
                _ => {}
            }
        }
        next
    }

    /// [`step`](Self::step), but only through segments that name one, never through `**`.
    pub(crate) fn step_by_name(&self, states: &States, name: &str, dot: bool) -> States {
        let mut named = States::for_nodes(self.nodes.len());
        states
            .iter()
            .filter(|state| !matches!(self.nodes[*state], Node::Globstar))
            .for_each(|state| named.insert(state));
        self.step(&named, name, dot)
    }

    /// Whether a longer path may still match.
    pub(crate) fn goes_on(&self, states: &States) -> bool {
        states
            .iter()
            .any(|state| !matches!(self.nodes[state], Node::End { .. }))
    }

    /// The only segments a longer path can go on with, or `None` when a wildcard may match any.
    pub(crate) fn next_names(&self, states: &States) -> Option<Vec<String>> {
        states
            .iter()
            .filter_map(|state| match &self.nodes[state] {
                Node::Literal(name) => Some(Some(name.clone())),
                Node::End { .. } => None,
                Node::Globstar | Node::Wildcard(_) => Some(None),
            })
            .collect()
    }

    pub(crate) fn accepts(&self, states: &States, directory: bool) -> bool {
        states.iter().any(|state| match self.nodes[state] {
            Node::End { directory_only } => directory || !directory_only,
            _ => false,
        })
    }

    pub(crate) fn is_match(&self, path: &str, dot: bool) -> bool {
        if path.is_empty() || is_unc(path) {
            return false;
        }
        let (segments, directory) = normalize(path, path.split('/').collect());
        let mut segments = segments.into_iter();
        let Some(first) = segments.next() else {
            return false;
        };
        let states = segments.fold(self.step(&self.initial, first, dot), |states, name| {
            self.step(&states, name, dot)
        });
        self.accepts(&states, directory)
    }
}

// `**` also matches zero segments, so what follows it is reached with it.
fn enter(nodes: &[Node], states: &mut States, mut state: usize) {
    states.insert(state);
    while matches!(nodes[state], Node::Globstar) {
        state += 1;
        states.insert(state);
    }
}

// Rejects UNC paths rather than collapsing them into local absolute ones.
fn is_unc(path: &str) -> bool {
    path.strip_prefix("//")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
}

fn is_drive(segment: &str) -> bool {
    matches!(segment.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

/// Whether a segment is the root of an absolute path: `""`, or a drive such as `C:/`.
fn is_root(name: &str) -> bool {
    name.is_empty() || name.strip_suffix('/').is_some_and(is_drive)
}

fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || path.get(..3).is_some_and(is_root)
}

/// The segments of `source`, given split at `/`, and whether it names a directory. An absolute
/// root and a lone `.` are segments of their own.
fn normalize<'a>(source: &'a str, raw: Vec<&'a str>) -> (Vec<&'a str>, bool) {
    let mut segments = Vec::with_capacity(raw.len());
    let mut rest = raw.as_slice();
    if let [first, tail @ ..] = rest
        && !tail.is_empty()
        && (first.is_empty() || is_drive(first))
    {
        segments.push(if first.is_empty() { "" } else { &source[..3] });
        rest = tail;
    }
    let mut directory = false;
    for (index, segment) in rest.iter().enumerate() {
        if segment.is_empty() || *segment == "." {
            directory = index == rest.len() - 1 && !segments.is_empty();
        } else {
            segments.push(segment);
            directory = false;
        }
    }
    if segments.is_empty() && raw.contains(&".") {
        segments.push(".");
    }
    (segments, directory)
}

/// Appends the pattern's nodes, or answers `false` when it can match no path.
fn compile_pattern(pattern: &str, nodes: &mut Vec<Node>) -> bool {
    if pattern.is_empty() || is_unc(pattern) {
        return false;
    }
    let raw = split_segments(pattern);
    let dots_after_globstar = raw
        .iter()
        .skip_while(|segment| **segment != "**")
        .any(|segment| matches!(*segment, "." | ".."));
    if dots_after_globstar {
        return false;
    }
    let (segments, directory_only) = normalize(pattern, raw);
    if segments.is_empty() {
        return false;
    }
    for segment in segments {
        if segment != "**" {
            nodes.push(compile_segment(segment));
        } else if !matches!(nodes.last(), Some(Node::Globstar)) {
            nodes.push(Node::Globstar);
        }
    }
    nodes.push(Node::End { directory_only });
    true
}

/// Whether each segment names one path segment: none is `..` or has an escaped `/`.
fn names_segments(expanded: &str) -> bool {
    split_segments(expanded).into_iter().all(|segment| {
        let decoded = unescape(segment);
        decoded != ".." && !decoded.contains('/')
    })
}

fn split_segments(pattern: &str) -> Vec<&str> {
    let mut escaped = false;
    pattern
        .split(|char| {
            let separator = char == '/' && !escaped;
            escaped = char == '\\' && !escaped;
            separator
        })
        .collect()
}

fn unescape(segment: &str) -> String {
    let mut decoded = String::with_capacity(segment.len());
    let mut chars = segment.chars();
    while let Some(char) = chars.next() {
        decoded.push(match char {
            '\\' => chars.next().unwrap_or(char),
            _ => char,
        });
    }
    decoded
}

fn compile_segment(segment: &str) -> Node {
    let chars: Vec<char> = segment.chars().collect();
    let mut tokens = Vec::with_capacity(chars.len());
    // Once a class fails to close, every later `[` in the segment is literal.
    let mut classes = true;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                i += 1;
                tokens.push(Token::Char(chars[i]));
            }
            '*' => {
                if tokens.last() != Some(&Token::Star) {
                    tokens.push(Token::Star);
                }
            }
            '?' => tokens.push(Token::Any),
            '[' if classes => match parse_class(&chars, i) {
                Some((class, end)) => {
                    tokens.push(Token::Class(class));
                    i = end;
                }
                None => {
                    classes = false;
                    tokens.push(Token::Char('['));
                }
            },
            char => tokens.push(Token::Char(char)),
        }
        i += 1;
    }
    Node::segment(tokens)
}

/// The ASCII ranges of a class name, as `[[:digit:]]` uses it.
pub(crate) fn posix_class(name: &str) -> Option<&'static [(u8, u8)]> {
    Some(match name {
        "alnum" => &[(b'0', b'9'), (b'A', b'Z'), (b'a', b'z')],
        "alpha" => &[(b'A', b'Z'), (b'a', b'z')],
        "blank" => &[(b'\t', b'\t'), (b' ', b' ')],
        "cntrl" => &[(0x00, 0x1f), (0x7f, 0x7f)],
        "digit" => &[(b'0', b'9')],
        "graph" => &[(0x21, 0x7e)],
        "lower" => &[(b'a', b'z')],
        "print" => &[(0x20, 0x7e)],
        "punct" => &[(0x21, 0x2f), (0x3a, 0x40), (0x5b, 0x60), (0x7b, 0x7e)],
        "space" => &[(b'\t', b'\r'), (b' ', b' ')],
        "upper" => &[(b'A', b'Z')],
        "word" => &[(b'0', b'9'), (b'A', b'Z'), (b'_', b'_'), (b'a', b'z')],
        "xdigit" => &[(b'0', b'9'), (b'A', b'F'), (b'a', b'f')],
        _ => return None,
    })
}

/// The class named at `open`, where `[:` is, and the index of its closing `]`.
fn parse_posix_class(chars: &[char], open: usize) -> Option<(&'static [(u8, u8)], usize)> {
    let name = &chars[open + 2..];
    // The longest name has six characters, which also keeps hostile patterns linear.
    let end = name
        .windows(2)
        .take(7)
        .position(|pair| pair == [':', ']'])?;
    let ranges = posix_class(&String::from_iter(&name[..end]))?;
    Some((ranges, open + 2 + end + 1))
}

/// The class that opens at `open` and the index of its closing `]`, or `None` when it does not
/// close within its segment.
fn parse_class(chars: &[char], open: usize) -> Option<(Class, usize)> {
    let mut i = open + 1;
    let negated = matches!(chars.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut ranges = Vec::new();
    let mut first = true;
    while let Some(&char) = chars.get(i) {
        let mut from = char;
        if char == '/' {
            return None;
        }
        if char == ']' && !first {
            return Some((Class { ranges, negated }, i));
        }
        first = false;
        if char == '['
            && chars.get(i + 1) == Some(&':')
            && let Some((members, end)) = parse_posix_class(chars, i)
        {
            ranges.extend(members.iter().map(|&(from, to)| (from.into(), to.into())));
            i = end + 1;
            continue;
        }
        if char == '\\'
            && let Some(&escaped) = chars.get(i + 1)
        {
            i += 1;
            from = escaped;
        }
        let mut to = from;
        if chars.get(i + 1) == Some(&'-')
            && let Some(&next) = chars.get(i + 2)
            && next != ']'
        {
            if next == '/' {
                return None;
            }
            i += 2;
            to = next;
            if next == '\\'
                && let Some(&escaped) = chars.get(i + 1)
            {
                i += 1;
                to = escaped;
            }
        }
        ranges.push((from, to));
        i += 1;
    }
    None
}

/// A part of a pattern whose braces are parsed.
enum BracePart {
    Text(String),
    Alternatives(Vec<Vec<BracePart>>),
    Range(u64, u64),
}

struct BraceGroup {
    close: usize,
    body: BraceBody,
}

enum BraceBody {
    /// The positions of the top-level commas.
    Commas(Vec<usize>),
    Range(u64, u64),
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let chars: Vec<char> = pattern.chars().collect();
    let groups = match_brace_groups(&chars);
    if groups.is_empty() {
        return vec![pattern.to_owned()];
    }
    // Effect measures the pattern in UTF-16.
    let length = pattern.encode_utf16().count() as u64;
    match parse_brace_sequence(&chars, 0, chars.len(), &groups, 0) {
        Some(sequence)
            if count_expansions(&sequence)
                .is_some_and(|count| count * length <= MAX_EXPANDED_LENGTH) =>
        {
            expand_sequence(&sequence)
        }
        _ => vec![pattern.to_owned()],
    }
}

/// The groups that expand, by the position of their `{`. Braces in a class are its members.
fn match_brace_groups(chars: &[char]) -> HashMap<usize, BraceGroup> {
    let mut groups = HashMap::new();
    let mut stack: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut classes = true;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '/' => classes = true,
            '[' if classes => match parse_class(chars, i) {
                Some((_, end)) => i = end,
                None => classes = false,
            },
            '{' => stack.push((i, Vec::new())),
            ',' => {
                if let Some((_, commas)) = stack.last_mut() {
                    commas.push(i);
                }
            }
            '}' => {
                if let Some((open, commas)) = stack.pop() {
                    let body = if commas.is_empty() {
                        parse_range(&chars[open + 1..i])
                    } else {
                        Some(BraceBody::Commas(commas))
                    };
                    if let Some(body) = body {
                        groups.insert(open, BraceGroup { close: i, body });
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    groups
}

fn parse_range(body: &[char]) -> Option<BraceBody> {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    // Two 16-digit safe integers make the longest range.
    if body.len() > 34 {
        return None;
    }
    let integer = |digits: &str| {
        let canonical = digits.bytes().all(|byte| byte.is_ascii_digit())
            && (digits == "0" || !digits.starts_with('0'));
        let value = canonical.then(|| digits.parse().ok())??;
        (value <= MAX_SAFE_INTEGER).then_some(value)
    };
    let body = String::from_iter(body);
    let (from, to) = body.split_once("..")?;
    Some(BraceBody::Range(integer(from)?, integer(to)?))
}

/// `None` when groups nest too deep, which leaves every brace literal.
fn parse_brace_sequence(
    chars: &[char],
    start: usize,
    end: usize,
    groups: &HashMap<usize, BraceGroup>,
    depth: usize,
) -> Option<Vec<BracePart>> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut i = start;
    while i < end {
        let Some(group) = groups.get(&i) else {
            if chars[i] == '\\' && i + 1 < end {
                text.push('\\');
                i += 1;
            }
            text.push(chars[i]);
            i += 1;
            continue;
        };
        if !text.is_empty() {
            parts.push(BracePart::Text(std::mem::take(&mut text)));
        }
        if depth == MAX_BRACE_DEPTH {
            return None;
        }
        parts.push(match &group.body {
            BraceBody::Range(from, to) => BracePart::Range(*from, *to),
            BraceBody::Commas(commas) => {
                let mut from = i + 1;
                let mut alternatives = Vec::with_capacity(commas.len() + 1);
                for &to in commas.iter().chain([&group.close]) {
                    alternatives.push(parse_brace_sequence(chars, from, to, groups, depth + 1)?);
                    from = to + 1;
                }
                BracePart::Alternatives(alternatives)
            }
        });
        i = group.close + 1;
    }
    if !text.is_empty() {
        parts.push(BracePart::Text(text));
    }
    Some(parts)
}

/// How many patterns a sequence expands to, or `None` past the limit.
fn count_expansions(sequence: &[BracePart]) -> Option<u64> {
    sequence.iter().try_fold(1u64, |count, part| {
        let alternatives = match part {
            BracePart::Text(_) => 1,
            BracePart::Range(from, to) => from.abs_diff(*to) + 1,
            BracePart::Alternatives(alternatives) => {
                alternatives.iter().try_fold(0, |sum, alternative| {
                    Some(sum + count_expansions(alternative)?)
                })?
            }
        };
        count
            .checked_mul(alternatives)
            .filter(|count| *count <= MAX_EXPANSIONS)
    })
}

fn expand_sequence(sequence: &[BracePart]) -> Vec<String> {
    let mut expanded = vec![String::new()];
    for part in sequence {
        let alternatives: Vec<String> = match part {
            BracePart::Text(text) => {
                expanded.iter_mut().for_each(|prefix| prefix.push_str(text));
                continue;
            }
            BracePart::Range(from, to) => (*from.min(to)..=*from.max(to))
                .map(|number| number.to_string())
                .collect(),
            BracePart::Alternatives(alternatives) => alternatives
                .iter()
                .flat_map(|alternative| expand_sequence(alternative))
                .collect(),
        };
        expanded = expanded
            .iter()
            .flat_map(|prefix| {
                alternatives
                    .iter()
                    .map(move |next| format!("{prefix}{next}"))
            })
            .collect();
    }
    expanded
}
