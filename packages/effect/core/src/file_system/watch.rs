use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll};

use futures_core::Stream;
use futures_core::future::BoxFuture;
use notify::event::{Event, EventKind, EventKindMask, Flag, ModifyKind, RenameMode};
use notify::{Config, RecommendedWatcher, RecursiveMode, WatchPathConfig, Watcher};
use tokio::runtime::Handle;
use tokio::sync::Notify;

use super::{MODULE, Result, blocking, failure};
use crate::{PlatformError, SystemErrorTag};

/// Effect's `WatchEvent`, and [`Rescan`](Self::Rescan). A path is relative to the watched folder,
/// and empty for the folder itself. For a watched file it is the file's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    Create(PathBuf),
    Update(PathBuf),
    Remove(PathBuf),
    /// Changes came faster than they were read, and some were lost: read the folder again. Later
    /// changes are reported.
    Rescan,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WatchOptions {
    /// Watches the folders below it too, but never through a link.
    pub recursive: bool,
}

/// [`watch_with`], without the folders below `path`.
pub async fn watch(path: impl AsRef<Path>) -> Result<WatchStream> {
    watch_with(path, WatchOptions::default()).await
}

/// Reports what changes at `path`, a folder or a file, from when this returns until the stream is
/// dropped.
///
/// A rename is a `Remove` of the old name and a `Create` of the new one, so a file saved through a
/// temporary one is created again. A file is watched by its name, and stays so through that. With
/// `recursive`, a folder that appears brings a `Create` for everything in it. One change can be
/// more than one event, and a new file can have several `Create`s.
///
/// Once the folder is deleted, the stream ends after a `Remove` of it. Linux ends it when the
/// folder is renamed, too; Windows does not tell. A folder below it that cannot be watched is an
/// error in the stream, which then goes on with the others.
///
/// - What a link at `path` leads to is looked up once, at the start.
/// - However many paths a program watches, they share one OS watcher, and the recursive ones
///   another. Each is a thread, and on Linux one of the 128 inotify instances a user has.
/// - On Windows the folders above a watched one cannot be renamed meanwhile, and a stream whose
///   folder was renamed tells what happens in it under its old name. Once the folder that took
///   that name is watched, it brings a `Rescan` and tells of that one.
pub async fn watch_with(path: impl AsRef<Path>, options: WatchOptions) -> Result<WatchStream> {
    let path = path.as_ref().to_owned();
    let watching = blocking("watch", move || Watching::start(path, options)).await?;
    Ok(WatchStream {
        next: Some(Box::pin(watching.next())),
    })
}

/// Whether each folder is watched alone, whatever `recursive` says.
const INOTIFY: bool = cfg!(any(target_os = "linux", target_os = "android"));

type Step = Option<(Result<WatchEvent>, Watching)>;

/// Stream returned by [`watch`].
pub struct WatchStream {
    next: Option<BoxFuture<'static, Step>>,
}

impl Stream for WatchStream {
    type Item = Result<WatchEvent>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(next) = &mut self.next else {
            return Poll::Ready(None);
        };
        let step = std::task::ready!(next.as_mut().poll(cx));
        self.next = None;
        Poll::Ready(step.map(|(item, watching)| {
            self.next = Some(Box::pin(watching.next()));
            item
        }))
    }
}

struct Watching {
    /// As the caller named it.
    path: PathBuf,
    /// What events call it: nothing for a folder, a file's name.
    name: PathBuf,
    targets: Vec<Target>,
    shared: Arc<Shared>,
    notices: Arc<Notices>,
    subscriptions: Vec<Subscription>,
    ready: VecDeque<Result<WatchEvent>>,
    ended: bool,
}

/// A folder the OS watches, by its real path.
#[derive(PartialEq)]
struct Target {
    folder: PathBuf,
    /// The only name in it that matters, for a watched file.
    file: Option<OsString>,
}

