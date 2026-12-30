//! `effect/PathFilter`: decides which root-relative paths to keep with an ordered list of rules,
//! without reading the disk. [`ignore_file`](crate::ignore_file) builds one from ignore files.
//!
//! A rule applies to the paths strictly below its scope. When several match, the last one wins,
//! except that nothing inside a directory that a [`Subtree::Barrier`] excluded comes back.
//!
//! Paths are relative to the root the rules are written for. Empty and `.` segments are dropped,
//! and every ancestor of a path counts as a directory. Two kinds of path panic, as no answer about
//! them could be right:
//!
//! - One with a `..` segment, which may lead outside the root. It is a defect in Effect too.
//! - An absolute [`Path`](std::path::Path), such as a folder walker answers. Strip the root first,
//!   with `path.strip_prefix(root)`. In text a leading `/` is dropped, as in Effect.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use crate::glob::{Automaton, GlobPath, States};

/// An ordered list of rules, and what happens to the paths none of them decides.
#[derive(Clone, Debug)]
pub struct PathFilter {
    rules: Vec<Rule>,
    selection: bool,
    restrictions: Vec<PathFilter>,
}

impl PathFilter {
    /// `PathFilter.empty`: keeps every path.
    pub fn empty() -> Self {
        Self::new([])
    }

    /// `PathFilter.make`: keeps the paths no rule decides.
    pub fn new(rules: impl IntoIterator<Item = Rule>) -> Self {
        Self::with_rules(rules.into_iter().collect(), false)
    }

    /// `PathFilter.select`: keeps only the paths the rules include. For patterns whose wildcards
    /// match names that start with `.`, pass [`include`] rules.
    pub fn select(
        inputs: impl IntoIterator<Item = impl Into<Input>>,
    ) -> Result<Self, PathFilterError> {
        Ok(Self::with_rules(to_rules(inputs)?, true))
    }

    /// `PathFilter.fromInput`: a selection as soon as one input is a pattern that includes paths, as
    /// [`select`](Self::select) makes. Otherwise it keeps the paths no rule decides, so `!*.log`
    /// alone drops only those.
    pub fn from_input(
        inputs: impl IntoIterator<Item = impl Into<Input>>,
    ) -> Result<Self, PathFilterError> {
        let inputs: Vec<Input> = inputs.into_iter().map(Into::into).collect();
        let selection = inputs
            .iter()
            .any(|input| matches!(input, Input::Pattern(pattern) if !pattern.starts_with('!')));
        Ok(Self::with_rules(to_rules(inputs)?, selection))
    }

