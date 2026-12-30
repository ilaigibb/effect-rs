//! `effect/FileSystem`, behaving as `NodeFileSystem` does: the same operations, and the same
//! [`PlatformError`] reasons and method names. Free functions, since nothing swaps the disk.
//! `watch` is behind the feature of that name.
//!
//! Each call runs on tokio's blocking pool, as Node runs its own on libuv's, so one that has
//! started finishes even when its future is dropped. Where Effect takes an options object, the
//! plain name uses its defaults and the `_with` one takes the options.
//!
//! ```ignore
//! use rsfx::file_system::{self as fs, MakeDirectoryOptions};
//!
//! fs::make_directory_with("logs", MakeDirectoryOptions { recursive: true, ..Default::default() }).await?;
//! fs::write_file_string("logs/today.txt", "started").await?;
//! ```

use std::ffi::OsString;
use std::fs::{self, OpenOptions as StdOpenOptions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use futures_core::Stream;
use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::platform_error::Reason;
use crate::schedule::{self, Schedule};
use crate::{PlatformError, Scope, SystemErrorTag, random, retry};

mod glob;
#[cfg(feature = "watch")]
mod watch;

pub use glob::{GlobInput, GlobOptions, glob, glob_with};
#[cfg(feature = "watch")]
pub use watch::{WatchEvent, WatchOptions, WatchStream, watch, watch_with};

pub type Result<A> = std::result::Result<A, PlatformError>;

const MODULE: &str = "FileSystem";

/// Effect's `File.Type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileType {
    File,
    Directory,
    SymbolicLink,
    BlockDevice,
    CharacterDevice,
    #[serde(rename = "FIFO")]
    Fifo,
    Socket,
    Unknown,
}

/// Effect's `File.Info`. On Windows, what std cannot read is `None`, and `dev` is 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub kind: FileType,
    pub mtime: Option<SystemTime>,
    pub atime: Option<SystemTime>,
    pub birthtime: Option<SystemTime>,
    pub dev: u64,
    pub ino: Option<u64>,
    pub mode: u32,
    pub nlink: Option<u64>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub rdev: Option<u64>,
    pub size: u64,
    pub blksize: Option<u64>,
    pub blocks: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub name: OsString,
    pub kind: FileType,
}

/// How a file is opened, as Node's flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpenFlag {
    #[default]
    #[serde(rename = "r")]
    Read,
    #[serde(rename = "r+")]
    ReadWrite,
    #[serde(rename = "w")]
    Write,
    #[serde(rename = "wx")]
    WriteNew,
    #[serde(rename = "w+")]
    WriteRead,
    #[serde(rename = "wx+")]
    WriteReadNew,
    #[serde(rename = "a")]
    Append,
    #[serde(rename = "ax")]
    AppendNew,
    #[serde(rename = "a+")]
    AppendRead,
    #[serde(rename = "ax+")]
    AppendReadNew,
}

impl OpenFlag {
    fn appends(self) -> bool {
        matches!(
            self,
            Self::Append | Self::AppendNew | Self::AppendRead | Self::AppendReadNew
        )
    }

