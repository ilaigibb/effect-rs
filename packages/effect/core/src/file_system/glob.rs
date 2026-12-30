use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf, is_separator};
use std::sync::{Arc, Weak};

use super::{FileType, MODULE, Result, blocking, failure, file_type};
use crate::glob::{AbsolutePattern, Automaton};
use crate::path_filter::{EntryKind, Input, PathFilter, PathFilterError, Rule, State};
use crate::{PlatformError, SystemErrorTag};

/// What [`glob`] looks for: one pattern, a list of patterns and rules, or a [`PathFilter`].
#[derive(Clone, Debug)]
pub enum GlobInput {
    Pattern(String),
    /// Reads as [`PathFilter::from_input`] does.
    List(Vec<Input>),
    Filter(PathFilter),
}

impl From<&str> for GlobInput {
    fn from(pattern: &str) -> Self {
        Self::Pattern(pattern.to_owned())
    }
}

impl From<String> for GlobInput {
    fn from(pattern: String) -> Self {
        Self::Pattern(pattern)
    }
}

impl<I: Into<Input>> From<Vec<I>> for GlobInput {
    fn from(inputs: Vec<I>) -> Self {
        Self::List(inputs.into_iter().map(Into::into).collect())
    }
}

impl<I: Into<Input>, const N: usize> From<[I; N]> for GlobInput {
    fn from(inputs: [I; N]) -> Self {
        Self::List(inputs.into_iter().map(Into::into).collect())
    }
}

impl From<PathFilter> for GlobInput {
    fn from(filter: PathFilter) -> Self {
        Self::Filter(filter)
    }
}

#[derive(Clone, Debug, Default)]
pub struct GlobOptions {
    /// Where to look; the current folder by default.
    pub root: PathBuf,
}

/// The paths in the current folder that `input` keeps. [`glob_with`] looks in another.
pub async fn glob(input: impl Into<GlobInput>) -> Result<Vec<PathBuf>> {
    glob_with(input, GlobOptions::default()).await
}

/// The paths below `root` that `input` keeps, relative to it and with `/` between their names on
/// every OS. Each folder's entries are sorted by name, and what is in a folder follows it.
///
/// Only folders that may hold a kept path are read, and names a pattern spells out, as `src` in
/// `src/**/*.rs`, are looked up instead of listed. `**` never goes through a link to a folder; a
/// name or wildcard that matches the link does.
///
/// A root that is missing or is a file has no paths. A folder that may not be read is skipped,
/// unless it is the root or a pattern spells it out: then that is the error, as is any other
/// failure, and there are no partial results. A pattern no path could match, such as one with a
/// `..` segment, is a `BadArgument`.
///
/// One absolute pattern alone, such as `/srv/**`, ignores `root` and answers absolute paths.
///
/// Dropping the future ends the walk at the next folder.
pub async fn glob_with(input: impl Into<GlobInput>, options: GlobOptions) -> Result<Vec<PathBuf>> {
    let input = input.into();
    let search = Search::new(input, options.root).map_err(|error| {
        let description = format!(
            "A pattern cannot have a \"..\" segment or an escaped \"/\", and only one given alone can be absolute: {error}"
        );
        PlatformError::bad_argument(MODULE, "glob", description).with_cause(error)
    })?;
    let caller = Arc::new(());
    let waiting = Arc::downgrade(&caller);
    let paths = blocking("glob", move || search.run(&waiting)).await;
    drop(caller);
    paths
}

struct Search {
    filter: PathFilter,
    root: PathBuf,
    /// For an absolute pattern, whether it matches `root` itself.
    absolute: Option<bool>,
}

impl Search {
    fn new(input: GlobInput, root: PathBuf) -> std::result::Result<Self, PathFilterError> {
        let filter = match input {
            GlobInput::Filter(filter) => filter,
            GlobInput::List(inputs) => PathFilter::from_input(inputs)?,
            GlobInput::Pattern(pattern) => match Automaton::compile_absolute(&pattern) {
                None => PathFilter::from_input([pattern])?,
                Some(AbsolutePattern {
                    root,
                    below,
                    matches_root,
                }) => {
                    return Ok(Self {
                        filter: PathFilter::select([Rule::from_automaton(true, below, false)])?,
                        root: root.into(),
                        absolute: Some(matches_root),
                    });
                }
            },
        };
        Ok(Self {
            filter,
            root,
            absolute: None,
        })
    }

    fn run(self, caller: &Weak<()>) -> Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        if self.absolute == Some(true) {
            match fs::metadata(&self.root).map_err(|error| failure("stat", &self.root, error)) {
                Ok(_) => found.push(self.root.clone()),
                Err(error) if is_missing(&error) => {}
                Err(error) => return Err(error),
            }
        }
        let filters: Vec<&PathFilter> = self.filter.all().collect();
        let mut pending = Vec::from_iter(Entry::root(&filters, &self.root));
        while let Some(entry) = pending.pop() {
            if caller.strong_count() == 0 {
                break;
            }
            // Reversed, as the last one pushed is next.
            if let Some(folder) = &entry.folder {
                pending.extend(folder.entries(&filters, &entry.path)?.into_iter().rev());
            }
            if entry.kept {
                found.push(match self.absolute {
                    Some(_) => join(&self.root, "/", entry.path.as_os_str()),
                    None => entry.path,
                });
            }
        }
        Ok(found)
    }
}

struct Entry {
    /// From the root, with `/` between names.
    path: PathBuf,
    kept: bool,
    /// Set for a folder that may hold a kept path.
    folder: Option<Folder>,
}

struct Folder {
    /// Where it is on the disk.
    location: PathBuf,
    /// One for each filter.
    states: Vec<State>,
    /// The only names in it that matter, if they are few.
    names: Option<Vec<String>>,
    /// Whether patterns spell out the whole way here, so that it has to be readable.
    named: bool,
}