impl Watching {
    fn start(path: PathBuf, options: WatchOptions) -> Result<Self> {
        let metadata = fs::metadata(&path).map_err(|error| failure("stat", &path, error))?;
        let is_folder = metadata.is_dir();
        let targets = match is_folder {
            true => fs::canonicalize(&path).map(|folder| vec![Target { folder, file: None }]),
            false => file_targets(&path),
        }
        .map_err(|error| failure("watch", &path, error))?;

        let mode = match is_folder && options.recursive {
            true => RecursiveMode::Recursive,
            false => RecursiveMode::NonRecursive,
        };
        let shared = Shared::get(mode).map_err(|error| watch_error(&path, &Arc::new(error)))?;
        let mut watching = Self {
            name: match path.file_name() {
                Some(name) if !is_folder => name.into(),
                _ => PathBuf::new(),
            },
            path,
            targets,
            shared,
            notices: Arc::default(),
            subscriptions: Vec::new(),
            ready: VecDeque::new(),
            ended: false,
        };
        let mut folders: Vec<_> = watching.targets.iter().map(|it| &it.folder).collect();
        folders.dedup();
        match watching.shared.subscribe(&folders, &watching.notices) {
            Ok(subscriptions) => watching.subscriptions = subscriptions,
            Err(error) => return Err(watching.error(&Arc::new(error))),
        }
        Ok(watching)
    }

    async fn next(mut self) -> Step {
        loop {
            if let Some(item) = self.ready.pop_front() {
                return Some((item, self));
            }
            if self.ended {
                return None;
            }
            let notices = self.notices.take().await;
            self = blocking("watch", move || {
                for notice in notices {
                    if !self.ended {
                        self.read(notice);
                    }
                }
                Ok(self)
            })
            .await
            // Only a runtime that shuts down fails this.
            .ok()?;
        }
    }