    fn options(self) -> StdOpenOptions {
        let mut options = StdOpenOptions::new();
        match self {
            Self::Read => options.read(true),
            Self::ReadWrite => options.read(true).write(true),
            Self::Write => options.write(true).create(true).truncate(true),
            Self::WriteNew => options.write(true).create_new(true),
            Self::WriteRead => options.read(true).write(true).create(true).truncate(true),
            Self::WriteReadNew => options.read(true).write(true).create_new(true),
            Self::Append => options.append(true).create(true),
            Self::AppendNew => options.append(true).create_new(true),
            Self::AppendRead => options.read(true).append(true).create(true),
            Self::AppendReadNew => options.read(true).append(true).create_new(true),
        };
        options
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AccessOptions {
    pub readable: bool,
    pub writable: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CopyOptions {
    /// Replaces files that exist; they are skipped otherwise.
    pub overwrite: bool,
    pub preserve_timestamps: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MakeDirectoryOptions {
    /// Makes the folders above it too, and accepts one that exists.
    pub recursive: bool,
    /// Ignored on Windows.
    pub mode: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct TempOptions {
    /// Where it goes; the system's temporary folder by default.
    pub directory: Option<PathBuf>,
    pub prefix: String,
    /// The end of a temporary file's name. A temporary directory ignores it.
    pub suffix: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OpenOptions {
    pub flag: OpenFlag,
    /// The mode of a file it makes. Ignored on Windows.
    pub mode: Option<u32>,
    /// Fails with `BadResource` when the path itself is a symbolic link.
    pub no_follow: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RemoveOptions {
    pub recursive: bool,
    /// Succeeds when nothing is there.
    pub force: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct StreamOptions {
    pub bytes_to_read: Option<u64>,
    pub chunk_size: usize,
    pub offset: u64,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            bytes_to_read: None,
            chunk_size: 64 * 1024,
            offset: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WriteFileOptions {
    pub flag: OpenFlag,
    /// The mode of a file it makes. Ignored on Windows.
    pub mode: Option<u32>,
}

impl Default for WriteFileOptions {
    fn default() -> Self {
        Self {
            flag: OpenFlag::Write,
            mode: None,
        }
    }
}

async fn blocking<T: Send + 'static>(
    method: &'static str,
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        // The runtime is shutting down.
        Err(error) => Err(PlatformError::from_io(MODULE, method, error.into())),
    }
}

fn failure(method: &'static str, path: &Path, error: io::Error) -> PlatformError {
    // Windows denies opening a directory as a file, where Node answers `EISDIR`.
    let is_directory = cfg!(windows)
        && matches!(method, "open" | "readFile" | "writeFile" | "truncate")
        && error.kind() == ErrorKind::PermissionDenied
        && path.is_dir();
    let tag = if is_directory || is_link_loop(&error) {
        Some(SystemErrorTag::BadResource)
    } else if cfg!(windows) && method == "stat" && error.raw_os_error() == Some(267) {
        // ERROR_DIRECTORY, for a junction to a file. Node answers `ENOENT`.
        Some(SystemErrorTag::NotFound)
    } else {
        None
    };
    let mut error = PlatformError::from_io(MODULE, method, error).with_path(path);
    if let (Some(tag), Reason::SystemError(error)) = (tag, &mut error.reason) {
        error.tag = tag;
    }
    error
}

/// `ELOOP`, whose `ErrorKind` is unstable.
fn is_link_loop(error: &io::Error) -> bool {
    #[cfg(unix)]
    return error.raw_os_error() == Some(libc::ELOOP);
    // ERROR_CANT_RESOLVE_FILENAME and ERROR_STOPPED_ON_SYMLINK.
    #[cfg(windows)]
    return matches!(error.raw_os_error(), Some(1921 | 681));
}

/// Runs a path call on the blocking pool, naming `method` and the path in its error.
async fn on_path<T: Send + 'static>(
    method: &'static str,
    path: impl AsRef<Path>,
    f: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
) -> Result<T> {
    let path = path.as_ref().to_owned();
    blocking(method, move || {
        f(&path).map_err(|error| failure(method, &path, error))
    })
    .await
}

fn file_type(kind: fs::FileType) -> FileType {
    if kind.is_symlink() {
        return FileType::SymbolicLink;
    }
    if kind.is_file() {
        return FileType::File;
    }
    if kind.is_dir() {
        return FileType::Directory;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if kind.is_block_device() {
            return FileType::BlockDevice;
        }
        if kind.is_char_device() {
            return FileType::CharacterDevice;
        }
        if kind.is_fifo() {
            return FileType::Fifo;
        }
        if kind.is_socket() {
            return FileType::Socket;
        }
    }
    FileType::Unknown
}

#[cfg(unix)]
fn file_info(metadata: &fs::Metadata) -> FileInfo {
    use std::os::unix::fs::MetadataExt;
    FileInfo {
        kind: file_type(metadata.file_type()),
        mtime: metadata.modified().ok(),
        atime: metadata.accessed().ok(),
        birthtime: metadata.created().ok(),
        dev: metadata.dev(),
        ino: Some(metadata.ino()),
        mode: metadata.mode(),
        nlink: Some(metadata.nlink()),
        uid: Some(metadata.uid()),
        gid: Some(metadata.gid()),
        rdev: Some(metadata.rdev()),
        size: metadata.size(),
        blksize: Some(metadata.blksize()),
        blocks: Some(metadata.blocks()),
    }
}

/// What std reads on Windows. libuv's mode there is the file type with `rw` for everyone, or
/// `r` for read-only files; dev, ino and nlink need APIs std keeps unstable.
#[cfg(windows)]
fn file_info(metadata: &fs::Metadata) -> FileInfo {
    let kind = file_type(metadata.file_type());
    let format = match kind {
        FileType::Directory => 0o040000,
        FileType::SymbolicLink => 0o120000,
        _ => 0o100000,
    };
    let permissions = if metadata.permissions().readonly() {
        0o444
    } else {
        0o666
    };
    FileInfo {
        kind,
        mtime: metadata.modified().ok(),
        atime: metadata.accessed().ok(),
        birthtime: metadata.created().ok(),
        dev: 0,
        ino: None,
        mode: format | permissions,
        nlink: None,
        uid: None,
        gid: None,
        rdev: None,
        size: metadata.len(),
        blksize: None,
        blocks: None,
    }
}

fn open_file(path: &Path, options: OpenOptions) -> io::Result<fs::File> {
    let mut std_options = options.flag.options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(mode) = options.mode {
            std_options.mode(mode);
        }
        if options.no_follow {
            std_options.custom_flags(libc::O_NOFOLLOW);
        }
    }
    #[cfg(windows)]
    if options.no_follow {
        use std::os::windows::fs::OpenOptionsExt;
        // Truncating through the flag below would empty nothing but the link, so check first.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const ERROR_STOPPED_ON_SYMLINK: i32 = 681;
        if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink()) {
            return Err(io::Error::from_raw_os_error(ERROR_STOPPED_ON_SYMLINK));
        }
        let file = std_options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        // A link that took the path's place since is open itself, not what it points to.
        return match file.metadata()?.is_symlink() {
            true => Err(io::Error::from_raw_os_error(ERROR_STOPPED_ON_SYMLINK)),
            false => Ok(file),
        };
    }
    std_options.open(path)
}

/// Makes directories that on unix only this user can open.
fn private_directory() -> fs::DirBuilder {
    #[allow(unused_mut, reason = "only unix has a mode to set")]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

fn create_temp_directory(options: &TempOptions) -> io::Result<PathBuf> {
    let directory = match &options.directory {
        Some(directory) => directory.clone(),
        None => std::env::temp_dir(),
    };
    let builder = private_directory();
    loop {
        let path = directory.join(format!("{}{}", options.prefix, random::hex(6)));
        match builder.create(&path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            result => return result.map(|()| path),
        }
    }
}

/// `fs.cp` with `recursive`, `verbatimSymlinks`, and `force` as `overwrite`.
fn copy_all(from: &Path, to: &Path, options: CopyOptions) -> io::Result<()> {
    let is_directory = fs::symlink_metadata(from)?.is_dir();
    let refuse_inside =
        || match is_directory && real_target(to).starts_with(fs::canonicalize(from)?) {
            true => Err(refused("cannot copy a directory to itself or into itself")),
            false => Ok(()),
        };
    refuse_inside()?;
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
        // `missing/../folder` only resolves once `missing` is there.
        refuse_inside()?;
    }
    copy_tree(from, to, options)
}

/// Whether both paths are one name in one folder, links not followed.
fn is_same_entry(a: &Path, b: &Path) -> bool {
    let entry = |path: &Path| {
        let path = std::path::absolute(path).ok()?;
        let name = path.file_name()?.to_owned();
        Some((fs::canonicalize(path.parent()?).ok()?, name))
    };
    let (Some((a_folder, a)), Some((b_folder, b))) = (entry(a), entry(b)) else {
        return false;
    };
    a_folder == b_folder && (a == b || cfg!(windows) && a.eq_ignore_ascii_case(b))
}

fn refused(why: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidInput, why)
}

/// Whether both paths, links followed, are one file. On Windows a hard link does not count.
fn is_same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((fs::metadata(a), fs::metadata(b)), (Ok(a), Ok(b))
            if (a.dev(), a.ino()) == (b.dev(), b.ino()))
    }
    #[cfg(windows)]
    {
        matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
    }
}

/// Where `path` really is, resolving the part of it that exists.
fn real_target(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    path.ancestors()
        .find_map(|ancestor| {
            let real = fs::canonicalize(ancestor).ok()?;
            Some(match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            })
        })
        .unwrap_or(path)
}

