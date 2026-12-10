//! `FileSystem` on std, behaving as `NodeFileSystem` does: the same operations, the same
//! `PlatformError` reasons and methods. Blocking calls run on tokio's blocking pool.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rsfx::schema::{BigInt, Uint8Array};

use crate::tauri_rpcs::*;

type Result<T> = std::result::Result<T, PlatformFailure>;

/// The files one connection holds open. Dropping it, when the connection ends, closes them.
#[derive(Debug, Default)]
pub struct OpenFiles {
    next: AtomicU64,
    files: Mutex<HashMap<u64, Arc<File>>>,
}

impl OpenFiles {
    fn get(&self, method: &str, fd: u64) -> Result<Arc<File>> {
        let files = self.files.lock().unwrap();
        files.get(&fd).cloned().ok_or_else(|| PlatformFailure {
            reason: Reason::BadResource,
            module: "FileSystem".into(),
            method: method.into(),
            description: Some("bad file descriptor".into()),
            path_or_descriptor: Some(PathOrDescriptor::Descriptor(fd)),
        })
    }
}

/// Runs `f` on the blocking pool, as Node runs file calls on libuv's.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f)
        .await
        .expect("a file system call panicked")
}

fn failure(method: &str, path: &Path, error: io::Error) -> PlatformFailure {
    let reason = match error.kind() {
        ErrorKind::NotFound => Reason::NotFound,
        ErrorKind::PermissionDenied if path.is_dir() => Reason::BadResource,
        ErrorKind::PermissionDenied => Reason::PermissionDenied,
        ErrorKind::AlreadyExists => Reason::AlreadyExists,
        ErrorKind::IsADirectory | ErrorKind::NotADirectory => Reason::BadResource,
        ErrorKind::ResourceBusy => Reason::Busy,
        ErrorKind::DirectoryNotEmpty => Reason::DirectoryNotEmpty,
        _ => Reason::Unknown,
    };
    PlatformFailure {
        reason,
        module: "FileSystem".into(),
        method: method.into(),
        description: Some(error.to_string()),
        path_or_descriptor: Some(PathOrDescriptor::Path(path.display().to_string())),
    }
}

fn fd_failure(method: &str, fd: u64, error: io::Error) -> PlatformFailure {
    PlatformFailure {
        path_or_descriptor: Some(PathOrDescriptor::Descriptor(fd)),
        ..failure(method, Path::new(""), error)
    }
}

fn bad_argument(method: &str, description: &str) -> PlatformFailure {
    PlatformFailure {
        reason: Reason::BadArgument,
        module: "FileSystem".into(),
        method: method.into(),
        description: Some(description.into()),
        path_or_descriptor: None,
    }
}

/// Runs a path call on the blocking pool, naming `method` and the path in its error.
async fn on_path<T: Send + 'static>(
    method: &'static str,
    path: String,
    f: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
) -> Result<T> {
    blocking(move || {
        let path = PathBuf::from(path);
        f(&path).map_err(|error| failure(method, &path, error))
    })
    .await
}

fn millis(time: io::Result<SystemTime>) -> Option<f64> {
    let time = time.ok()?;
    Some(match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs_f64() * 1000.0,
        Err(before) => -before.duration().as_secs_f64() * 1000.0,
    })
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
        mtime: millis(metadata.modified()),
        atime: millis(metadata.accessed()),
        birthtime: millis(metadata.created()),
        dev: BigInt::from(metadata.dev()),
        ino: Some(BigInt::from(metadata.ino())),
        mode: metadata.mode(),
        nlink: Some(BigInt::from(metadata.nlink())),
        uid: Some(metadata.uid()),
        gid: Some(metadata.gid()),
        rdev: Some(BigInt::from(metadata.rdev())),
        size: BigInt::from(metadata.size()),
        blksize: Some(BigInt::from(metadata.blksize())),
        blocks: Some(BigInt::from(metadata.blocks())),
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
        mtime: millis(metadata.modified()),
        atime: millis(metadata.accessed()),
        birthtime: millis(metadata.created()),
        dev: BigInt::from(0u64),
        ino: None,
        mode: format | permissions,
        nlink: None,
        uid: None,
        gid: None,
        rdev: None,
        size: BigInt::from(metadata.len()),
        blksize: None,
        blocks: None,
    }
}