    fn read(&mut self, notice: Notice) {
        let event = match notice {
            Ok(event) if event.need_rescan() => return self.rescan(),
            Ok(event) => event,
            Err(error) => return self.fail(error),
        };
        let Some(path) = event.paths.first().map(|path| long_path(path)) else {
            return;
        };
        let is_renamed = matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)));
        let change = match event.kind {
            // Each of the two names has its own event too.
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => return,
            EventKind::Modify(ModifyKind::Name(RenameMode::To)) => WatchEvent::Create,
            EventKind::Modify(ModifyKind::Name(RenameMode::From)) => WatchEvent::Remove,
            // macOS does not say which of the two names it is.
            EventKind::Modify(ModifyKind::Name(_)) => match fs::symlink_metadata(&path) {
                Ok(_) => WatchEvent::Create,
                Err(_) => WatchEvent::Remove,
            },
            EventKind::Create(_) => WatchEvent::Create,
            EventKind::Remove(_) => WatchEvent::Remove,
            EventKind::Modify(_) | EventKind::Any => WatchEvent::Update,
            EventKind::Access(_) | EventKind::Other => return,
        };
        let is_removed = matches!(change(PathBuf::new()), WatchEvent::Remove(_));
        if is_removed && self.is_watched(&path) {
            self.ready
                .push_back(Ok(WatchEvent::Remove(self.name.clone())));
            self.ended = true;
        } else if let Some(name) = self.name_of(&path) {
            self.ready.push_back(Ok(change(name)));
            let is_new = is_renamed || matches!(event.kind, EventKind::Create(_));
            if is_new && !is_removed && self.shared.mode == RecursiveMode::Recursive {
                self.read_new(&path, !INOTIFY || is_renamed);
            }
        }
    }

    /// Reports what is in the folder at `path`, which just appeared. inotify misses what is put in
    /// a new folder before it is watched, and no OS tells what a folder that is moved in holds.
    /// Windows calls that one made, too.
    ///
    /// Without `deep` the folders in it are left out, since notify's inotify walk reports each.
    fn read_new(&mut self, path: &Path, deep: bool) {
        if !fs::symlink_metadata(path).is_ok_and(|new| new.is_dir()) {
            return;
        }
        // Answered once the folder is watched, so what is made after this listing is seen.
        let _ = lock(&self.shared.watcher).watched_paths();
        let mut folders = vec![path.to_owned()];
        while let Some(folder) = folders.pop() {
            // One that cannot be read is gone, or notify could not watch it and says so.
            let entries = fs::read_dir(folder).into_iter().flatten().flatten();
            for entry in entries {
                let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                if is_folder && !deep {
                    continue;
                }
                let path = entry.path();
                self.ready
                    .extend(self.name_of(&path).map(|name| Ok(WatchEvent::Create(name))));
                if is_folder {
                    folders.push(path);
                }
            }
        }
    }

    fn rescan(&mut self) {
        // inotify does not watch the folders whose creation was lost, nor the watched one when it
        // was deleted and made again meanwhile.
        if INOTIFY {
            for target in &self.targets {
                let watched = self
                    .shared
                    .watch(&mut lock(&self.shared.watcher), &target.folder);
                if let Err(error) = watched {
                    self.fail(Arc::new(error));
                    break;
                }
            }
        }
        if !self.ended {
            self.ready.push_back(Ok(WatchEvent::Rescan));
        }
    }

    /// Ends the stream, unless only a folder below the watched one failed.
    fn fail(&mut self, error: Arc<notify::Error>) {
        self.ended = error.paths.iter().all(|path| self.is_watched(path));
        // Windows denies the next read of a folder deleted since the last one. One whose deletion
        // is pending cannot be opened either, and another one may have its name by now.
        if self.ended
            && error
                .paths
                .iter()
                .any(|path| fs::canonicalize(path).is_err() || self.shared.is_replaced(path))
        {
            self.ready
                .push_back(Ok(WatchEvent::Remove(self.name.clone())));
            return;
        }
        let error = self.error(&error);
        // A folder that went, or became a file, before notify could watch it is no failure.
        let is_gone = matches!(
            error.tag(),
            Some(SystemErrorTag::NotFound | SystemErrorTag::BadResource)
        );
        if self.ended || !is_gone {
            self.ready.push_back(Err(error));
        }
    }

    fn error(&self, error: &Arc<notify::Error>) -> PlatformError {
        let below = error.paths.iter().find(|path| !self.is_watched(path));
        watch_error(below.unwrap_or(&self.path), error)
    }

    fn is_watched(&self, folder: &Path) -> bool {
        self.targets.iter().any(|target| target.folder == folder)
    }

    /// What events call `path`, if it is watched.
    fn name_of(&self, path: &Path) -> Option<PathBuf> {
        self.targets.iter().find_map(|target| {
            let name = path.strip_prefix(&target.folder).ok()?;
            match &target.file {
                None => Some(name.to_owned()),
                Some(file) => is_same_name(file, name.as_os_str()).then(|| self.name.clone()),
            }
        })
    }
}

/// The folders that hold a file and what it links to. The file itself is not watched, since that
/// watch would stay with a file that is replaced.
fn file_targets(path: &Path) -> io::Result<Vec<Target>> {
    let real = fs::canonicalize(path)?;
    let mut targets = Vec::new();
    for path in [std::path::absolute(path)?, real] {
        if let (Some(folder), Some(file)) = (path.parent(), path.file_name()) {
            targets.push(Target {
                folder: fs::canonicalize(folder)?,
                file: Some(file.to_owned()),
            });
        }
    }
    targets.dedup();
    Ok(targets)
}

fn is_same_name(a: &OsStr, b: &OsStr) -> bool {
    a == b || (cfg!(windows) && a.eq_ignore_ascii_case(b))
}