    fn with_rules(rules: Vec<Rule>, selection: bool) -> Self {
        Self {
            rules,
            selection,
            restrictions: Vec::new(),
        }
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Whether a path no rule decides is dropped: Effect's `default` is `"exclude"`.
    pub fn is_selection(&self) -> bool {
        self.selection
    }

    /// The filters a path must also pass, added by [`restrict`](Self::restrict).
    pub fn restrictions(&self) -> &[PathFilter] {
        &self.restrictions
    }

    /// `PathFilter.concat`: the rules of both, where those of `that` take precedence. Both must be
    /// selections or neither, and neither may be restricted.
    pub fn concat(mut self, that: PathFilter) -> Result<Self, PathFilterError> {
        if !self.restrictions.is_empty() || !that.restrictions.is_empty() {
            return Err(PathFilterError::Restricted);
        }
        if self.selection != that.selection {
            return Err(PathFilterError::Selection);
        }
        self.rules.extend(that.rules);
        Ok(self)
    }

    /// `PathFilter.restrict`: keeps the paths that both keep. They are evaluated apart, so an
    /// inclusion in `by`, such as an ignore file's `!keep.log`, never adds a path `self` drops.
    pub fn restrict(mut self, mut by: PathFilter) -> Self {
        let nested = std::mem::take(&mut by.restrictions);
        self.restrictions.push(by);
        self.restrictions.extend(nested);
        self
    }

    /// `PathFilter.match`: the rule that decides a path. The last restriction that excludes the
    /// path decides it, even when none of its rules does, and otherwise the filter itself.
    ///
    /// `None` says only that no rule decided it. Ask [`excludes`](Self::excludes) whether it is kept.
    pub fn matched(&self, path: impl GlobPath, directory: bool) -> Option<&Rule> {
        let path = canonical(&path);
        for restriction in self.restrictions.iter().rev() {
            let decision = restriction.evaluate(&path, directory);
            if restriction.is_excluded(decision) {
                return restriction.decided_by(decision);
            }
        }
        self.decided_by(self.evaluate(&path, directory))
    }

    /// `PathFilter.excludes`: whether the filter, or one of its restrictions, drops a path.
    /// `directory` says whether the path is one; a trailing `/` does not.
    pub fn excludes(&self, path: impl GlobPath, directory: bool) -> bool {
        let path = canonical(&path);
        self.all()
            .any(|filter| filter.is_excluded(filter.evaluate(&path, directory)))
    }

    /// The filters a path must pass, one by one: this one's own rules, and its restrictions'.
    pub(crate) fn all(&self) -> impl Iterator<Item = &PathFilter> {
        std::iter::once(self).chain(&self.restrictions)
    }

    fn decided_by(&self, decision: Option<usize>) -> Option<&Rule> {
        decision.map(|index| &self.rules[index])
    }

    fn is_excluded(&self, decision: Option<usize>) -> bool {
        self.drops(decision, self.selection)
    }

    fn drops(&self, decision: Option<usize>, undecided: bool) -> bool {
        decision.map_or(undecided, |index| !self.rules[index].include)
    }

    fn is_barrier(&self, decision: Option<usize>) -> bool {
        decision.is_some_and(|index| self.rules[index].subtree == Subtree::Barrier)
    }

    /// The index of the rule that decides a canonical path.
    fn evaluate(&self, path: &str, directory: bool) -> Option<usize> {
        if path.is_empty() {
            return None;
        }
        let mut state = State::new(self);
        for (end, _) in path.match_indices('/') {
            let decision = state.step(self, &path[..end], true);
            if self.is_barrier(decision) {
                return decision;
            }
        }
        state.step(self, path, directory)
    }
}

/// The path as text without empty and `.` segments.
fn canonical(path: &impl GlobPath) -> Cow<'_, str> {
    let text = path.glob_path();
    assert!(
        !path.is_rooted(),
        "PathFilter paths must be relative; strip the root first, with Path::strip_prefix: {text}"
    );
    match text {
        Cow::Borrowed(text) => without_empty_segments(text),
        Cow::Owned(text) => Cow::Owned(without_empty_segments(&text).into_owned()),
    }
}

fn without_empty_segments(path: &str) -> Cow<'_, str> {
    let dropped = |segment: &str| segment.is_empty() || segment == ".";
    assert!(
        path.split('/').all(|segment| segment != ".."),
        "PathFilter paths must not contain \"..\" segments: {path}"
    );
    if !path.split('/').any(dropped) {
        return Cow::Borrowed(path);
    }
    let segments: Vec<&str> = path.split('/').filter(|name| !dropped(name)).collect();
    Cow::Owned(segments.join("/"))
}

/// How far the rules have got into one directory.
#[derive(Clone)]
pub(crate) struct State {
    rules: Vec<RuleState>,
    /// The last `Inherit` hit that passes down to the directory's children.
    inherited: Option<usize>,
    /// Whether the paths no rule decides are dropped: the filter's default, or `true` behind a link
    /// that an inherited inclusion did not follow.
    drops_undecided: bool,
}

/// What an entry of a directory is by itself, before any link is followed.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum EntryKind {
    File,
    Directory,
    Link,
}

/// What the rules say of one entry.
pub(crate) struct Visit {
    pub(crate) excluded: bool,
    /// `None` when nothing inside it can be kept. For a link, as if it led to a directory.
    pub(crate) inside: Option<Inside>,
}

/// What the rules could keep inside a directory.
pub(crate) struct Inside {
    /// Whether a rule reaches inside, and not only the filter's default. A link needs one.
    pub(crate) reached: bool,
    /// The only names in the directory that lead to a kept path, or `None` when any may.
    pub(crate) names: Option<Vec<String>>,
}