impl Entry {
    fn root(filters: &[&PathFilter], root: &Path) -> Option<Self> {
        let states: Vec<State> = filters.iter().map(|filter| State::new(filter)).collect();
        let mut names = None;
        for (filter, state) in filters.iter().zip(&states) {
            names = names.or(state.inside(filter, "")?.names);
        }
        Some(Self {
            path: PathBuf::new(),
            kept: false,
            folder: Some(Folder {
                location: root.to_owned(),
                states,
                names,
                named: true,
            }),
        })
    }
}

impl Folder {
    /// What matters in the folder at `path`, sorted by name.
    fn entries(&self, filters: &[&PathFilter], path: &Path) -> Result<Vec<Entry>> {
        let (listing, named) = match &self.names {
            Some(names) if self.named => (self.look_up(names)?, true),
            _ => (self.list()?, false),
        };
        let mut entries = Vec::new();
        for (name, kind) in listing {
            entries.extend(self.visit(filters, path, &name, kind, named)?);
        }
        Ok(entries)
    }

    fn list(&self) -> Result<Vec<(OsString, EntryKind)>> {
        let location = match self.location.as_os_str().is_empty() {
            true => Path::new("."),
            false => &self.location,
        };
        let read = || {
            fs::read_dir(location)?
                .map(|entry| {
                    let entry = entry?;
                    // An entry whose type cannot be read is most likely gone.
                    let kind = entry
                        .file_type()
                        .map_or(EntryKind::File, |kind| entry_kind(file_type(kind)));
                    Ok((entry.file_name(), kind))
                })
                .collect::<std::io::Result<Vec<_>>>()
        };
        let mut entries = match read()
            .map_err(|error| failure("readDirectoryEntries", location, error))
        {
            Err(error) if is_missing(&error) || (!self.named && is_denied(&error)) => Vec::new(),
            listing => listing?,
        };
        entries.sort_by(|(a, _), (b, _)| {
            // JavaScript's order.
            let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
            a.encode_utf16().cmp(b.encode_utf16())
        });
        Ok(entries)
    }

    /// The entries that have one of `names`, for which the folder need not be listable.
    fn look_up(&self, names: &[String]) -> Result<Vec<(OsString, EntryKind)>> {
        let mut names: Vec<&String> = names.iter().filter(|name| *name != ".").collect();
        names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        names.dedup();
        let mut entries = Vec::new();
        for name in names {
            let location = join(&self.location, MAIN_SEPARATOR_STR, name.as_ref());
            let is_link = || fs::symlink_metadata(&location).is_ok_and(|entry| entry.is_symlink());
            let kind =
                match fs::metadata(&location).map_err(|error| failure("stat", &location, error)) {
                    Ok(target) if target.is_dir() && !is_link() => EntryKind::Directory,
                    Ok(target) if target.is_dir() => EntryKind::Link,
                    Ok(_) => EntryKind::File,
                    // A broken link is an entry too.
                    Err(error) if error.tag() == Some(SystemErrorTag::NotFound) && is_link() => {
                        EntryKind::Link
                    }
                    Err(error) if is_missing(&error) => continue,
                    Err(error) => return Err(error),
                };
            entries.push((name.into(), kind));
        }
        Ok(entries)
    }

    fn visit(
        &self,
        filters: &[&PathFilter],
        parent: &Path,
        name: &OsStr,
        kind: EntryKind,
        named: bool,
    ) -> Result<Option<Entry>> {
        let path = join(parent, "/", name);
        let text = path.to_string_lossy();
        let mut states = self.states.clone();
        let (mut kept, mut enters, mut reached, mut names) = (true, true, false, None);
        for (filter, state) in filters.iter().zip(&mut states) {
            let visit = state.visit(filter, &text, kind);
            kept &= !visit.excluded;
            match visit.inside {
                Some(inside) => {
                    reached |= inside.reached;
                    names = names.or(inside.names);
                }
                None => enters = false,
            }
        }
        let location = join(&self.location, MAIN_SEPARATOR_STR, name);
        if enters && kind == EntryKind::Link {
            enters = reached && leads_to_folder(&location)?;
        }
        if !kept && !enters {
            return Ok(None);
        }
        Ok(Some(Entry {
            path,
            kept,
            folder: enters.then_some(Folder {
                location,
                states,
                names,
                named,
            }),
        }))
    }
}

fn entry_kind(kind: FileType) -> EntryKind {
    match kind {
        FileType::Directory => EntryKind::Directory,
        FileType::SymbolicLink => EntryKind::Link,
        _ => EntryKind::File,
    }
}

fn leads_to_folder(link: &Path) -> Result<bool> {
    match fs::metadata(link).map_err(|error| failure("stat", link, error)) {
        Ok(target) => Ok(target.is_dir()),
        Err(error) if is_missing(&error) || is_denied(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Nothing is there, or a file is where a folder should be.
fn is_missing(error: &PlatformError) -> bool {
    matches!(
        error.tag(),
        Some(SystemErrorTag::NotFound | SystemErrorTag::BadResource)
    )
}

fn is_denied(error: &PlatformError) -> bool {
    error.tag() == Some(SystemErrorTag::PermissionDenied)
}

/// `parent` and `name` as text, since [`Path::join`] reads a name such as `C:` as another root.
fn join(parent: &Path, separator: &str, name: &OsStr) -> PathBuf {
    let mut path = parent.as_os_str().to_owned();
    let end = path.as_encoded_bytes().last();
    if end.is_some_and(|end| !is_separator(char::from(*end))) {
        path.push(separator);
    }
    path.push(name);
    path.into()
}