fn watch_error(path: &Path, error: &Arc<notify::Error>) -> PlatformError {
    match &error.kind {
        notify::ErrorKind::Io(error) => {
            let error = match error.raw_os_error() {
                Some(code) => io::Error::from_raw_os_error(code),
                None => io::Error::new(error.kind(), error.to_string()),
            };
            failure("watch", path, error)
        }
        notify::ErrorKind::PathNotFound => failure("watch", path, ErrorKind::NotFound.into()),
        _ => {
            PlatformError::system_error(SystemErrorTag::Unknown, MODULE, "watch", error.to_string())
                .with_path(path)
                .with_cause(Arc::clone(error))
        }
    }
}

/// The OS watcher that all recursive streams share, or all others. notify keeps one watch for a
/// path, so the two kinds cannot share one: a folder can be watched in both ways.
struct Shared {
    mode: RecursiveMode,
    watcher: Mutex<RecommendedWatcher>,
    readers: Arc<Readers>,
    /// Which folder each watch on Windows is of, by its [`key`]. A watch stays with a folder that
    /// is renamed, and nobody tells.
    #[cfg(windows)]
    watched: Mutex<HashMap<u64, FolderId>>,
}

impl Shared {
    /// The one there is, or a new one. It stops with its last stream.
    fn get(mode: RecursiveMode) -> notify::Result<Arc<Self>> {
        static FLAT: Mutex<Weak<Shared>> = Mutex::new(Weak::new());
        static DEEP: Mutex<Weak<Shared>> = Mutex::new(Weak::new());
        let mut current = lock(match mode {
            RecursiveMode::NonRecursive => &FLAT,
            RecursiveMode::Recursive => &DEEP,
        });
        if let Some(shared) = current.upgrade() {
            return Ok(shared);
        }
        let readers = Arc::new(Readers::new(mode));
        let handler = Arc::clone(&readers);
        // Without access events: reading a file is no change to it.
        let config = Config::default()
            .with_event_kinds(EventKindMask::CORE)
            .with_follow_symlinks(false);
        let watcher = RecommendedWatcher::new(move |notice| handler.tell(notice), config)?;
        let shared = Arc::new(Self {
            mode,
            watcher: Mutex::new(watcher),
            readers,
            #[cfg(windows)]
            watched: Mutex::default(),
        });
        *current = Arc::downgrade(&shared);
        Ok(shared)
    }

    /// Tells `notices`, which are new, what happens in `folders` from when this returns until the
    /// [`Subscription`]s are dropped.
    fn subscribe(
        self: &Arc<Self>,
        folders: &[&PathBuf],
        notices: &Arc<Notices>,
    ) -> notify::Result<Vec<Subscription>> {
        // Before they are watched, since notify tells of a folder below that it cannot watch
        // while it starts.
        let subscriptions = folders
            .iter()
            .map(|folder| {
                self.readers.add(folder, notices);
                Subscription {
                    shared: Arc::clone(self),
                    folder: folder.to_path_buf(),
                    notices: Arc::clone(notices),
                }
            })
            .collect();
        loop {
            for folder in folders {
                // Watching again what is watched already loses changes on Windows, so nobody else
                // may start between the two. On Linux it does not, and it first tells what
                // happened before.
                let mut watcher = lock(&self.watcher);
                let is_replaced = self.is_replaced(folder);
                if INOTIFY || is_replaced || !is_watched(&watcher, folder) {
                    self.watch(&mut watcher, folder)?;
                    // Elsewhere one can be of the new watch: inotify could not list the folder.
                    if cfg!(windows) {
                        notices.forget_errors_of(folder);
                    }
                }
                if is_replaced {
                    self.readers.lost(folder);
                }
            }
            lock(&notices.waiting).retain(|notice| notice.is_err());
            // Else one was deleted just now, and the event is among those dropped.
            let watcher = lock(&self.watcher);
            if folders.iter().all(|folder| is_watched(&watcher, folder)) {
                return Ok(subscriptions);
            }
        }
    }