#[derive(Clone)]
enum RuleState {
    /// This many segments into the rule's scope. All of them is the scope itself.
    Entering(usize),
    Outside,
    /// Below the scope, whose paths start at `start`.
    Inside {
        start: usize,
        states: States,
    },
}

impl State {
    pub(crate) fn new(filter: &PathFilter) -> Self {
        Self {
            rules: vec![RuleState::Entering(0); filter.rules.len()],
            inherited: None,
            drops_undecided: filter.selection,
        }
    }

    /// Steps into the entry `path` names, which need not be a directory.
    pub(crate) fn visit(&mut self, filter: &PathFilter, path: &str, kind: EntryKind) -> Visit {
        let drops_undecided = self.drops_undecided;
        let decision = match kind {
            EntryKind::Link => self.step_into_link(filter, path),
            kind => self.step(filter, path, kind == EntryKind::Directory),
        };
        let excluded = filter.drops(decision, drops_undecided);
        let inside = match kind {
            EntryKind::File => None,
            _ if filter.is_barrier(decision) => None,
            _ => self.inside(filter, path),
        };
        Visit { excluded, inside }
    }

    /// What the rules could keep inside `path`, the directory the state is at.
    pub(crate) fn inside(&self, filter: &PathFilter, path: &str) -> Option<Inside> {
        if !filter.drops(self.inherited, self.drops_undecided) {
            return Some(Inside {
                reached: self.inherited.is_some(),
                names: None,
            });
        }
        // Only an inclusion after the inherited exclusion can still keep something.
        let later = self.inherited.map_or(0, |index| index + 1);
        let mut inclusions = filter.rules[later..]
            .iter()
            .zip(&self.rules[later..])
            .filter(|(rule, state)| rule.include && rule.reaches_below(state, path))
            .peekable();
        inclusions.peek()?;
        Some(Inside {
            reached: true,
            names: inclusions
                .map(|(rule, state)| rule.next_names(state))
                .collect::<Option<Vec<_>>>()
                .map(|names| names.concat()),
        })
    }

    /// [`step`](Self::step), when `path` is a link. An inclusion goes on behind it only when its
    /// own segments name the link, never through `**`, so a walk cannot loop. Exclusions apply to
    /// every path.
    fn step_into_link(&mut self, filter: &PathFilter, path: &str) -> Option<usize> {
        let before = self.clone();
        let decision = self.step(filter, path, false);
        let start = name_start(path);
        for ((rule, state), before) in filter.rules.iter().zip(&mut self.rules).zip(before.rules) {
            if rule.include {
                *state = before;
                rule.advance_by_name(state, path, start);
            }
        }
        if let Some(index) = self.inherited
            && let rule = &filter.rules[index]
            && rule.include
            && (self.inherited == before.inherited
                || !rule.accepts(&self.rules[index], path, false))
        {
            self.inherited = None;
            self.drops_undecided = true;
        }
        decision
    }

    /// Steps into the last segment of `path`, and answers the index of the rule that decides it.
    fn step(&mut self, filter: &PathFilter, path: &str, directory: bool) -> Option<usize> {
        let start = name_start(path);
        let mut decision = self.inherited;
        for (index, (rule, state)) in filter.rules.iter().zip(&mut self.rules).enumerate() {
            rule.advance(state, path, start);
            if !rule.accepts(state, path, directory) {
                continue;
            }
            // A new hit passes down only if it changes the result so far, as BuildKit's
            // `MatchesUsingParentResults` does. `decision` is the last hit before `index`.
            if rule.subtree == Subtree::Inherit
                && Some(index) > self.inherited
                && rule.include == filter.drops(decision, self.drops_undecided)
            {
                self.inherited = Some(index);
            }
            decision = decision.max(Some(index));
        }
        decision
    }
}

/// Where the last segment of a path begins.
fn name_start(path: &str) -> usize {
    path.rfind('/').map_or(0, |slash| slash + 1)
}

/// What a rule matching a directory means for the paths inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subtree {
    /// Excludes all of them for good, as Git does. Only [`exclude`] rules can.
    Barrier,
    /// Applies to them too when it changed the directory's own result, and later rules can still
    /// override it, as Docker does.
    Inherit,
    /// Leaves them to their own rules, as Git's `!` lines do.
    SelfOnly,
}

