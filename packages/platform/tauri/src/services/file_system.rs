//! Serves `rsfx::file_system` to the page: its RPCs' payloads in, their wire types out.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rsfx::file_system::{self as fs, File};
use rsfx::platform_error::{self, PlatformError};
use rsfx::schema::{BigInt, Uint8Array};

use crate::tauri_rpcs::*;

type Result<T> = std::result::Result<T, PlatformFailure>;

impl From<PlatformError> for PlatformFailure {
    fn from(error: PlatformError) -> Self {
        match error.reason {
            platform_error::Reason::BadArgument(error) => Self {
                reason: Reason::BadArgument,
                module: error.module.into(),
                method: error.method.into(),
                description: error.description,
                path_or_descriptor: None,
            },
            platform_error::Reason::SystemError(error) => Self {
                reason: error.tag.into(),
                module: error.module.into(),
                method: error.method.into(),
                description: error.description,
                path_or_descriptor: error.path_or_descriptor.map(|value| match value {
                    platform_error::PathOrDescriptor::Path(path) => {
                        PathOrDescriptor::Path(text(&path))
                    }
                    platform_error::PathOrDescriptor::Descriptor(fd) => {
                        PathOrDescriptor::Descriptor(fd)
                    }
                }),
            },
        }
    }
}

impl From<rsfx::SystemErrorTag> for Reason {
    fn from(tag: rsfx::SystemErrorTag) -> Self {
        use rsfx::SystemErrorTag as Tag;
        match tag {
            Tag::AlreadyExists => Self::AlreadyExists,
            Tag::BadResource => Self::BadResource,
            Tag::Busy => Self::Busy,
            Tag::DirectoryNotEmpty => Self::DirectoryNotEmpty,
            Tag::InvalidData => Self::InvalidData,
            Tag::NotFound => Self::NotFound,
            Tag::PermissionDenied => Self::PermissionDenied,
            Tag::TimedOut => Self::TimedOut,
            Tag::UnexpectedEof => Self::UnexpectedEof,
            Tag::Unknown => Self::Unknown,
            Tag::WouldBlock => Self::WouldBlock,
            Tag::WriteZero => Self::WriteZero,
        }
    }
}

impl From<fs::FileInfo> for FileInfo {
    fn from(info: fs::FileInfo) -> Self {
        Self {
            kind: info.kind,
            mtime: info.mtime.map(millis),
            atime: info.atime.map(millis),
            birthtime: info.birthtime.map(millis),
            dev: info.dev.into(),
            ino: info.ino.map(BigInt::from),
            mode: info.mode,
            nlink: info.nlink.map(BigInt::from),
            uid: info.uid,
            gid: info.gid,
            rdev: info.rdev.map(BigInt::from),
            size: info.size.into(),
            blksize: info.blksize.map(BigInt::from),
            blocks: info.blocks.map(BigInt::from),
        }
    }
}

fn text(path: &Path) -> String {
    path.display().to_string()
}

fn millis(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs_f64() * 1000.0,
        Err(before) => -before.duration().as_secs_f64() * 1000.0,
    }
}

/// The page can send any number, `NaN` included; out of range is an error, as in Node.
fn time(millis: f64) -> Result<SystemTime> {
    let offset = Duration::try_from_secs_f64(millis.abs() / 1000.0).ok();
    let time = offset.and_then(|offset| match millis >= 0.0 {
        true => UNIX_EPOCH.checked_add(offset),
        false => UNIX_EPOCH.checked_sub(offset),
    });
    time.ok_or_else(|| bad_argument("utime", "the time is out of range"))
}

fn bad_argument(method: &'static str, description: &str) -> PlatformFailure {
    PlatformError::bad_argument("FileSystem", method, description).into()
}

/// The files one connection holds open. Dropping it, when the connection ends, closes them.
#[derive(Debug, Default)]
pub struct OpenFiles {
    next: AtomicU64,
    files: Mutex<HashMap<u64, File>>,
}