fn open_options(flag: OpenFlag) -> OpenOptions {
    let mut options = OpenOptions::new();
    match flag {
        OpenFlag::Read => options.read(true),
        OpenFlag::ReadWrite => options.read(true).write(true),
        OpenFlag::Write => options.write(true).create(true).truncate(true),
        OpenFlag::WriteNew => options.write(true).create_new(true),
        OpenFlag::WriteRead => options.read(true).write(true).create(true).truncate(true),
        OpenFlag::WriteReadNew => options.read(true).write(true).create_new(true),
        OpenFlag::Append => options.append(true).create(true),
        OpenFlag::AppendNew => options.append(true).create_new(true),
        OpenFlag::AppendRead => options.read(true).append(true).create(true),
        OpenFlag::AppendReadNew => options.read(true).append(true).create_new(true),
    };
    options
}

fn with_mode(options: &mut OpenOptions, mode: Option<u32>) -> &mut OpenOptions {
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options
}

/// A name no other temporary file has, as Node's `mkdtemp` makes six characters.
pub(crate) fn random_name(length: usize) -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut name = String::with_capacity(length);
    while name.len() < length {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        name.push_str(&format!("{:016x}", hasher.finish()));
    }
    name.truncate(length);
    name
}

fn create_temp_directory(directory: Option<String>, prefix: Option<String>) -> io::Result<PathBuf> {
    let directory = directory.map_or_else(std::env::temp_dir, PathBuf::from);
    let prefix = prefix.unwrap_or_default();
    loop {
        let path = directory.join(format!("{prefix}{}", random_name(6)));
        match fs::create_dir(&path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            result => return result.map(|()| path),
        }
    }
}

/// `fs.cp` with `recursive`, `verbatimSymlinks`, and `force` as `overwrite`: an existing
/// destination is skipped unless overwritten.
fn copy_tree(from: &Path, to: &Path, overwrite: bool, preserve: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_dir() {
        match fs::create_dir(to) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            result => result?,
        }
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(
                &entry.path(),
                &to.join(entry.file_name()),
                overwrite,
                preserve,
            )?;
        }
        return Ok(());
    }
    if fs::symlink_metadata(to).is_ok() {
        if !overwrite {
            return Ok(());
        }
        fs::remove_file(to)?;
    }
    if metadata.is_symlink() {
        return symlink(&fs::read_link(from)?, to);
    }
    fs::copy(from, to)?;
    if preserve {
        let times = fs::FileTimes::new()
            .set_accessed(metadata.accessed()?)
            .set_modified(metadata.modified()?);
        File::options().write(true).open(to)?.set_times(times)?;
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// Like Node, a link to a directory is a directory link; the target is read relative to the link.
#[cfg(windows)]
fn symlink(target: &Path, path: &Path) -> io::Result<()> {
    let resolved = path.parent().unwrap_or(Path::new("")).join(target);
    if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}

fn read_directory(root: &Path, recursive: bool) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let name = relative.join(entry.file_name());
            if recursive && entry.file_type()?.is_dir() {
                pending.push(name.clone());
            }
            names.push(name.display().to_string());
        }
        if !recursive {
            break;
        }
    }
    Ok(names)
}

fn remove(path: &Path, recursive: bool, force: bool) -> io::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && recursive => fs::remove_dir_all(path),
        Ok(metadata) if metadata.is_dir() => fs::remove_dir(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if force && error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Node's `realpath.native` gives `C:\...`, without the `\\?\` that `canonicalize` adds.
fn real_path(path: &Path) -> io::Result<String> {
    let real = fs::canonicalize(path)?.display().to_string();
    Ok(match real.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_owned(),
        },
        None => real,
    })
}

fn set_times(path: &Path, atime: f64, mtime: f64) -> io::Result<()> {
    // The page can send any number, `NaN` included; out of range is an error, as in Node.
    let time = |ms: f64| {
        let offset = Duration::try_from_secs_f64(ms.abs() / 1000.0).ok();
        let time = offset.and_then(|offset| match ms >= 0.0 {
            true => UNIX_EPOCH.checked_add(offset),
            false => UNIX_EPOCH.checked_sub(offset),
        });
        time.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the time is out of range"))
    };
    let times = fs::FileTimes::new()
        .set_accessed(time(atime)?)
        .set_modified(time(mtime)?);
    let mut options = OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS so directories open too.
        options.access_mode(0x100).custom_flags(0x0200_0000);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(path)?.set_times(times)
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Windows only knows read-only: libuv clears it when the owner may write.
#[cfg(windows)]
fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(mode & 0o200 == 0);
    fs::set_permissions(path, permissions)
}

#[cfg(unix)]
fn chown(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    std::os::unix::fs::chown(path, Some(uid), Some(gid))
}

/// libuv does nothing on Windows.
#[cfg(windows)]
fn chown(_: &Path, _: u32, _: u32) -> io::Result<()> {
    Ok(())
}