/// Excludes or includes the paths that match. Built with [`exclude`] or [`include`].
#[derive(Clone)]
pub struct Rule {
    include: bool,
    matcher: Matcher,
    directory_only: bool,
    scope: Vec<String>,
    subtree: Subtree,
}

/// `PathFilter.exclude` with a pattern in [`Glob`](crate::glob::Glob) syntax, anchored at the
/// scope: `*.log` matches only directly inside it, and `**/*.log` at any depth.
///
/// Its wildcards match names that start with `.`, unlike a `Glob`'s. Nothing inside a directory it
/// excludes can be included again, unless it is given [`inherit`](Rule::inherit) or
/// [`self_only`](Rule::self_only).
pub fn exclude(pattern: impl Into<String>) -> Result<Rule, PathFilterError> {
    Rule::from_pattern(false, pattern.into(), true)
}

/// `PathFilter.include` with a pattern, which reads as in [`exclude`]. Including a directory does
/// not include the paths inside it, unless the rule is given [`inherit`](Rule::inherit).
pub fn include(pattern: impl Into<String>) -> Result<Rule, PathFilterError> {
    Rule::from_pattern(true, pattern.into(), true)
}

/// [`exclude`] with a matcher of your own.
pub fn exclude_matcher(matcher: impl PathMatcher + 'static) -> Rule {
    Rule::new(false, Matcher::Custom(Arc::new(matcher)))
}

/// [`include`] with a matcher of your own.
pub fn include_matcher(matcher: impl PathMatcher + 'static) -> Rule {
    Rule::new(true, Matcher::Custom(Arc::new(matcher)))
}

impl Rule {
    fn new(include: bool, matcher: Matcher) -> Self {
        Self {
            include,
            matcher,
            directory_only: false,
            scope: Vec::new(),
            subtree: if include {
                Subtree::SelfOnly
            } else {
                Subtree::Barrier
            },
        }
    }

    fn from_pattern(include: bool, pattern: String, dot: bool) -> Result<Self, PathFilterError> {
        match Automaton::compile_relative(&pattern) {
            Some(automaton) => Ok(Self::from_automaton(include, automaton, dot)),
            None => Err(PathFilterError::Pattern(pattern)),
        }
    }

    pub(crate) fn from_automaton(include: bool, automaton: Automaton, dot: bool) -> Self {
        Self::new(
            include,
            Matcher::Glob {
                automaton: Arc::new(automaton),
                dot,
            },
        )
    }

    /// Applies the rule only below this `/`-separated directory, which its pattern is then
    /// relative to. The root is `""`.
    pub fn with_scope(mut self, scope: &str) -> Result<Self, PathFilterError> {
        self.scope = parse_scope(scope)?;
        Ok(self)
    }

    /// Whether a pattern's wildcards match names that start with `.`, as they do by default. A
    /// [`PathMatcher`] is not affected.
    pub fn with_dot(mut self, match_dot: bool) -> Self {
        if let Matcher::Glob { dot, .. } = &mut self.matcher {
            *dot = match_dot;
        }
        self
    }

    /// Matches only directories: Effect's `directoryOnly`.
    pub fn directories(mut self) -> Self {
        self.directory_only = true;
        self
    }

    /// Makes the rule's subtree [`Subtree::Inherit`].
    pub fn inherit(mut self) -> Self {
        self.subtree = Subtree::Inherit;
        self
    }

    /// Makes the rule's subtree [`Subtree::SelfOnly`].
    pub fn self_only(mut self) -> Self {
        self.subtree = Subtree::SelfOnly;
        self
    }

    pub fn is_include(&self) -> bool {
        self.include
    }

    pub fn is_directory_only(&self) -> bool {
        self.directory_only
    }

    /// The segments of the directory the rule applies below.
    pub fn scope(&self) -> &[String] {
        &self.scope
    }

    pub fn subtree(&self) -> Subtree {
        self.subtree
    }