/// Never goes through a link in the target, so it stays inside `to`, which is not inside `from`.
fn copy_tree(from: &Path, to: &Path, options: CopyOptions) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    let existing = fs::symlink_metadata(to).ok();
    if metadata.is_dir() {
        match &existing {
            None => private_directory().create(to)?,
            Some(existing) if existing.is_dir() => {}
            Some(_) => return Err(refused("cannot copy a directory over a file or a link")),
        }
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()), options)?;
        }
        // Last, since the source may not let its owner write in it.
        if existing.is_none() && cfg!(unix) {
            fs::set_permissions(to, metadata.permissions())?;
        }
        return Ok(());
    }
    // Reading a pipe would wait for whoever writes to it.
    if !metadata.is_file() && !metadata.is_symlink() {
        return Err(refused("cannot copy a pipe, a socket or a device"));
    }
    let link = match metadata.is_symlink() {
        true => Some(fs::read_link(from)?),
        false => None,
    };
    if let Some(existing) = existing {
        if existing.is_dir() {
            return Err(refused("cannot copy a file over a directory"));
        }
        // Replacing a link leaves what it points to alone, but it may be the link itself.
        let is_itself = match existing.is_symlink() {
            true => is_same_entry(from, to),
            false => is_same_file(from, to),
        };
        if is_itself {
            return Err(refused("cannot copy a file to itself"));
        }
        if !options.overwrite {
            return Ok(());
        }
        match is_directory_link(&existing) {
            true => fs::remove_dir(to)?,
            false => fs::remove_file(to)?,
        }
    }
    if let Some(target) = link {
        return make_symlink(&target, to);
    }
    fs::copy(from, to)?;
    if options.preserve_timestamps {
        set_file_times(to, metadata.accessed()?, metadata.modified()?)?;
    }
    Ok(())
}

