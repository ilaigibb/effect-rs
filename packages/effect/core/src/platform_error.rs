//! `effect/PlatformError`: what the operating system refused, or an argument it was never asked
//! about, in one shape for files, processes and anything else that talks to the platform.

use std::error::Error as StdError;
use std::fmt;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::Arc;

pub type Cause = Arc<dyn StdError + Send + Sync>;

/// Every platform module's error, as Effect's `PlatformError`.
#[derive(Clone, Debug)]
pub struct PlatformError {
    pub reason: Reason,
}

#[derive(Clone, Debug)]
pub enum Reason {
    BadArgument(BadArgument),
    SystemError(SystemError),
}

/// An argument refused before the platform was asked.
#[derive(Clone, Debug)]
pub struct BadArgument {
    pub module: &'static str,
    pub method: &'static str,
    pub description: Option<String>,
    pub cause: Option<Cause>,
}

/// What the platform answered.
#[derive(Clone, Debug)]
pub struct SystemError {
    pub tag: SystemErrorTag,
    pub module: &'static str,
    pub method: &'static str,
    pub description: Option<String>,
    pub path_or_descriptor: Option<PathOrDescriptor>,
    pub cause: Option<Cause>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SystemErrorTag {
    AlreadyExists,
    BadResource,
    Busy,
    DirectoryNotEmpty,
    InvalidData,
    NotFound,
    PermissionDenied,
    TimedOut,
    UnexpectedEof,
    Unknown,
    WouldBlock,
    WriteZero,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathOrDescriptor {
    Path(PathBuf),
    Descriptor(u64),
}

impl PlatformError {
    pub fn bad_argument(
        module: &'static str,
        method: &'static str,
        description: impl Into<String>,
    ) -> Self {
        Self {
            reason: Reason::BadArgument(BadArgument {
                module,
                method,
                description: Some(description.into()),
                cause: None,
            }),
        }
    }

    pub fn system_error(
        tag: SystemErrorTag,
        module: &'static str,
        method: &'static str,
        description: impl Into<String>,
    ) -> Self {
        Self {
            reason: Reason::SystemError(SystemError {
                tag,
                module,
                method,
                description: Some(description.into()),
                path_or_descriptor: None,
                cause: None,
            }),
        }
    }

    /// The error of a std call `method` made, kept as the cause. Name the path it was about with
    /// [`with_path`](Self::with_path).
    pub fn from_io(module: &'static str, method: &'static str, error: io::Error) -> Self {
        let tag = SystemErrorTag::of(&error);
        Self::system_error(tag, module, method, error.to_string()).with_cause(error)
    }

    /// Does nothing to a [`BadArgument`], which has no path.
    pub fn with_path(self, path: impl Into<PathBuf>) -> Self {
        self.with_path_or_descriptor(PathOrDescriptor::Path(path.into()))
    }

    /// Does nothing to a [`BadArgument`], which has no descriptor.
    pub fn with_descriptor(self, descriptor: u64) -> Self {
        self.with_path_or_descriptor(PathOrDescriptor::Descriptor(descriptor))
    }

    fn with_path_or_descriptor(mut self, value: PathOrDescriptor) -> Self {
        if let Reason::SystemError(error) = &mut self.reason {
            error.path_or_descriptor = Some(value);
        }
        self
    }

    pub fn with_cause(mut self, cause: impl StdError + Send + Sync + 'static) -> Self {
        let slot = match &mut self.reason {
            Reason::BadArgument(error) => &mut error.cause,
            Reason::SystemError(error) => &mut error.cause,
        };
        *slot = Some(Arc::new(cause));
        self
    }

    /// Why the platform failed; `None` for a [`BadArgument`].
    pub fn tag(&self) -> Option<SystemErrorTag> {
        match &self.reason {
            Reason::BadArgument(_) => None,
            Reason::SystemError(error) => Some(error.tag),
        }
    }
}

impl SystemErrorTag {
    fn of(error: &io::Error) -> Self {
        // What libuv gives a name and std has no kind for.
        #[cfg(windows)]
        match error.raw_os_error() {
            // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION: a program has the file open.
            Some(32 | 33) => return Self::Busy,
            // ERROR_INVALID_NAME and ERROR_BAD_PATHNAME: no file can have that name.
            Some(123 | 161) => return Self::NotFound,
            // ERROR_PRIVILEGE_NOT_HELD, which a symbolic link needs, ERROR_ELEVATION_REQUIRED and
            // ERROR_CANT_ACCESS_FILE.
            Some(1314 | 740 | 1920) => return Self::PermissionDenied,
            _ => {}
        }
        match error.kind() {
            ErrorKind::AlreadyExists => Self::AlreadyExists,
            ErrorKind::IsADirectory | ErrorKind::NotADirectory => Self::BadResource,
            ErrorKind::ResourceBusy => Self::Busy,
            ErrorKind::DirectoryNotEmpty => Self::DirectoryNotEmpty,
            ErrorKind::InvalidData => Self::InvalidData,
            ErrorKind::NotFound => Self::NotFound,
            ErrorKind::PermissionDenied => Self::PermissionDenied,
            ErrorKind::TimedOut => Self::TimedOut,
            ErrorKind::UnexpectedEof => Self::UnexpectedEof,
            ErrorKind::WouldBlock => Self::WouldBlock,
            ErrorKind::WriteZero => Self::WriteZero,
            _ => Self::Unknown,
        }
    }
}

impl fmt::Display for PathOrDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(path) => path.display().fmt(f),
            Self::Descriptor(descriptor) => descriptor.fmt(f),
        }
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let description = match &self.reason {
            Reason::BadArgument(error) => {
                write!(f, "{}.{}", error.module, error.method)?;
                &error.description
            }
            Reason::SystemError(error) => {
                write!(f, "{:?}: {}.{}", error.tag, error.module, error.method)?;
                if let Some(value) = &error.path_or_descriptor {
                    write!(f, " ({value})")?;
                }
                &error.description
            }
        };
        match description {
            Some(description) => write!(f, ": {description}"),
            None => Ok(()),
        }
    }
}

impl StdError for PlatformError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        let cause = match &self.reason {
            Reason::BadArgument(error) => &error.cause,
            Reason::SystemError(error) => &error.cause,
        };
        cause
            .as_deref()
            .map(|cause| cause as &(dyn StdError + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_io_error_reads_as_effect_writes_it() {
        let error = io::Error::new(ErrorKind::NotFound, "no such file");
        let error = PlatformError::from_io("FileSystem", "readFile", error).with_path("a.txt");
        assert_eq!(error.tag(), Some(SystemErrorTag::NotFound));
        assert_eq!(
            error.to_string(),
            "NotFound: FileSystem.readFile (a.txt): no such file"
        );
        assert_eq!(error.source().unwrap().to_string(), "no such file");
    }

    #[test]
    fn a_bad_argument_has_no_tag_or_path() {
        let error = PlatformError::bad_argument("FileSystem", "read", "too large").with_path("a");
        assert_eq!(error.tag(), None);
        assert_eq!(error.to_string(), "FileSystem.read: too large");
    }
}