    /// Steps into the segment of `path` that begins at `start`.
    fn advance(&self, state: &mut RuleState, path: &str, start: usize) {
        let name = &path[start..];
        match state {
            RuleState::Outside => {}
            RuleState::Entering(depth) => match self.scope.get(*depth) {
                Some(segment) if segment == name => *depth += 1,
                Some(_) => *state = RuleState::Outside,
                None => {
                    let states = match &self.matcher {
                        Matcher::Glob { automaton, dot } => {
                            automaton.step(automaton.initial(), name, *dot)
                        }
                        Matcher::Custom(_) => States::default(),
                    };
                    *state = RuleState::Inside { start, states };
                }
            },
            RuleState::Inside { states, .. } => {
                if let Matcher::Glob { automaton, dot } = &self.matcher {
                    *states = automaton.step(states, name, *dot);
                }
            }
        }
    }

    /// [`advance`](Self::advance), but never through a `**`, nor into a [`PathMatcher`], which
    /// cannot say whether it went through one.
    fn advance_by_name(&self, state: &mut RuleState, path: &str, start: usize) {
        if matches!(state, RuleState::Entering(depth) if *depth < self.scope.len()) {
            return self.advance(state, path, start);
        }
        let Matcher::Glob { automaton, dot } = &self.matcher else {
            *state = RuleState::Outside;
            return;
        };
        let (scope, states) = match state {
            RuleState::Outside => return,
            RuleState::Entering(_) => (start, automaton.initial()),
            RuleState::Inside { start, states } => (*start, &*states),
        };
        *state = RuleState::Inside {
            start: scope,
            states: automaton.step_by_name(states, &path[start..], *dot),
        };
    }

    /// Whether the rule may match something inside `path`, the directory `state` is at.
    fn reaches_below(&self, state: &RuleState, path: &str) -> bool {
        let (path, states) = match state {
            RuleState::Outside => return false,
            RuleState::Entering(depth) if *depth < self.scope.len() => return true,
            RuleState::Entering(_) => ("", None),
            RuleState::Inside { start, states } => (&path[*start..], Some(states)),
        };
        match &self.matcher {
            Matcher::Glob { automaton, .. } => {
                automaton.goes_on(states.unwrap_or(automaton.initial()))
            }
            Matcher::Custom(matcher) => matcher.matches_below(path),
        }
    }

    /// The names in the state's directory that the rule goes on through, when they are few.
    fn next_names(&self, state: &RuleState) -> Option<Vec<String>> {
        let states = match state {
            RuleState::Outside => return Some(Vec::new()),
            RuleState::Entering(depth) => match self.scope.get(*depth) {
                Some(name) => return Some(vec![name.clone()]),
                None => None,
            },
            RuleState::Inside { states, .. } => Some(states),
        };
        match &self.matcher {
            Matcher::Glob { automaton, .. } => {
                automaton.next_names(states.unwrap_or(automaton.initial()))
            }
            Matcher::Custom(_) => None,
        }
    }

    fn accepts(&self, state: &RuleState, path: &str, directory: bool) -> bool {
        let RuleState::Inside { start, states } = state else {
            return false;
        };
        (directory || !self.directory_only)
            && match &self.matcher {
                Matcher::Glob { automaton, .. } => automaton.accepts(states, directory),
                Matcher::Custom(matcher) => matcher.matches(&path[*start..], directory),
            }
    }
}

impl fmt::Debug for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(if self.include { "Include" } else { "Exclude" })
            .field("directory_only", &self.directory_only)
            .field("scope", &self.scope)
            .field("subtree", &self.subtree)
            .finish()
    }
}

pub(crate) fn parse_scope(scope: &str) -> Result<Vec<String>, PathFilterError> {
    if scope.is_empty() {
        return Ok(Vec::new());
    }
    let segments: Vec<String> = scope.split('/').map(str::to_owned).collect();
    if segments
        .iter()
        .any(|segment| matches!(segment.as_str(), "" | "." | ".."))
    {
        return Err(PathFilterError::Scope(scope.to_owned()));
    }
    Ok(segments)
}

#[derive(Clone)]
enum Matcher {
    Glob {
        automaton: Arc<Automaton>,
        dot: bool,
    },
    Custom(Arc<dyn PathMatcher>),
}