#[cfg(unix)]
fn make_symlink(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// Like Node, a link to a directory is a directory link; the target is read relative to the link.
#[cfg(windows)]
fn make_symlink(target: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    // Windows cannot follow a relative link written with `/`.
    let target = target.as_os_str().encode_wide().map(|unit| match unit {
        0x2f => 0x5c,
        unit => unit,
    });
    let target = OsString::from_wide(&target.collect::<Vec<_>>());
    let resolved = path.parent().unwrap_or(Path::new("")).join(&target);
    if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}

/// By path, since the owner of a file may change its times without being allowed to open it.
#[cfg(unix)]
fn set_file_times(path: &Path, atime: SystemTime, mtime: SystemTime) -> io::Result<()> {
    let path = c_path(path)?;
    let times = [timespec(atime)?, timespec(mtime)?];
    // SAFETY: `path` is a C string and `times` two timespecs, and both outlive the call.
    match unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(unix)]
fn timespec(time: SystemTime) -> io::Result<libc::timespec> {
    let (seconds, nanoseconds) = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => (i64::try_from(after.as_secs()), after.subsec_nanos()),
        // Nanoseconds count forward, so the seconds go one further back.
        Err(before) => {
            let before = before.duration();
            let seconds = i64::try_from(before.as_secs()).map(|seconds| -seconds);
            match before.subsec_nanos() {
                0 => (seconds, 0),
                nanoseconds => (
                    seconds.map(|seconds| seconds - 1),
                    1_000_000_000 - nanoseconds,
                ),
            }
        }
    };
    let out_of_range = |_| io::Error::new(ErrorKind::InvalidInput, "the time is out of range");
    // SAFETY: a timespec is plain numbers, and some targets give it private padding.
    let mut timespec: libc::timespec = unsafe { std::mem::zeroed() };
    timespec.tv_sec = seconds.map_err(out_of_range)? as _;
    timespec.tv_nsec = nanoseconds as _;
    Ok(timespec)
}

#[cfg(unix)]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::CString::new(path.as_os_str().as_bytes())?)
}

#[cfg(windows)]
fn set_file_times(path: &Path, atime: SystemTime, mtime: SystemTime) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    /// Lets a directory open too.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    StdOpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?
        .set_times(fs::FileTimes::new().set_accessed(atime).set_modified(mtime))
}