impl OpenFiles {
    fn get(&self, method: &'static str, fd: u64) -> Result<File> {
        let files = self.files.lock().unwrap();
        files
            .get(&fd)
            .cloned()
            .ok_or_else(|| bad_descriptor(method, fd))
    }
}

fn bad_descriptor(method: &'static str, fd: u64) -> PlatformFailure {
    PlatformError::system_error(
        rsfx::SystemErrorTag::BadResource,
        "FileSystem",
        method,
        "bad file descriptor",
    )
    .with_descriptor(fd)
    .into()
}

fn position(method: &'static str, position: Option<BigInt>) -> Result<Option<u64>> {
    position
        .map(|position| {
            position
                .as_str()
                .parse::<u64>()
                .map_err(|_| bad_argument(method, "Cannot read before the start of the file"))
        })
        .transpose()
}

pub async fn access(payload: Access) -> Result<()> {
    let options = fs::AccessOptions {
        readable: payload.readable.unwrap_or(false),
        writable: payload.writable.unwrap_or(false),
    };
    Ok(fs::access_with(payload.path, options).await?)
}

pub async fn copy(payload: CopyPath) -> Result<()> {
    let options = fs::CopyOptions {
        overwrite: payload.overwrite.unwrap_or(false),
        preserve_timestamps: payload.preserve_timestamps.unwrap_or(false),
    };
    Ok(fs::copy_with(payload.from_path, payload.to_path, options).await?)
}

pub async fn copy_file(payload: CopyFile) -> Result<()> {
    Ok(fs::copy_file(payload.from_path, payload.to_path).await?)
}

pub async fn chmod_path(payload: Chmod) -> Result<()> {
    Ok(fs::chmod(payload.path, payload.mode).await?)
}

pub async fn chown_path(payload: Chown) -> Result<()> {
    Ok(fs::chown(payload.path, payload.uid, payload.gid).await?)
}

pub async fn link(payload: Link) -> Result<()> {
    Ok(fs::link(payload.from_path, payload.to_path).await?)
}

pub async fn stat(payload: Stat) -> Result<FileInfo> {
    Ok(fs::stat(payload.path).await?.into())
}

pub async fn lstat(payload: Lstat) -> Result<FileInfo> {
    Ok(fs::lstat(payload.path).await?.into())
}

pub async fn make_directory(payload: MakeDirectory) -> Result<()> {
    let options = fs::MakeDirectoryOptions {
        recursive: payload.recursive.unwrap_or(false),
        mode: payload.mode,
    };
    Ok(fs::make_directory_with(payload.path, options).await?)
}

pub async fn make_temp_directory(payload: MakeTempDirectory) -> Result<String> {
    let options = fs::TempOptions {
        directory: payload.directory.map(Into::into),
        prefix: payload.prefix.unwrap_or_default(),
        suffix: String::new(),
    };
    Ok(text(&fs::make_temp_directory(options).await?))
}

pub async fn make_temp_file(payload: MakeTempFile) -> Result<String> {
    let options = fs::TempOptions {
        directory: payload.directory.map(Into::into),
        prefix: payload.prefix.unwrap_or_default(),
        suffix: payload.suffix.unwrap_or_default(),
    };
    Ok(text(&fs::make_temp_file(options).await?))
}

pub async fn read_directory_names(payload: ReadDirectory) -> Result<Vec<String>> {
    let names = match payload.recursive.unwrap_or(false) {
        true => fs::read_directory_recursive(payload.path).await?,
        false => fs::read_directory(payload.path).await?,
    };
    Ok(names.iter().map(|name| text(name)).collect())
}

pub async fn read_directory_entries(payload: ReadDirectoryEntries) -> Result<Vec<DirectoryEntry>> {
    let entries = fs::read_directory_entries(payload.path).await?;
    Ok(entries
        .into_iter()
        .map(|entry| DirectoryEntry {
            name: entry.name.to_string_lossy().into_owned(),
            kind: entry.kind,
        })
        .collect())
}

pub async fn read_file(payload: ReadFile) -> Result<Uint8Array> {
    Ok(Uint8Array(fs::read_file(payload.path).await?))
}