    fn watch(&self, watcher: &mut RecommendedWatcher, folder: &Path) -> notify::Result<()> {
        // Read before, so a folder replaced in between is watched again rather than never.
        #[cfg(windows)]
        if let Some(id) = folder_id(folder) {
            lock(&self.watched).insert(key(folder), id);
        }
        let config = WatchPathConfig::new(self.mode).with_user_data(key(folder));
        watcher.watch_with(folder, config)
    }

    /// Whether the watch of `folder` is of another one, which had its name before.
    #[cfg(windows)]
    fn is_replaced(&self, folder: &Path) -> bool {
        let watched = lock(&self.watched).get(&key(folder)).copied();
        watched.is_some_and(|watched| folder_id(folder).is_some_and(|now| now != watched))
    }

    #[cfg(not(windows))]
    fn is_replaced(&self, _: &Path) -> bool {
        false
    }

    /// Stops watching `folder`, unless a stream still reads it.
    fn release(&self, folder: &Path) {
        let mut watcher = lock(&self.watcher);
        if !self.readers.has(folder) {
            // One that was deleted is not watched any more.
            let _ = watcher.unwatch(folder);
            #[cfg(windows)]
            lock(&self.watched).remove(&key(folder));
        }
    }
}

/// The volume and the number NTFS knows a folder by, whatever its name.
#[cfg(windows)]
type FolderId = (u32, u32, u32);

#[cfg(windows)]
fn folder_id(folder: &Path) -> Option<FolderId> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
    };

    let folder = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .ok()?;
    let mut found = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for the whole call, and `found` is one to write to.
    let is_found = unsafe { GetFileInformationByHandle(folder.as_raw_handle(), &mut found) } != 0;
    is_found.then_some((
        found.dwVolumeSerialNumber,
        found.nFileIndexHigh,
        found.nFileIndexLow,
    ))
}

fn is_watched(watcher: &RecommendedWatcher, folder: &Path) -> bool {
    let watched = watcher.watched_paths();
    watched.is_ok_and(|watched| watched.iter().any(|it| it.path == folder))
}

/// One stream's interest in one folder.
struct Subscription {
    shared: Arc<Shared>,
    folder: PathBuf,
    notices: Arc<Notices>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.shared.readers.remove(&self.folder, &self.notices);
        let shared = Arc::clone(&self.shared);
        let folder = std::mem::take(&mut self.folder);
        // This waits for the watcher, which may be busy with a large folder.
        let release = move || shared.release(&folder);
        match Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(release)),
            Err(_) => release(),
        }
    }
}

/// Who reads each watched folder, by its [`key`].
struct Readers {
    /// How many folders up from a change its readers can be, counting the changed path.
    reach: usize,
    folders: Mutex<HashMap<u64, Vec<Arc<Notices>>>>,
}

/// What the OS watcher calls a folder.
fn key(folder: &Path) -> u64 {
    let mut hasher = DefaultHasher::new();
    folder.hash(&mut hasher);
    hasher.finish()
}

impl Readers {
    fn new(mode: RecursiveMode) -> Self {
        Self {
            reach: match mode {
                RecursiveMode::NonRecursive => 2,
                RecursiveMode::Recursive => usize::MAX,
            },
            folders: Mutex::default(),
        }
    }

    fn add(&self, folder: &Path, notices: &Arc<Notices>) {
        let mut folders = lock(&self.folders);
        folders
            .entry(key(folder))
            .or_default()
            .push(Arc::clone(notices));
    }

    fn remove(&self, folder: &Path, notices: &Arc<Notices>) {
        if let Entry::Occupied(mut readers) = lock(&self.folders).entry(key(folder)) {
            readers.get_mut().retain(|it| !Arc::ptr_eq(it, notices));
            if readers.get().is_empty() {
                readers.remove();
            }
        }
    }