/// Whether the caller may use `path`, or only whether it exists with [`access`].
pub async fn access_with(path: impl AsRef<Path>, options: AccessOptions) -> Result<()> {
    on_path("access", path, move |path| {
        #[cfg(unix)]
        {
            let path = c_path(path)?;
            let mut mode = libc::F_OK;
            if options.readable {
                mode |= libc::R_OK;
            }
            if options.writable {
                mode |= libc::W_OK;
            }
            // SAFETY: `path` is a C string that outlives the call.
            match unsafe { libc::access(path.as_ptr(), mode) } {
                0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        }
        // Windows has no such question. As libuv, a file is writable unless it is read-only.
        #[cfg(windows)]
        {
            let metadata = fs::metadata(path)?;
            if options.writable && !metadata.is_dir() && metadata.permissions().readonly() {
                return Err(ErrorKind::PermissionDenied.into());
            }
            Ok(())
        }
    })
    .await
}

pub async fn access(path: impl AsRef<Path>) -> Result<()> {
    access_with(path, AccessOptions::default()).await
}

/// Whether anything is there. Not being allowed to look is an error, not `false`.
pub async fn exists(path: impl AsRef<Path>) -> Result<bool> {
    match access(path).await {
        Ok(()) => Ok(true),
        Err(error) if error.tag() == Some(SystemErrorTag::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Copies a file, a link itself, or a directory with everything in it.
pub async fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    copy_with(from, to, CopyOptions::default()).await
}

pub async fn copy_with(
    from: impl AsRef<Path>,
    to: impl AsRef<Path>,
    options: CopyOptions,
) -> Result<()> {
    let to = to.as_ref().to_owned();
    on_path("copy", from, move |from| copy_all(from, &to, options)).await
}

/// Copies one file over whatever file is at `to`.
pub async fn copy_file(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    let to = to.as_ref().to_owned();
    on_path("copyFile", from, move |from| {
        // std empties the target before it reads.
        match is_same_file(from, &to) {
            true => Ok(()),
            // std calls this an invalid argument.
            false if cfg!(unix) && from.is_dir() => Err(ErrorKind::IsADirectory.into()),
            false => fs::copy(from, &to).map(drop),
        }
    })
    .await
}

/// Windows only knows read-only: it is cleared when the owner may write, as libuv does.
pub async fn chmod(path: impl AsRef<Path>, mode: u32) -> Result<()> {
    on_path("chmod", path, move |path| {
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            fs::Permissions::from_mode(mode)
        };
        #[cfg(windows)]
        let permissions = {
            let mut permissions = fs::metadata(path)?.permissions();
            permissions.set_readonly(mode & 0o200 == 0);
            permissions
        };
        fs::set_permissions(path, permissions)
    })
    .await
}

/// Does nothing on Windows, as libuv.
pub async fn chown(path: impl AsRef<Path>, uid: u32, gid: u32) -> Result<()> {
    on_path("chown", path, move |path| {
        #[cfg(unix)]
        return std::os::unix::fs::chown(path, Some(uid), Some(gid));
        #[cfg(windows)]
        {
            let _ = (path, uid, gid);
            Ok(())
        }
    })
    .await
}

/// Makes `to` a hard link to `from`.
pub async fn link(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    let to = to.as_ref().to_owned();
    on_path("link", from, move |from| fs::hard_link(from, to)).await
}

pub async fn stat(path: impl AsRef<Path>) -> Result<FileInfo> {
    on_path("stat", path, |path| Ok(file_info(&fs::metadata(path)?))).await
}

/// [`stat`], of a symbolic link itself.
pub async fn lstat(path: impl AsRef<Path>) -> Result<FileInfo> {
    on_path("lstat", path, |path| {
        Ok(file_info(&fs::symlink_metadata(path)?))
    })
    .await
}

pub async fn make_directory(path: impl AsRef<Path>) -> Result<()> {
    make_directory_with(path, MakeDirectoryOptions::default()).await
}

pub async fn make_directory_with(
    path: impl AsRef<Path>,
    options: MakeDirectoryOptions,
) -> Result<()> {
    on_path("makeDirectory", path, move |path| {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(options.recursive);
        #[cfg(unix)]
        if let Some(mode) = options.mode {
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
        }
        builder.create(path)
    })
    .await
}

/// A new empty directory, which on unix only this user can open. Whoever asks removes it.
pub async fn make_temp_directory(options: TempOptions) -> Result<PathBuf> {
    temp("makeTempDirectory", options, create_temp_directory).await
}

/// [`make_temp_directory`], removed when `scope` closes.
pub async fn make_temp_directory_scoped(scope: &Scope, options: TempOptions) -> Result<PathBuf> {
    let scope = scope.clone();
    temp("makeTempDirectoryScoped", options, move |options| {
        let path = create_temp_directory(options)?;
        remove_with_scope(&scope, path.clone());
        Ok(path)
    })
    .await
}

/// A new empty file, in a temporary directory of its own. Whoever asks removes both.
pub async fn make_temp_file(options: TempOptions) -> Result<PathBuf> {
    temp("makeTempFile", options, |options| {
        let directory = create_temp_directory(options)?;
        create_temp_file(&directory, options).inspect_err(|_| {
            // The error that matters is why there is no file.
            let _ = fs::remove_dir(&directory);
        })
    })
    .await
}

/// [`make_temp_file`], removed with its directory when `scope` closes.
pub async fn make_temp_file_scoped(scope: &Scope, options: TempOptions) -> Result<PathBuf> {
    let scope = scope.clone();
    temp("makeTempFileScoped", options, move |options| {
        let directory = create_temp_directory(options)?;
        remove_with_scope(&scope, directory.clone());
        create_temp_file(&directory, options)
    })
    .await
}

fn create_temp_file(directory: &Path, options: &TempOptions) -> io::Result<PathBuf> {
    let path = directory.join(format!("{}{}", random::hex(12), options.suffix));
    fs::File::create(&path)?;
    Ok(path)
}

async fn temp(
    method: &'static str,
    options: TempOptions,
    create: impl FnOnce(&TempOptions) -> io::Result<PathBuf> + Send + 'static,
) -> Result<PathBuf> {
    let directory = options.directory.clone().unwrap_or_default();
    on_path(method, directory, move |_| create(&options)).await
}

/// Called where the directory is made, so a caller that stops waiting still leaves nothing behind.
fn remove_with_scope(scope: &Scope, path: PathBuf) {
    scope.add_finalizer(async move {
        let options = RemoveOptions {
            recursive: true,
            force: true,
        };
        // A call goes on when its future is dropped, and what it makes keeps the directory.
        let policy = schedule::Options::new()
            .schedule(Schedule::exponential(Duration::from_millis(10)).up_to_times(8))
            .r#while(|error: &PlatformError| {
                error.tag() == Some(SystemErrorTag::DirectoryNotEmpty)
            });
        if let Err(error) = retry(|| remove_with(&path, options), policy).await {
            tracing::warn!(%error, "a temporary directory was left behind");
        }
    });
}

pub async fn open(path: impl AsRef<Path>) -> Result<File> {
    open_with(path, OpenOptions::default()).await
}

/// The file closes when it is dropped, where Effect's closes with a scope.
pub async fn open_with(path: impl AsRef<Path>, options: OpenOptions) -> Result<File> {
    let opened = path.as_ref().to_owned();
    on_path("open", path, move |path| {
        Ok(File(Arc::new(OpenFile {
            file: open_file(path, options)?,
            path: opened,
            appends: options.flag.appends(),
            cursor: Mutex::new(Cursor::At(0)),
            turn: Mutex::new(()),
        })))
    })
    .await
}

