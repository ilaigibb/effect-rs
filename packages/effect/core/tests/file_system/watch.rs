//! Effect's watch tests, from `NodeFileSystem.test.ts`, and our own.

use std::time::Duration;

use rsfx::file_system::WatchEvent::{Create, Remove, Rescan, Update};

use super::*;

const RECURSIVE: WatchOptions = WatchOptions { recursive: true };

/// Fails a test whose event never comes, instead of waiting for good.
async fn next(events: &mut WatchStream) -> Option<Result<WatchEvent>> {
    let next = poll_fn(|cx| Pin::new(&mut *events).poll_next(cx));
    tokio::time::timeout(Duration::from_secs(60), next)
        .await
        .expect("no event came")
}

/// The events up to `last`, which is one of them.
async fn until(events: &mut WatchStream, last: WatchEvent) -> Vec<WatchEvent> {
    let mut seen = Vec::new();
    while seen.last() != Some(&last) {
        match next(events).await {
            Some(event) => seen.push(event.unwrap()),
            None => panic!("ended after {seen:?}, without {last:?}"),
        }
    }
    seen
}

fn create(path: impl Into<PathBuf>) -> WatchEvent {
    Create(path.into())
}

fn remove(path: impl Into<PathBuf>) -> WatchEvent {
    Remove(path.into())
}

/// The path as `WatchEvent` has it, with this OS's separators.
fn native(path: &str) -> PathBuf {
    path.split('/').collect()
}

fn path_of(event: &WatchEvent) -> &Path {
    match event {
        Create(path) | Update(path) | Remove(path) => path,
        Rescan => panic!("a rescan"),
    }
}

fn write(path: impl AsRef<Path>) {
    std::fs::write(path, "text").unwrap();
}

#[tokio::test]
async fn reports_what_is_made_changed_and_removed() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    write(root.join("old"));
    let mut events = fs::watch(&root).await.unwrap();

    write(root.join("a"));
    until(&mut events, create("a")).await;
    write(root.join("old"));
    until(&mut events, Update("old".into())).await;
    std::fs::remove_file(root.join("old")).unwrap();
    until(&mut events, remove("old")).await;
    drop(events);
    scope.close().await;
}

#[tokio::test]
async fn only_a_recursive_watch_sees_nested_changes() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    std::fs::create_dir(root.join("nested")).unwrap();
    let mut plain = fs::watch(&root).await.unwrap();
    let mut deep = fs::watch_with(&root, RECURSIVE).await.unwrap();

    write(root.join("nested/a"));
    write(root.join("last"));
    let seen = until(&mut plain, create("last")).await;
    assert!(
        seen.iter()
            .all(|event| path_of(event).components().count() == 1),
        "{seen:?}"
    );
    let seen = until(&mut deep, create("last")).await;
    assert!(seen.contains(&create(native("nested/a"))), "{seen:?}");
    drop((plain, deep));
    scope.close().await;
}

#[tokio::test]
async fn a_missing_path_fails_before_there_is_a_stream() {
    let scope = Scope::new();
    let missing = folder(&scope).await.join("missing");
    let error = fs::watch(&missing).await.err().unwrap();
    assert_eq!(error.tag(), Some(SystemErrorTag::NotFound));
    let start = format!("NotFound: FileSystem.stat ({}): ", missing.display());
    assert!(error.to_string().starts_with(&start), "{error}");
    scope.close().await;
}

#[tokio::test]
async fn reading_a_file_is_no_change() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    write(root.join("read"));
    let mut events = fs::watch(&root).await.unwrap();
    std::fs::read(root.join("read")).unwrap();
    write(root.join("last"));
    let seen = until(&mut events, create("last")).await;
    // Windows may still tell of the write before the watch.
    assert!(
        !seen.contains(&create("read")) && !seen.contains(&remove("read")),
        "{seen:?}"
    );
    if cfg!(target_os = "linux") {
        assert_eq!(seen, [create("last")]);
    }
    drop(events);
    scope.close().await;
}

#[tokio::test]
async fn a_rename_removes_one_name_and_creates_the_other() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    write(root.join("kept"));
    let mut events = fs::watch(&root).await.unwrap();

    write(root.join("new"));
    std::fs::rename(root.join("new"), root.join("kept")).unwrap();
    let seen = until(&mut events, create("kept")).await;
    assert!(
        seen.contains(&create("new")) && seen.contains(&remove("new")),
        "{seen:?}"
    );
    drop(events);
    scope.close().await;
}

#[tokio::test]
async fn a_file_stays_watched_when_it_is_replaced() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    let file = root.join("settings.json");
    write(&file);
    let mut events = fs::watch(&file).await.unwrap();

    for _ in 0..3 {
        write(root.join("settings.tmp"));
        std::fs::rename(root.join("settings.tmp"), &file).unwrap();
        let seen = until(&mut events, create("settings.json")).await;
        assert!(
            seen.iter().all(|event| path_of(event) == "settings.json"),
            "{seen:?}"
        );
    }
    std::fs::remove_file(&file).unwrap();
    until(&mut events, remove("settings.json")).await;
    write(&file);
    until(&mut events, create("settings.json")).await;
    drop(events);
    scope.close().await;
}