fn position(method: &str, position: Option<BigInt>) -> Result<Option<u64>> {
    position
        .map(|position| {
            position
                .as_str()
                .parse::<u64>()
                .map_err(|_| bad_argument(method, "Cannot read before the start of the file"))
        })
        .transpose()
}

#[cfg(unix)]
fn read_at(file: &File, buffer: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, at)
}

#[cfg(windows)]
fn read_at(file: &File, buffer: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, at)
}

#[cfg(unix)]
fn write_at(file: &File, buffer: &[u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, buffer, at)
}

#[cfg(windows)]
fn write_at(file: &File, buffer: &[u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, buffer, at)
}

pub async fn access(payload: Access) -> Result<()> {
    let writable = payload.writable.unwrap_or(false);
    on_path("access", payload.path, move |path| {
        let metadata = fs::metadata(path)?;
        if writable && metadata.permissions().readonly() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(())
    })
    .await
}

pub async fn copy(payload: CopyPath) -> Result<()> {
    let to = PathBuf::from(payload.to_path);
    let overwrite = payload.overwrite.unwrap_or(false);
    let preserve = payload.preserve_timestamps.unwrap_or(false);
    on_path("copy", payload.from_path, move |from| {
        copy_tree(from, &to, overwrite, preserve)
    })
    .await
}

pub async fn copy_file(payload: CopyFile) -> Result<()> {
    let to = payload.to_path;
    on_path("copyFile", payload.from_path, move |from| {
        fs::copy(from, to).map(drop)
    })
    .await
}

pub async fn chmod_path(payload: Chmod) -> Result<()> {
    on_path("chmod", payload.path, move |path| chmod(path, payload.mode)).await
}

pub async fn chown_path(payload: Chown) -> Result<()> {
    on_path("chown", payload.path, move |path| {
        chown(path, payload.uid, payload.gid)
    })
    .await
}

pub async fn link(payload: Link) -> Result<()> {
    let to = payload.to_path;
    on_path("link", payload.from_path, move |from| {
        fs::hard_link(from, to)
    })
    .await
}

pub async fn stat(payload: Stat) -> Result<FileInfo> {
    on_path("stat", payload.path, |path| {
        fs::metadata(path).map(|metadata| file_info(&metadata))
    })
    .await
}

pub async fn lstat(payload: Lstat) -> Result<FileInfo> {
    on_path("lstat", payload.path, |path| {
        fs::symlink_metadata(path).map(|metadata| file_info(&metadata))
    })
    .await
}

pub async fn make_directory(payload: MakeDirectory) -> Result<()> {
    let recursive = payload.recursive.unwrap_or(false);
    on_path("makeDirectory", payload.path, move |path| {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(recursive);
        #[cfg(unix)]
        if let Some(mode) = payload.mode {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(mode);
        }
        builder.create(path)
    })
    .await
}

pub async fn make_temp_directory(payload: MakeTempDirectory) -> Result<String> {
    let directory = payload.directory.clone().unwrap_or_default();
    on_path("makeTempDirectory", directory, move |_| {
        create_temp_directory(payload.directory, payload.prefix)
            .map(|path| path.display().to_string())
    })
    .await
}

pub async fn make_temp_file(payload: MakeTempFile) -> Result<String> {
    let directory = payload.directory.clone().unwrap_or_default();
    on_path("makeTempFile", directory, move |_| {
        let directory = create_temp_directory(payload.directory, payload.prefix)?;
        let name = format!("{}{}", random_name(12), payload.suffix.unwrap_or_default());
        let path = directory.join(name);
        File::create(&path)?;
        Ok(path.display().to_string())
    })
    .await
}

pub async fn read_directory_names(payload: ReadDirectory) -> Result<Vec<String>> {
    let recursive = payload.recursive.unwrap_or(false);
    on_path("readDirectory", payload.path, move |path| {
        read_directory(path, recursive)
    })
    .await
}

pub async fn read_directory_entries(payload: ReadDirectoryEntries) -> Result<Vec<DirectoryEntry>> {
    on_path("readDirectoryEntries", payload.path, |path| {
        fs::read_dir(path)?
            .map(|entry| {
                let entry = entry?;
                Ok(DirectoryEntry {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    kind: file_type(entry.file_type()?),
                })
            })
            .collect()
    })
    .await
}

pub async fn read_file(payload: ReadFile) -> Result<Uint8Array> {
    on_path("readFile", payload.path, |path| {
        fs::read(path).map(Uint8Array)
    })
    .await
}

pub async fn read_link(payload: ReadLink) -> Result<String> {
    on_path("readLink", payload.path, |path| {
        fs::read_link(path).map(|target| target.display().to_string())
    })
    .await
}