/// The names in a directory.
pub async fn read_directory(path: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
    on_path("readDirectory", path, |path| list(path, false)).await
}

/// The paths, from `path`, of everything in it and in the directories below.
pub async fn read_directory_recursive(path: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
    on_path("readDirectory", path, |path| list(path, true)).await
}

fn list(root: &Path, recursive: bool) -> io::Result<Vec<PathBuf>> {
    let mut names = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let name = relative.join(entry.file_name());
            if recursive && entry.file_type()?.is_dir() {
                pending.push(name.clone());
            }
            names.push(name);
        }
    }
    Ok(names)
}

pub async fn read_directory_entries(path: impl AsRef<Path>) -> Result<Vec<DirectoryEntry>> {
    on_path("readDirectoryEntries", path, |path| {
        fs::read_dir(path)?
            .map(|entry| {
                let entry = entry?;
                Ok(DirectoryEntry {
                    name: entry.file_name(),
                    kind: file_type(entry.file_type()?),
                })
            })
            .collect()
    })
    .await
}

pub async fn read_file(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    on_path("readFile", path, |path| fs::read(path)).await
}

/// Reads text as JavaScript's `TextDecoder` does: without a byte order mark, and with U+FFFD for
/// bytes that are not UTF-8. To refuse those, check what [`read_file`] answers.
pub async fn read_file_string(path: impl AsRef<Path>) -> Result<String> {
    let bytes = read_file(path).await?;
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    Ok(match text.strip_prefix('\u{feff}') {
        Some(text) => text.to_owned(),
        None => text,
    })
}

pub async fn read_link(path: impl AsRef<Path>) -> Result<PathBuf> {
    on_path("readLink", path, |path| fs::read_link(path)).await
}

/// The absolute path with every link resolved. On Windows without the `\\?\` that
/// `std::fs::canonicalize` adds.
pub async fn real_path(path: impl AsRef<Path>) -> Result<PathBuf> {
    on_path("realPath", path, |path| {
        let real = fs::canonicalize(path)?;
        let Some(rest) = real.to_str().and_then(|real| real.strip_prefix(r"\\?\")) else {
            return Ok(real);
        };
        Ok(match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}").into(),
            None => rest.into(),
        })
    })
    .await
}

/// Removes a file, a link or an empty directory.
pub async fn remove(path: impl AsRef<Path>) -> Result<()> {
    remove_with(path, RemoveOptions::default()).await
}

pub async fn remove_with(path: impl AsRef<Path>, options: RemoveOptions) -> Result<()> {
    // `link/` would be the folder the link points to.
    let path: PathBuf = path.as_ref().components().collect();
    let removed = on_path("remove", path, move |path| {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.is_dir() && options.recursive {
            fs::remove_dir_all(path)
        } else if metadata.is_dir() || is_directory_link(&metadata) {
            fs::remove_dir(path)
        } else {
            fs::remove_file(path)
        }
    })
    .await;
    match removed {
        Err(error) if options.force && error.tag() == Some(SystemErrorTag::NotFound) => Ok(()),
        removed => removed,
    }
}

/// Windows deletes a link to a directory, junctions included, as a directory.
fn is_directory_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    return std::os::windows::fs::FileTypeExt::is_symlink_dir(&metadata.file_type());
    #[cfg(unix)]
    {
        let _ = metadata;
        false
    }
}

/// Moves `from` to `to`, over a file that is there.
pub async fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    let to = to.as_ref().to_owned();
    on_path("rename", from, move |from| fs::rename(from, to)).await
}

/// Reads a file in chunks.
pub fn stream(path: impl AsRef<Path>) -> FileStream {
    stream_with(path, StreamOptions::default())
}

pub fn stream_with(path: impl AsRef<Path>, options: StreamOptions) -> FileStream {
    let path = path.as_ref().to_owned();
    let chunk_size = options.chunk_size.max(1);
    let remaining = options.bytes_to_read.unwrap_or(u64::MAX);
    FileStream {
        chunk_size,
        remaining,
        next: Some(Box::pin(async move {
            let file = open(path).await?;
            file.seek(options.offset);
            next_chunk(file, chunk_size, remaining).await
        })),
    }
}

type Chunk = Option<(File, Vec<u8>)>;

async fn next_chunk(file: File, chunk_size: usize, remaining: u64) -> Result<Chunk> {
    let size = usize::try_from(remaining).map_or(chunk_size, |remaining| remaining.min(chunk_size));
    Ok(file.read_alloc(size).await?.map(|chunk| (file, chunk)))
}

/// Stream returned by [`stream`]. It ends after its first error.
pub struct FileStream {
    chunk_size: usize,
    remaining: u64,
    next: Option<BoxFuture<'static, Result<Chunk>>>,
}