#[tokio::test]
async fn nothing_in_a_new_folder_is_missed() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    let mut events = fs::watch_with(&root, RECURSIVE).await.unwrap();

    let mut made = Vec::new();
    for tree in 0..40 {
        let deep = root.join(format!("{tree}/a/b"));
        std::fs::create_dir_all(&deep).unwrap();
        for folder in ["", "a", "a/b"] {
            for file in ["x", "y"] {
                let name = native(&format!("{tree}/{folder}/{file}"));
                write(root.join(&name));
                made.push(name);
            }
        }
    }
    let mut missing: std::collections::BTreeSet<PathBuf> = made.into_iter().collect();
    while !missing.is_empty() {
        if let Create(path) = next(&mut events).await.unwrap().unwrap() {
            missing.remove(&path);
        }
    }
    drop(events);
    scope.close().await;
}

#[tokio::test]
async fn a_folder_that_is_moved_in_brings_what_it_holds() {
    let scope = Scope::new();
    let (root, other) = (folder(&scope).await, folder(&scope).await);
    std::fs::create_dir_all(other.join("tree/deep")).unwrap();
    write(other.join("tree/deep/file"));
    let mut events = fs::watch_with(&root, RECURSIVE).await.unwrap();

    std::fs::rename(other.join("tree"), root.join("tree")).unwrap();
    let seen = until(&mut events, create(native("tree/deep/file"))).await;
    assert!(seen.contains(&create("tree")), "{seen:?}");
    assert!(seen.contains(&create(native("tree/deep"))), "{seen:?}");

    // It is watched, too.
    write(root.join("tree/deep/later"));
    until(&mut events, create(native("tree/deep/later"))).await;
    std::fs::rename(root.join("tree"), other.join("tree")).unwrap();
    until(&mut events, remove("tree")).await;
    drop(events);
    scope.close().await;
}

#[tokio::test]
async fn the_stream_ends_when_its_folder_is_deleted() {
    let scope = Scope::new();
    let root = folder(&scope).await.join("watched");
    std::fs::create_dir(&root).unwrap();
    for options in [WatchOptions::default(), RECURSIVE] {
        let mut events = fs::watch_with(&root, options).await.unwrap();
        std::fs::remove_dir(&root).unwrap();
        until(&mut events, remove("")).await;
        assert!(next(&mut events).await.is_none());
        std::fs::create_dir(&root).unwrap();
    }

    write(root.join("file"));
    let mut events = fs::watch(root.join("file")).await.unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    until(&mut events, remove("file")).await;
    while let Some(event) = next(&mut events).await {
        assert_eq!(event.unwrap(), remove("file"));
    }
    scope.close().await;
}

#[tokio::test]
async fn hundreds_of_folders_are_watched_at_once() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    let mut watched = Vec::new();
    for index in 0..150 {
        let folder = root.join(index.to_string());
        std::fs::create_dir(&folder).unwrap();
        for options in [WatchOptions::default(), RECURSIVE] {
            let events = fs::watch_with(&folder, options).await.unwrap();
            watched.push((folder.clone(), events));
        }
    }
    // A user has 128 by default. The other tests of this program share these.
    #[cfg(target_os = "linux")]
    {
        let open = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
        let links = open.filter_map(|file| std::fs::read_link(file.path()).ok());
        let instances = links.filter(|link| link.ends_with("anon_inode:inotify"));
        assert!(instances.count() < 10);
    }
    for (index, (folder, events)) in watched.iter_mut().enumerate() {
        let name = format!("file {index}");
        write(folder.join(&name));
        for event in until(events, create(&name)).await {
            assert!(path_of(&event).to_str().unwrap().starts_with("file "));
        }
    }
    drop(watched);
    scope.close().await;
}

#[tokio::test]
async fn a_stream_goes_on_when_one_of_the_same_or_a_nested_folder_is_dropped() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    let nested = root.join("nested");
    std::fs::create_dir_all(nested.join("deep")).unwrap();
    for options in [WatchOptions::default(), RECURSIVE] {
        let mut kept = fs::watch_with(&nested, options).await.unwrap();
        let mut outer = fs::watch_with(&root, RECURSIVE).await.unwrap();
        for (round, other) in [&nested, &root, &nested.join("deep")].iter().enumerate() {
            let dropped = fs::watch_with(other, options).await.unwrap();
            let file = format!("{round} {}", options.recursive);
            write(nested.join(&file));
            until(&mut kept, create(&file)).await;
            until(&mut outer, create(native(&format!("nested/{file}")))).await;

            drop(dropped);
            // The folder is given up in the background, so more than once.
            for again in 0..20 {
                let file = format!("{file} {again}");
                write(nested.join("deep").join(&file));
                write(nested.join(&file));
                until(&mut kept, create(&file)).await;
                let deep = native(&format!("nested/deep/{file}"));
                until(&mut outer, create(deep)).await;
            }
        }
    }
    scope.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_that_start_at_once_on_one_folder_miss_nothing() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    for round in 0..20 {
        let folder = root.join(round.to_string());
        std::fs::create_dir(&folder).unwrap();
        let mut streams = Vec::new();
        for index in 0..8 {
            let folder = folder.clone();
            streams.push(tokio::spawn(async move {
                let mut events = fs::watch(&folder).await.unwrap();
                let name = format!("file {index}");
                write(folder.join(&name));
                until(&mut events, create(&name)).await;
            }));
        }
        for stream in streams {
            stream.await.unwrap();
        }
    }
    scope.close().await;
}