pub async fn real_path_of(payload: RealPath) -> Result<String> {
    on_path("realPath", payload.path, real_path).await
}

pub async fn remove_path(payload: Remove) -> Result<()> {
    let recursive = payload.recursive.unwrap_or(false);
    let force = payload.force.unwrap_or(false);
    on_path("remove", payload.path, move |path| {
        remove(path, recursive, force)
    })
    .await
}

pub async fn rename(payload: Rename) -> Result<()> {
    let to = payload.to_path;
    on_path("rename", payload.from_path, move |from| {
        fs::rename(from, to)
    })
    .await
}

pub async fn symlink_path(payload: Symlink) -> Result<()> {
    let target = PathBuf::from(payload.from_path);
    on_path("symlink", payload.to_path, move |path| {
        symlink(&target, path)
    })
    .await
}

pub async fn truncate(payload: Truncate) -> Result<()> {
    let length = payload.length.unwrap_or(0);
    on_path("truncate", payload.path, move |path| {
        OpenOptions::new().write(true).open(path)?.set_len(length)
    })
    .await
}

pub async fn utimes(payload: Utimes) -> Result<()> {
    // Node's method name.
    on_path("utime", payload.path, move |path| {
        set_times(path, payload.atime, payload.mtime)
    })
    .await
}

pub async fn write_file(payload: WriteFile) -> Result<()> {
    let flag = payload.flag.unwrap_or(OpenFlag::Write);
    on_path("writeFile", payload.path, move |path| {
        with_mode(&mut open_options(flag), payload.mode)
            .open(path)?
            .write_all(&payload.data)
    })
    .await
}

pub async fn open(files: Arc<OpenFiles>, payload: Open) -> Result<u64> {
    let flag = payload.flag.unwrap_or(OpenFlag::Read);
    let file = on_path("open", payload.path, move |path| {
        with_mode(&mut open_options(flag), payload.mode).open(path)
    })
    .await?;
    let fd = files.next.fetch_add(1, Ordering::Relaxed);
    files.files.lock().unwrap().insert(fd, Arc::new(file));
    Ok(fd)
}

pub fn close(files: &OpenFiles, payload: Close) -> Result<()> {
    files
        .files
        .lock()
        .unwrap()
        .remove(&payload.fd)
        .map(drop)
        .ok_or_else(|| fd_failure("close", payload.fd, io::Error::other("bad file descriptor")))
}

pub async fn fstat(files: &OpenFiles, payload: Fstat) -> Result<FileInfo> {
    let file = files.get("stat", payload.fd)?;
    blocking(move || file.metadata().map(|metadata| file_info(&metadata)))
        .await
        .map_err(|error| fd_failure("stat", payload.fd, error))
}

pub async fn fsync(files: &OpenFiles, payload: Fsync) -> Result<()> {
    let file = files.get("sync", payload.fd)?;
    blocking(move || file.sync_all())
        .await
        .map_err(|error| fd_failure("sync", payload.fd, error))
}

pub async fn ftruncate(files: &OpenFiles, payload: Ftruncate) -> Result<()> {
    let file = files.get("truncate", payload.fd)?;
    let length = payload.length.unwrap_or(0);
    blocking(move || file.set_len(length))
        .await
        .map_err(|error| fd_failure("truncate", payload.fd, error))
}

pub async fn read(files: &OpenFiles, payload: Read) -> Result<Uint8Array> {
    let file = files.get("read", payload.fd)?;
    let at = position("read", payload.position)?;
    let size =
        usize::try_from(payload.size).map_err(|_| bad_argument("read", "size is too large"))?;
    blocking(move || {
        // The page picks `size`: never allocate past the end of a file, which no read returns.
        let size = match file.metadata() {
            Ok(metadata) if metadata.is_file() => {
                size.min(usize::try_from(metadata.len()).unwrap_or(usize::MAX))
            }
            _ => size,
        };
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(size)
            .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "the read is too large"))?;
        buffer.resize(size, 0);
        let read = match at {
            Some(at) => read_at(&file, &mut buffer, at)?,
            None => (&*file).read(&mut buffer)?,
        };
        buffer.truncate(read);
        Ok(Uint8Array(buffer))
    })
    .await
    .map_err(|error| fd_failure("read", payload.fd, error))
}

pub async fn write(files: &OpenFiles, payload: Write) -> Result<u64> {
    let file = files.get("write", payload.fd)?;
    let at = position("write", payload.position)?;
    blocking(move || {
        let written = match at {
            Some(at) => write_at(&file, &payload.data, at)?,
            None => (&*file).write(&payload.data)?,
        };
        Ok(written as u64)
    })
    .await
    .map_err(|error| fd_failure("write", payload.fd, error))
}