impl Stream for FileStream {
    type Item = Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(next) = &mut self.next else {
            return Poll::Ready(None);
        };
        let result = std::task::ready!(next.as_mut().poll(cx));
        self.next = None;
        Poll::Ready(match result {
            Ok(Some((file, chunk))) => {
                self.remaining -= chunk.len() as u64;
                self.next = Some(Box::pin(next_chunk(file, self.chunk_size, self.remaining)));
                Some(Ok(chunk))
            }
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        })
    }
}

/// Makes `to` a symbolic link to `from`, which is read relative to the link.
pub async fn symlink(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<()> {
    let target = from.as_ref().to_owned();
    on_path("symlink", to, move |path| make_symlink(&target, path)).await
}

/// Cuts a file, or fills it with zeros, to `length` bytes.
pub async fn truncate(path: impl AsRef<Path>, length: u64) -> Result<()> {
    on_path("truncate", path, move |path| {
        StdOpenOptions::new()
            .write(true)
            .open(path)?
            .set_len(length)
    })
    .await
}

pub async fn utimes(path: impl AsRef<Path>, atime: SystemTime, mtime: SystemTime) -> Result<()> {
    // Node's method name.
    on_path("utime", path, move |path| {
        set_file_times(path, atime, mtime)
    })
    .await
}

/// Writes `data` over the file, making it if needed. A reader, or a crash, can see it half
/// written. When that matters, write another file, [`sync`](File::sync) it, and [`rename`] it over
/// this one.
pub async fn write_file(path: impl AsRef<Path>, data: impl Into<Vec<u8>>) -> Result<()> {
    write_file_with(path, data, WriteFileOptions::default()).await
}

pub async fn write_file_with(
    path: impl AsRef<Path>,
    data: impl Into<Vec<u8>>,
    options: WriteFileOptions,
) -> Result<()> {
    let data = data.into();
    let options = OpenOptions {
        flag: options.flag,
        mode: options.mode,
        no_follow: false,
    };
    on_path("writeFile", path, move |path| {
        open_file(path, options)?.write_all(&data)
    })
    .await
}

pub async fn write_file_string(path: impl AsRef<Path>, data: impl Into<String>) -> Result<()> {
    write_file(path, data.into()).await
}

pub async fn write_file_string_with(
    path: impl AsRef<Path>,
    data: impl Into<String>,
    options: WriteFileOptions,
) -> Result<()> {
    write_file_with(path, data.into(), options).await
}

/// Where the next read or write without a position goes.
#[derive(Clone, Copy, PartialEq)]
enum Cursor {
    At(u64),
    /// A pipe, a socket or a terminal, which has no positions.
    Sequential,
}

struct OpenFile {
    file: fs::File,
    path: PathBuf,
    appends: bool,
    cursor: Mutex<Cursor>,
    /// Held by whoever reads or writes at the cursor, so `cursor` itself is never held for long.
    turn: Mutex<()>,
}

/// An open file, as Effect's `File`. It closes when its last clone is dropped; clones share one
/// cursor, which calls that name a position never move.
#[derive(Clone)]
pub struct File(Arc<OpenFile>);

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("File").field(&self.0.path).finish()
    }
}

impl OpenFile {
    /// Runs a read or write at the cursor and moves it by the bytes done. A file that turns out
    /// to have no positions is used in order from then on, without a turn: a pipe's read waits
    /// for a write.
    fn at_cursor(&self, mut f: impl FnMut(Option<u64>) -> io::Result<usize>) -> io::Result<usize> {
        let turn = self.turn.lock().unwrap();
        let start = *self.cursor.lock().unwrap();
        if let Cursor::At(position) = start {
            match f(Some(position)) {
                Err(error) if error.kind() == ErrorKind::NotSeekable => {
                    *self.cursor.lock().unwrap() = Cursor::Sequential;
                }
                result => {
                    let done = result?;
                    let mut cursor = self.cursor.lock().unwrap();
                    // A seek to elsewhere since then wins.
                    if *cursor == start {
                        *cursor = Cursor::At(position.saturating_add(done as u64));
                    }
                    return Ok(done);
                }
            }
        }
        drop(turn);
        f(None)
    }

    fn read(&self, buffer: &mut [u8], at: Option<u64>) -> io::Result<usize> {
        match at {
            #[cfg(unix)]
            Some(at) => std::os::unix::fs::FileExt::read_at(&self.file, buffer, at),
            #[cfg(windows)]
            Some(at) => std::os::windows::fs::FileExt::seek_read(&self.file, buffer, at),
            None => (&self.file).read(buffer),
        }
    }

    fn write(&self, data: &[u8], at: Option<u64>) -> io::Result<usize> {
        match at {
            #[cfg(unix)]
            Some(at) => std::os::unix::fs::FileExt::write_at(&self.file, data, at),
            #[cfg(windows)]
            Some(at) => std::os::windows::fs::FileExt::seek_write(&self.file, data, at),
            None => (&self.file).write(data),
        }
    }