#[tokio::test]
async fn a_folder_made_again_is_watched_while_the_stream_of_the_old_one_is_unread() {
    let scope = Scope::new();
    let root = folder(&scope).await.join("watched");
    std::fs::create_dir(&root).unwrap();
    let mut old = fs::watch(&root).await.unwrap();
    std::fs::remove_dir(&root).unwrap();
    until(&mut old, remove("")).await;

    std::fs::create_dir(&root).unwrap();
    let mut new = fs::watch(&root).await.unwrap();
    write(root.join("a"));
    until(&mut new, create("a")).await;
    drop(old);
    write(root.join("b"));
    until(&mut new, create("b")).await;
    drop(new);
    scope.close().await;
}

/// As when an update moves a folder aside and puts a new one in its place.
#[tokio::test]
async fn a_folder_put_in_place_of_a_moved_one_is_watched() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    let watched = root.join("watched");
    std::fs::create_dir(&watched).unwrap();
    for options in [WatchOptions::default(), RECURSIVE] {
        let mut old = fs::watch_with(&watched, options).await.unwrap();
        for round in 0..4 {
            let name = format!("{round} {}", options.recursive);
            std::fs::rename(&watched, root.join(&name)).unwrap();
            std::fs::create_dir(&watched).unwrap();
            if round % 2 == 1 {
                drop(old);
            }
            let mut new = fs::watch_with(&watched, options).await.unwrap();
            for again in 0..20 {
                let file = again.to_string();
                write(watched.join(&file));
                until(&mut new, create(&file)).await;
            }
            old = new;
        }
    }
    scope.close().await;
}

#[tokio::test]
async fn a_folder_behind_a_link_is_watched_and_links_in_it_are_not_followed() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    for name in ["real", "outside"] {
        std::fs::create_dir(root.join(name)).unwrap();
    }
    link_folder(&root.join("outside"), &root.join("real").join("inner"));
    link_folder(&root.join("real"), &root.join("link"));
    let mut events = fs::watch_with(root.join("link"), RECURSIVE).await.unwrap();

    write(root.join("outside/unseen"));
    write(root.join("real/last"));
    let seen = until(&mut events, create("last")).await;
    assert!(!seen.contains(&create(native("inner/unseen"))), "{seen:?}");
    drop(events);
    scope.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_behind_a_link_is_watched_where_it_is_and_where_the_link_is() {
    let scope = Scope::new();
    let (root, other) = (folder(&scope).await, folder(&scope).await);
    write(other.join("target"));
    link_folder(&other.join("target"), &root.join("link"));
    let mut events = fs::watch(root.join("link")).await.unwrap();

    write(other.join("target"));
    until(&mut events, Update("link".into())).await;
    std::fs::remove_file(root.join("link")).unwrap();
    until(&mut events, remove("link")).await;
    drop(events);
    scope.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_folder_that_cannot_be_watched_is_an_error_and_the_rest_goes_on() {
    use std::os::unix::fs::PermissionsExt;

    let scope = Scope::new();
    let root = folder(&scope).await;
    let closed = root.join("closed");
    std::fs::create_dir(&closed).unwrap();
    let mode = |mode| std::fs::set_permissions(&closed, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o000);
    // Root may read it anyway.
    if std::fs::read_dir(&closed).is_err() {
        let mut events = fs::watch_with(&root, RECURSIVE).await.unwrap();
        let error = next(&mut events).await.unwrap().unwrap_err();
        assert_eq!(error.tag(), Some(SystemErrorTag::PermissionDenied));
        assert!(error.to_string().contains("closed"), "{error}");
        write(root.join("a"));
        until(&mut events, create("a")).await;
    }
    mode(0o700);
    scope.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_change_made_through_a_short_name_has_the_long_one() {
    let scope = Scope::new();
    let root = folder(&scope).await;
    let long = root.join("a folder with a long name");
    std::fs::create_dir(&long).unwrap();
    write(long.join("a file with a long name.txt"));
    let mut events = fs::watch_with(&root, RECURSIVE).await.unwrap();
    let mut file = fs::watch(long.join("A FILE with a long name.txt"))
        .await
        .unwrap();

    // Not every volume has short names.
    let short = root.join("AFOLDE~1").join("AFILEW~1.TXT");
    if short.exists() {
        write(&short);
        let name = native("a folder with a long name/a file with a long name.txt");
        until(&mut events, Update(name)).await;
        until(&mut file, Update("A FILE with a long name.txt".into())).await;
    }
    drop((events, file));
    scope.close().await;
}