pub async fn read_link(payload: ReadLink) -> Result<String> {
    Ok(text(&fs::read_link(payload.path).await?))
}

pub async fn real_path_of(payload: RealPath) -> Result<String> {
    Ok(text(&fs::real_path(payload.path).await?))
}

pub async fn remove_path(payload: Remove) -> Result<()> {
    let options = fs::RemoveOptions {
        recursive: payload.recursive.unwrap_or(false),
        force: payload.force.unwrap_or(false),
    };
    Ok(fs::remove_with(payload.path, options).await?)
}

pub async fn rename(payload: Rename) -> Result<()> {
    Ok(fs::rename(payload.from_path, payload.to_path).await?)
}

pub async fn symlink_path(payload: Symlink) -> Result<()> {
    Ok(fs::symlink(payload.from_path, payload.to_path).await?)
}

pub async fn truncate(payload: Truncate) -> Result<()> {
    Ok(fs::truncate(payload.path, payload.length.unwrap_or(0)).await?)
}

pub async fn utimes(payload: Utimes) -> Result<()> {
    Ok(fs::utimes(payload.path, time(payload.atime)?, time(payload.mtime)?).await?)
}

pub async fn write_file(payload: WriteFile) -> Result<()> {
    let options = fs::WriteFileOptions {
        flag: payload.flag.unwrap_or(OpenFlag::Write),
        mode: payload.mode,
    };
    Ok(fs::write_file_with(payload.path, payload.data.0, options).await?)
}

pub async fn open(files: Arc<OpenFiles>, payload: Open) -> Result<u64> {
    let options = fs::OpenOptions {
        flag: payload.flag.unwrap_or_default(),
        mode: payload.mode,
        no_follow: false,
    };
    let file = fs::open_with(payload.path, options).await?;
    let fd = files.next.fetch_add(1, Ordering::Relaxed);
    files.files.lock().unwrap().insert(fd, file);
    Ok(fd)
}

pub fn close(files: &OpenFiles, payload: Close) -> Result<()> {
    files
        .files
        .lock()
        .unwrap()
        .remove(&payload.fd)
        .map(drop)
        .ok_or_else(|| bad_descriptor("close", payload.fd))
}

pub async fn fstat(files: &OpenFiles, payload: Fstat) -> Result<FileInfo> {
    let info = files.get("stat", payload.fd)?.stat().await;
    Ok(info
        .map_err(|error| error.with_descriptor(payload.fd))?
        .into())
}

pub async fn fsync(files: &OpenFiles, payload: Fsync) -> Result<()> {
    let synced = files.get("sync", payload.fd)?.sync().await;
    Ok(synced.map_err(|error| error.with_descriptor(payload.fd))?)
}

pub async fn ftruncate(files: &OpenFiles, payload: Ftruncate) -> Result<()> {
    let file = files.get("truncate", payload.fd)?;
    let truncated = file.truncate(payload.length.unwrap_or(0)).await;
    Ok(truncated.map_err(|error| error.with_descriptor(payload.fd))?)
}

pub async fn read(files: &OpenFiles, payload: Read) -> Result<Uint8Array> {
    let file = files.get("readAlloc", payload.fd)?;
    let at = position("readAlloc", payload.position)?;
    let size = usize::try_from(payload.size)
        .map_err(|_| bad_argument("readAlloc", "size is too large"))?;
    let read = match at {
        Some(at) => file.read_alloc_at(size, at).await,
        None => file.read_alloc(size).await,
    };
    let read = read.map_err(|error| error.with_descriptor(payload.fd))?;
    Ok(Uint8Array(read.unwrap_or_default()))
}

pub async fn write(files: &OpenFiles, payload: Write) -> Result<u64> {
    let file = files.get("write", payload.fd)?;
    let written = match position("write", payload.position)? {
        Some(at) => file.write_at(payload.data.0, at).await,
        None => file.write(payload.data.0).await,
    };
    Ok(written.map_err(|error| error.with_descriptor(payload.fd))? as u64)
}