/// Decides whether a rule matches a path, for what a pattern cannot say. A
/// `Fn(&str, bool) -> bool` is one.
pub trait PathMatcher: Send + Sync {
    /// `path` is relative to the rule's scope, `/`-separated, and has no empty or `.` segments.
    fn matches(&self, path: &str, directory: bool) -> bool;

    /// Whether something inside `directory` may match, so that a walk can skip it when nothing
    /// does. `directory` is written as `path` is, and `""` is the scope itself. Answering `false`
    /// where something does match hides it.
    fn matches_below(&self, directory: &str) -> bool {
        let _ = directory;
        true
    }
}

impl<F: Fn(&str, bool) -> bool + Send + Sync> PathMatcher for F {
    fn matches(&self, path: &str, directory: bool) -> bool {
        self(path, directory)
    }
}

/// A pattern or a rule, for [`PathFilter::select`].
///
/// A pattern includes paths and its wildcards skip names that start with `.`. After a leading `!`
/// it excludes them, those names too. Write `\!` for a literal `!`.
#[derive(Clone, Debug)]
pub enum Input {
    Pattern(String),
    Rule(Rule),
}

impl From<&str> for Input {
    fn from(pattern: &str) -> Self {
        Self::Pattern(pattern.to_owned())
    }
}

impl From<String> for Input {
    fn from(pattern: String) -> Self {
        Self::Pattern(pattern)
    }
}

impl From<Rule> for Input {
    fn from(rule: Rule) -> Self {
        Self::Rule(rule)
    }
}

fn to_rules(
    inputs: impl IntoIterator<Item = impl Into<Input>>,
) -> Result<Vec<Rule>, PathFilterError> {
    inputs
        .into_iter()
        .map(|input| match input.into() {
            Input::Rule(rule) => Ok(rule),
            Input::Pattern(pattern) => match pattern.strip_prefix('!') {
                Some(excluded) => exclude(excluded),
                None => Rule::from_pattern(true, pattern, false),
            },
        })
        .collect()
}

/// Why a rule or a filter cannot be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathFilterError {
    /// The pattern is absolute, or has a `..` segment or an escaped `/`.
    Pattern(String),
    /// The scope has an empty, `.` or `..` segment.
    Scope(String),
    /// [`PathFilter::concat`] was given a restricted filter.
    Restricted,
    /// [`PathFilter::concat`] was given a selection and a filter that is not one.
    Selection,
}

impl fmt::Display for PathFilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pattern(pattern) => write!(
                f,
                "PathFilter patterns must be relative, without \"..\" segments or escaped \"/\": {pattern}"
            ),
            Self::Scope(scope) => write!(
                f,
                "PathFilter scope must not contain empty, \".\" or \"..\" segments: {scope}"
            ),
            Self::Restricted => f.write_str(
                "PathFilter::concat cannot combine restricted filters; restrict the combined rules instead",
            ),
            Self::Selection => f.write_str(
                "PathFilter::concat cannot combine a selection with a filter that keeps undecided paths; use PathFilter::restrict",
            ),
        }
    }
}