    fn write_next(&self, data: &[u8]) -> io::Result<usize> {
        match self.appends {
            true => self.write(data, None),
            false => self.at_cursor(|at| self.write(data, at)),
        }
    }

    /// A buffer for a read of `size`, not much longer than a file is. A length of 0 can be a lie,
    /// as `/proc`'s is.
    fn buffer(&self, size: usize) -> io::Result<Vec<u8>> {
        const AT_LEAST: u64 = 64 * 1024;
        let size = match self.file.metadata() {
            Ok(metadata) if metadata.is_file() => {
                size.min(usize::try_from(metadata.len().max(AT_LEAST)).unwrap_or(usize::MAX))
            }
            _ => size,
        };
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(size)
            .map_err(|_| io::Error::new(ErrorKind::OutOfMemory, "the read is too large"))?;
        buffer.resize(size, 0);
        Ok(buffer)
    }
}

impl File {
    async fn call<T: Send + 'static>(
        &self,
        method: &'static str,
        f: impl FnOnce(&OpenFile) -> io::Result<T> + Send + 'static,
    ) -> Result<T> {
        let open = Arc::clone(&self.0);
        blocking(method, move || {
            f(&open).map_err(|error| {
                PlatformError::from_io(MODULE, method, error).with_path(&open.path)
            })
        })
        .await
    }

    pub async fn stat(&self) -> Result<FileInfo> {
        self.call("stat", |open| Ok(file_info(&open.file.metadata()?)))
            .await
    }

    /// Moves the cursor to `offset` bytes from the start.
    pub fn seek(&self, offset: u64) {
        let mut cursor = self.0.cursor.lock().unwrap();
        if let Cursor::At(position) = &mut *cursor {
            *position = offset;
        }
    }

    /// Moves the cursor by `offset` bytes, and answers where it is.
    pub fn seek_by(&self, offset: i64) -> Result<u64> {
        let mut cursor = self.0.cursor.lock().unwrap();
        let position = match *cursor {
            Cursor::At(position) => position,
            Cursor::Sequential => 0,
        };
        let position = position.checked_add_signed(offset).ok_or_else(|| {
            let description = "Cannot seek before the start of the file";
            PlatformError::bad_argument(MODULE, "seek", description)
        })?;
        if let Cursor::At(at) = &mut *cursor {
            *at = position;
        }
        Ok(position)
    }

    /// Waits until everything written is on the disk.
    pub async fn sync(&self) -> Result<()> {
        self.call("sync", |open| open.file.sync_all()).await
    }

    /// Up to `size` bytes from the cursor; `None` at the end of the file. Dropped while it waits,
    /// it still moves the cursor.
    pub async fn read_alloc(&self, size: usize) -> Result<Option<Vec<u8>>> {
        self.call("readAlloc", move |open| {
            let mut buffer = open.buffer(size)?;
            let read = open.at_cursor(|at| open.read(&mut buffer, at))?;
            buffer.truncate(read);
            Ok((read > 0).then_some(buffer))
        })
        .await
    }

    /// Up to `size` bytes from `position`; `None` at the end of the file.
    pub async fn read_alloc_at(&self, size: usize, position: u64) -> Result<Option<Vec<u8>>> {
        self.call("readAlloc", move |open| {
            let mut buffer = open.buffer(size)?;
            let read = open.read(&mut buffer, Some(position))?;
            buffer.truncate(read);
            Ok((read > 0).then_some(buffer))
        })
        .await
    }

    /// Cuts the file, or fills it with zeros, to `length` bytes.
    pub async fn truncate(&self, length: u64) -> Result<()> {
        self.call("truncate", move |open| {
            let _turn = open.turn.lock().unwrap();
            open.file.set_len(length)?;
            if !open.appends
                && let Cursor::At(position) = &mut *open.cursor.lock().unwrap()
            {
                *position = length.min(*position);
            }
            Ok(())
        })
        .await
    }

    /// Writes at the cursor, or at the end of a file opened to append, and answers how many bytes
    /// were written, which can be fewer than given.
    pub async fn write(&self, data: impl Into<Vec<u8>>) -> Result<usize> {
        let data = data.into();
        self.call("write", move |open| open.write_next(&data)).await
    }

    /// [`write`](Self::write) at `position`.
    pub async fn write_at(&self, data: impl Into<Vec<u8>>, position: u64) -> Result<usize> {
        let data = data.into();
        self.call("write", move |open| open.write(&data, Some(position)))
            .await
    }

    /// [`write`](Self::write) until all of it is written.
    pub async fn write_all(&self, data: impl Into<Vec<u8>>) -> Result<()> {
        let data = data.into();
        self.call("writeAll", move |open| {
            let mut rest = &data[..];
            while !rest.is_empty() {
                match open.write_next(rest) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(written) => rest = &rest[written..],
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })
        .await
    }
}