    /// Tells who reads `folder` that changes in it were missed.
    fn lost(&self, folder: &Path) {
        for reader in lock(&self.folders).get(&key(folder)).into_iter().flatten() {
            reader.push(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        }
    }

    fn has(&self, folder: &Path) -> bool {
        lock(&self.folders).contains_key(&key(folder))
    }

    fn tell(&self, notice: notify::Result<Event>) {
        let (path, folder) = match &notice {
            // macOS names a folder that can be above the watched one.
            Ok(event) if event.need_rescan() => (None, event.user_data()),
            Ok(event) => (event.paths.first(), event.user_data()),
            Err(error) => (error.paths.first(), error.user_data()),
        };
        let folders = lock(&self.folders);
        let readers: Vec<_> = match (path, folder) {
            // Windows reads each folder on its own, so one in another tells of its changes twice.
            (_, Some(folder)) if cfg!(windows) => folders.get(&folder).into_iter().collect(),
            // inotify tells once, for the innermost.
            (Some(path), _) => path
                .ancestors()
                .take(self.reach)
                .filter_map(|folder| folders.get(&key(folder)))
                .collect(),
            _ => folders.values().collect(),
        };
        let notice = notice.map_err(Arc::new);
        for reader in readers.into_iter().flatten() {
            reader.push(notice.clone());
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// `path` without 8.3 short names such as `PROGRA~1`, which Windows reports a change by when that
/// is how the file was opened. A file that is gone keeps its short name.
#[cfg(windows)]
fn long_path(path: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;

    if !path.as_os_str().as_encoded_bytes().contains(&b'~') {
        return path.to_owned();
    }
    let short: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut long = vec![0; short.len() + 256];
    loop {
        let room = u32::try_from(long.len()).unwrap_or(u32::MAX);
        // SAFETY: `short` ends with a nul, and `room` is not more than `long` has.
        let length = unsafe { GetLongPathNameW(short.as_ptr(), long.as_mut_ptr(), room) };
        match length as usize {
            0 => break,
            // More room is needed.
            length if length > long.len() => long.resize(length, 0),
            length => return OsString::from_wide(&long[..length]).into(),
        }
    }
    match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => long_path(folder).join(name),
        _ => path.to_owned(),
    }
}

#[cfg(not(windows))]
fn long_path(path: &Path) -> PathBuf {
    path.to_owned()
}

type Notice = std::result::Result<Event, Arc<notify::Error>>;

/// What the OS told and one stream did not read yet.
#[derive(Default)]
struct Notices {
    waiting: Mutex<VecDeque<Notice>>,
    arrived: Notify,
}

impl Notices {
    /// inotify's own limit.
    const MOST: usize = 16 * 1024;

    fn push(&self, notice: Notice) {
        let mut waiting = lock(&self.waiting);
        if waiting.len() >= Self::MOST {
            waiting.clear();
            waiting.push_back(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        }
        waiting.push_back(notice);
        drop(waiting);
        self.arrived.notify_one();
    }

    /// For a folder that is watched anew: they are of the watch before.
    fn forget_errors_of(&self, folder: &Path) {
        lock(&self.waiting).retain(|notice| match notice {
            Ok(_) => true,
            Err(error) => error.paths.iter().all(|path| path != folder),
        });
    }

    /// Waits until there are some.
    async fn take(&self) -> VecDeque<Notice> {
        loop {
            let waiting = std::mem::take(&mut *lock(&self.waiting));
            if !waiting.is_empty() {
                return waiting;
            }
            self.arrived.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use notify::event::CreateKind;

    use super::*;
    use crate::Scope;
    use crate::file_system::{TempOptions, make_temp_directory_scoped};

    fn created(name: impl AsRef<Path>) -> Event {
        Event::new(EventKind::Create(CreateKind::File)).add_path(name.as_ref().to_owned())
    }

    #[tokio::test]
    async fn notices_nobody_reads_are_dropped_and_say_so() {
        let notices = Notices::default();
        for _ in 0..Notices::MOST {
            notices.push(Ok(created("a")));
        }
        assert_eq!(notices.take().await.len(), Notices::MOST);

        for _ in 0..=Notices::MOST {
            notices.push(Ok(created("a")));
        }
        let left: Vec<Event> = notices
            .take()
            .await
            .into_iter()
            .map(|it| it.unwrap())
            .collect();
        assert_eq!(left.len(), 2);
        assert!(left[0].need_rescan());
        assert_eq!(left[1], created("a"));
    }

    #[tokio::test]
    async fn a_failure_of_a_deleted_folder_is_its_removal() {
        let scope = Scope::new();
        let root = make_temp_directory_scoped(&scope, TempOptions::default())
            .await
            .unwrap()
            .join("watched");
        fs::create_dir(&root).unwrap();
        let start = || Watching::start(root.clone(), WatchOptions::default()).unwrap();
        let denied = |watching: &Watching| {
            let error = notify::Error::io(ErrorKind::PermissionDenied.into());
            Arc::new(error.add_path(watching.targets[0].folder.clone()))
        };

        let mut watching = start();
        watching.fail(denied(&watching));
        assert!(watching.ended);
        assert!(watching.ready.pop_front().unwrap().is_err());
        drop(watching);

        #[cfg(windows)]
        {
            let mut watching = start();
            // Moved, since a deleted one keeps its name while notify has it open.
            fs::rename(&root, root.with_file_name("moved")).unwrap();
            fs::create_dir(&root).unwrap();
            watching.fail(denied(&watching));
            let event = watching.ready.pop_front().unwrap();
            assert_eq!(event.unwrap(), WatchEvent::Remove(PathBuf::new()));
        }

        let mut watching = start();
        fs::remove_dir(&root).unwrap();
        watching.fail(denied(&watching));
        assert!(watching.ended);
        let event = watching.ready.pop_front().unwrap();
        assert_eq!(event.unwrap(), WatchEvent::Remove(PathBuf::new()));
        assert!(watching.ready.is_empty());
        drop(watching);
        scope.close().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn an_error_of_the_watch_before_does_not_end_a_new_one() {
        let scope = Scope::new();
        let root = make_temp_directory_scoped(&scope, TempOptions::default())
            .await
            .unwrap();
        let folder = fs::canonicalize(&root).unwrap();
        let shared = Shared::get(RecursiveMode::NonRecursive).unwrap();

        let watcher = lock(&shared.watcher);
        let starting =
            std::thread::spawn(move || Watching::start(root, WatchOptions::default()).unwrap());
        while !shared.readers.has(&folder) {
            std::thread::yield_now();
        }
        let denied = notify::Error::io(ErrorKind::PermissionDenied.into());
        let user_data = key(&folder);
        shared
            .readers
            .tell(Err(denied.add_path(folder).set_user_data(user_data)));
        drop(watcher);

        let watching = starting.join().unwrap();
        assert!(lock(&watching.notices.waiting).iter().all(|it| it.is_ok()));
        drop(watching);
        scope.close().await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_rescan_watches_again() {
        let scope = Scope::new();
        let root = make_temp_directory_scoped(&scope, TempOptions::default())
            .await
            .unwrap();
        let file = root.join("file");
        fs::write(&file, "").unwrap();
        for (path, recursive) in [(&root, false), (&root, true), (&file, false)] {
            let watching = Watching::start(path.clone(), WatchOptions { recursive }).unwrap();
            // As when the folder is replaced while events are lost.
            for target in &watching.targets {
                lock(&watching.shared.watcher)
                    .unwatch(&target.folder)
                    .unwrap();
            }
            let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
            watching.notices.push(Ok(lost));
            let (event, watching) = watching.next().await.unwrap();
            assert_eq!(event.unwrap(), WatchEvent::Rescan);

            fs::write(&file, "text").unwrap();
            let next =
                tokio::time::timeout(std::time::Duration::from_secs(60), watching.next()).await;
            let (event, _) = next.expect("no event came").unwrap();
            assert_eq!(
                event.unwrap(),
                WatchEvent::Update("file".into()),
                "{path:?}"
            );
        }
        scope.close().await;
    }
}