impl std::error::Error for PathFilterError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ignore_file::{dockerignore, gitignore};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn exact(expected: &'static str) -> impl PathMatcher + 'static {
        move |path: &str, _: bool| path == expected
    }

    #[derive(Debug, PartialEq)]
    enum Decision {
        None,
        Exclude(usize),
        Include(usize),
    }
    use Decision::{Exclude, Include};

    /// The deciding rule as an index into `rules`, which must hold that very rule.
    fn decide(filter: &PathFilter, rules: &[Rule], path: &str, directory: bool) -> Decision {
        let index = |rule| rules.iter().position(|own| std::ptr::eq(own, rule));
        match filter.matched(path, directory) {
            None => Decision::None,
            Some(rule) if rule.is_include() => Include(index(rule).expect("the filter's own rule")),
            Some(rule) => Exclude(index(rule).expect("the filter's own rule")),
        }
    }

    #[test]
    fn a_subtree_says_what_a_directory_means_for_its_paths() {
        let barrier = || exclude_matcher(exact("d"));
        let keep = |path| include_matcher(exact(path));
        let cases = [
            (vec![barrier().self_only()], Exclude(0), Decision::None),
            (
                vec![keep("d/x"), barrier().self_only()],
                Exclude(1),
                Include(0),
            ),
            (vec![barrier(), keep("d/x")], Exclude(0), Exclude(0)),
            (vec![barrier(), keep("d")], Include(1), Decision::None),
            (vec![barrier().inherit(), keep("d")], Include(1), Exclude(0)),
        ];
        for (rules, directory, inside) in cases {
            let filter = PathFilter::new(rules);
            assert_eq!(decide(&filter, filter.rules(), "d", true), directory);
            assert_eq!(decide(&filter, filter.rules(), "d/x", false), inside);
        }
    }

    #[test]
    fn later_rules_win_and_concat_appends() -> TestResult {
        let (excluded, included) = (
            PathFilter::new([exclude("a")?]),
            PathFilter::new([include("a")?]),
        );
        let filter = excluded.clone().concat(included.clone())?;
        assert!(!filter.excludes("a", false));
        assert_eq!(decide(&filter, filter.rules(), "a", false), Include(1));
        assert!(included.concat(excluded)?.excludes("a", true));
        assert_eq!(
            decide(&PathFilter::empty(), &[], "a", false),
            Decision::None
        );
        Ok(())
    }

    #[test]
    fn each_ignore_format_keeps_its_subtree_semantics() -> TestResult {
        // The third line does not change the result at `d`, so `d/keep` does not inherit it.
        let docker = dockerignore("d\n!d/keep\nd\n")?;
        assert_eq!(decide(&docker, docker.rules(), "d/keep", false), Include(1));
        // Including `d` again does not lift the earlier exclusion of `d/x`.
        let git = gitignore("d/x\n!/d\n");
        assert_eq!(decide(&git, git.rules(), "d", true), Include(1));
        assert_eq!(decide(&git, git.rules(), "d/x", false), Exclude(0));
        Ok(())
    }

    #[test]
    fn a_scoped_inclusion_applies_below_an_inherited_exclusion() -> TestResult {
        let filter = PathFilter::new([
            exclude("d")?.inherit(),
            include("keep")?.with_scope("d/sub")?,
        ]);
        assert!(filter.excludes("d/sub", true));
        assert!(filter.excludes("d/keep", false));
        assert!(!filter.excludes("d/sub/keep", false));
        Ok(())
    }

    #[test]
    fn a_matcher_gets_paths_relative_to_its_scope() -> TestResult {
        let filter = PathFilter::new([exclude_matcher(exact("b/c")).with_scope("x/a")?]);
        assert!(filter.excludes("x/a/b/c", false));
        assert!(!filter.excludes("b/c", false));
        assert!(!filter.excludes("x/a", true));
        Ok(())
    }

    #[test]
    fn patterns_match_as_globs_with_dot_files_and_directories() -> TestResult {
        let filter = PathFilter::new([exclude("*/build")?.directories()]);
        assert!(!filter.excludes("a/build", false));
        assert!(!filter.excludes("a/build/", false));
        assert!(filter.excludes("a/build", true));
        assert!(filter.excludes("a/build/x", false));
        assert!(filter.excludes(".a//./build/x", false));
        assert!(filter.excludes(std::path::Path::new("a").join("build").join("x"), false));
        assert!(!PathFilter::new([exclude("*")?.with_dot(false)]).excludes(".a", false));
        Ok(())
    }

    #[test]
    #[should_panic(expected = "a/../b")]
    fn a_parent_segment_panics() {
        PathFilter::empty().excludes("a/../b", false);
    }

    #[test]
    #[should_panic(expected = "strip the root first")]
    fn an_absolute_path_panics() {
        let root = std::env::current_dir().expect("a current directory");
        PathFilter::empty().excludes(root.join("a"), false);
    }

    #[test]
    fn bad_scopes_and_patterns_that_are_not_relative_fail() -> TestResult {
        for scope in ["a//b", "./a", "a/..", ".."] {
            let error = include("x")?.with_scope(scope).unwrap_err();
            assert_eq!(error, PathFilterError::Scope(scope.into()));
        }
        for pattern in [
            "/a",
            "//server/share",
            "../a",
            "a/../b",
            "**/../x",
            "src\\/x",
            "{**/src\\/x/.,a}",
            "**/\\.\\./.",
        ] {
            let error = PathFilterError::Pattern(pattern.into());
            assert_eq!(exclude(pattern).unwrap_err(), error);
            assert_eq!(include(pattern).unwrap_err(), error);
        }
        Ok(())
    }

    #[test]
    fn undecided_paths_get_the_filters_default() -> TestResult {
        let selection = PathFilter::select(["a"])?;
        assert!(selection.is_selection());
        assert_eq!(
            decide(&selection, selection.rules(), "b", false),
            Decision::None
        );
        assert!(selection.excludes("b", false));
        for filter in [PathFilter::empty(), gitignore("")] {
            assert!(!filter.is_selection());
            assert!(!filter.excludes("b", false));
        }
        // The root is not a path, so a rule that names only the root never matches.
        assert!(!PathFilter::new([exclude(".")?]).excludes("a", false));
        Ok(())
    }

    #[test]
    fn inputs_include_or_exclude_after_a_bang() -> TestResult {
        let selection = PathFilter::select(["src/**"])?;
        assert!(selection.is_selection());
        assert!(!selection.excludes("src/a", false));
        assert!(selection.excludes("b", false));

        let negated = PathFilter::new([exclude("**/*.test.ts")?]);
        assert!(!negated.is_selection());
        assert!(negated.excludes("a.test.ts", false));
        assert!(!negated.excludes("a.ts", false));

        assert!(PathFilter::select(["*.log"])?.excludes(".x.log", false));
        assert!(negated.excludes(".x.test.ts", false));

        let literal = PathFilter::select(["\\!name"])?;
        assert!(!literal.excludes("!name", false));
        assert!(literal.excludes("name", false));

        let mixed = PathFilter::select([Input::from("a/**"), exclude("a/b")?.into()])?;
        assert!(mixed.is_selection());
        assert!(mixed.excludes("a/b", false));
        assert!(!mixed.excludes("a/c", false));
        Ok(())
    }

    #[test]
    fn concat_needs_the_same_default_and_no_restrictions() -> TestResult {
        let both = PathFilter::select(["a"])?.concat(PathFilter::select(["b"])?)?;
        assert!(both.is_selection());
        assert!(!both.excludes("a", false));
        assert!(!both.excludes("b", false));
        assert!(both.excludes("c", false));

        let selection = PathFilter::select(["a"])?;
        let restricted = selection.clone().restrict(PathFilter::empty());
        let error =
            |left: &PathFilter, right: &PathFilter| left.clone().concat(right.clone()).unwrap_err();
        assert_eq!(
            error(&selection, &PathFilter::empty()),
            PathFilterError::Selection
        );
        assert_eq!(error(&restricted, &selection), PathFilterError::Restricted);
        assert_eq!(error(&selection, &restricted), PathFilterError::Restricted);
        Ok(())
    }

    #[test]
    fn restrict_keeps_what_both_keep() -> TestResult {
        // The filter that drops the path decides it, even through its default.
        let blocked = PathFilter::select(["a"])?.restrict(PathFilter::select(["b"])?);
        assert!(blocked.excludes("a", false));
        assert!(blocked.matched("a", false).is_none());
        let kept = PathFilter::empty().restrict(PathFilter::select(["a"])?);
        assert!(!kept.excludes("a", false));
        assert!(kept.matched("a", false).is_none());

        // `!keep.log` gives the path back to the selection rather than selecting it.
        let sources = PathFilter::select(["**/*.ts"])?.restrict(gitignore("*.log\n!keep.log\n"));
        assert!(sources.excludes("keep.log", false));
        assert!(sources.matched("keep.log", false).is_none());
        let ignored = sources.restrictions()[0].rules();
        assert_eq!(decide(&sources, ignored, "x.log", false), Exclude(0));
        assert!(!sources.excludes("a/x.ts", false));
        Ok(())
    }
}
