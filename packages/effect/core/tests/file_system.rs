extern crate rsfx_core as rsfx;

use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Barrier};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures_core::Stream;
use rsfx::file_system::{self as fs, *};
use rsfx::{Scope, SystemErrorTag};

#[path = "file_system/glob.rs"]
mod glob;
#[cfg(feature = "watch")]
#[path = "file_system/watch.rs"]
mod watch;

async fn folder(scope: &Scope) -> PathBuf {
    let options = TempOptions {
        prefix: "rsfx-fs-".into(),
        ..Default::default()
    };
    fs::make_temp_directory_scoped(scope, options)
        .await
        .unwrap()
}

/// A link to a folder. On Windows a junction, which needs no privilege.
fn link_folder(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

async fn collect(mut stream: FileStream) -> Vec<Vec<u8>> {
    let mut chunks = Vec::new();
    while let Some(chunk) = poll_fn(|cx| Pin::new(&mut stream).poll_next(cx)).await {
        chunks.push(chunk.unwrap());
    }
    chunks
}

#[tokio::test]
async fn errors_carry_the_reason_method_and_path() {
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let missing = folder.join("missing");

    let error = fs::read_file(&missing).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::NotFound));
    let start = format!("NotFound: FileSystem.readFile ({}): ", missing.display());
    assert!(error.to_string().starts_with(&start), "{error}");

    let error = fs::read_file(&folder).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::BadResource));
    let error = fs::make_directory(&folder).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::AlreadyExists));
    fs::write_file_string(folder.join("a"), "a").await.unwrap();
    let error = fs::remove(&folder).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::DirectoryNotEmpty));

    assert!(!fs::exists(&missing).await.unwrap());
    let force = RemoveOptions {
        force: true,
        ..Default::default()
    };
    fs::remove_with(&missing, force).await.unwrap();
    scope.close().await;
    assert!(!folder.exists());
}

/// As file calls that go on after their futures are dropped. One removal loses most of these.
#[tokio::test]
async fn a_temporary_directory_goes_though_files_are_still_made_in_it() {
    for _ in 0..20 {
        let scope = Scope::new();
        let folder = folder(&scope).await;
        let makers = make_files_for_a_while(&folder);
        scope.close().await;
        makers.into_iter().for_each(|maker| maker.join().unwrap());
        assert!(!folder.exists());
    }
}

/// Returns once every thread has made its first file.
fn make_files_for_a_while(folder: &Path) -> Vec<JoinHandle<()>> {
    let started = Arc::new(Barrier::new(5));
    let makers = (0..4).map(|maker| {
        let (folder, started) = (folder.to_owned(), Arc::clone(&started));
        std::thread::spawn(move || {
            std::fs::write(folder.join(format!("{maker}")), "a").unwrap();
            started.wait();
            let start = Instant::now();
            for file in 0.. {
                if start.elapsed() > Duration::from_millis(5) {
                    break;
                }
                let _ = std::fs::write(folder.join(format!("{maker}-{file}")), "a");
            }
        })
    });
    let makers = makers.collect();
    started.wait();
    makers
}

#[tokio::test]
async fn a_copy_never_eats_its_source() {
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let (tree, file) = (folder.join("tree"), folder.join("tree/file"));
    fs::make_directory(&tree).await.unwrap();
    fs::write_file_string(&file, "kept").await.unwrap();

    let overwrite = CopyOptions {
        overwrite: true,
        ..Default::default()
    };
    fs::copy_with(&file, &file, overwrite).await.unwrap_err();
    fs::copy_with(&file, folder.join("missing/../tree/file"), overwrite)
        .await
        .unwrap_err();
    fs::copy(&tree, tree.join("inside")).await.unwrap_err();
    fs::copy(&file, &tree).await.unwrap_err();
    fs::copy(&tree, &file).await.unwrap_err();
    fs::copy_file(&file, &file).await.unwrap();
    assert_eq!(fs::read_file_string(&file).await.unwrap(), "kept");
    assert_eq!(
        fs::read_directory(&tree).await.unwrap(),
        [PathBuf::from("file")]
    );

    let copy = folder.join("new/copy");
    fs::copy(&tree, &copy).await.unwrap();
    fs::write_file_string(copy.join("file"), "changed")
        .await
        .unwrap();
    fs::copy(&tree, &copy).await.unwrap();
    let text = fs::read_file_string(copy.join("file")).await.unwrap();
    assert_eq!(text, "changed", "an existing file is skipped by default");
    fs::copy_with(&tree, &copy, overwrite).await.unwrap();
    let text = fs::read_file_string(copy.join("file")).await.unwrap();
    assert_eq!(text, "kept");
    scope.close().await;
}

#[tokio::test]
async fn a_file_has_one_cursor_that_positioned_calls_leave_alone() {
    let scope = Scope::new();
    let path = folder(&scope).await.join("file");
    let options = OpenOptions {
        flag: OpenFlag::WriteRead,
        ..Default::default()
    };
    let file = fs::open_with(&path, options).await.unwrap();
    file.write_all("hello world").await.unwrap();
    assert_eq!(file.read_alloc(5).await.unwrap(), None);
    file.seek(0);
    assert_eq!(file.read_alloc(5).await.unwrap().unwrap(), b"hello");
    assert_eq!(file.read_alloc_at(5, 6).await.unwrap().unwrap(), b"world");
    file.write_at("W", 6).await.unwrap();
    assert_eq!(file.read_alloc(100).await.unwrap().unwrap(), b" World");
    file.truncate(5).await.unwrap();
    assert_eq!(file.seek_by(0).unwrap(), 5);
    file.seek_by(-6).unwrap_err();

    let options = OpenOptions {
        flag: OpenFlag::Append,
        ..Default::default()
    };
    let appended = fs::open_with(&path, options).await.unwrap();
    appended.write_all("!").await.unwrap();
    assert_eq!(fs::read_file_string(&path).await.unwrap(), "hello!");
    drop((file, appended));
    scope.close().await;
}

#[tokio::test]
async fn a_stream_reads_the_asked_part_in_chunks() {
    let scope = Scope::new();
    let path = folder(&scope).await.join("file");
    fs::write_file(&path, *b"0123456789").await.unwrap();
    let options = StreamOptions {
        bytes_to_read: Some(5),
        chunk_size: 2,
        offset: 3,
    };
    let chunks = collect(fs::stream_with(&path, options)).await;
    assert_eq!(chunks, [&b"34"[..], b"56", b"7"]);
    assert_eq!(collect(fs::stream(&path)).await.concat(), b"0123456789");
    scope.close().await;
}

#[tokio::test]
async fn text_reads_as_a_text_decoder_reads_it() {
    let scope = Scope::new();
    let path = folder(&scope).await.join("file");
    fs::write_file(&path, *b"\xef\xbb\xbfa\xff").await.unwrap();
    assert_eq!(fs::read_file_string(&path).await.unwrap(), "a\u{fffd}");
    scope.close().await;
}

#[tokio::test]
async fn a_temporary_file_that_cannot_be_made_leaves_no_directory() {
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let options = TempOptions {
        directory: Some(folder.clone()),
        suffix: "x".repeat(300),
        ..Default::default()
    };
    fs::make_temp_file(options).await.unwrap_err();
    assert_eq!(
        fs::read_directory(&folder).await.unwrap(),
        [] as [PathBuf; 0]
    );
    scope.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_copy_keeps_modes_and_never_follows_a_link_back_to_its_source() {
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let (source, target) = (folder.join("source"), folder.join("target"));
    fs::make_directory(&source).await.unwrap();
    fs::make_directory(source.join("sub")).await.unwrap();
    let file = source.join("sub/file");
    fs::write_file_string(&file, "kept").await.unwrap();
    fs::chmod(source.join("sub"), 0o500).await.unwrap();
    fs::copy(&source, &target).await.unwrap();
    assert_eq!(
        fs::stat(target.join("sub")).await.unwrap().mode & 0o777,
        0o500
    );
    fs::chmod(source.join("sub"), 0o700).await.unwrap();
    fs::chmod(target.join("sub"), 0o700).await.unwrap();

    let recursive = RemoveOptions {
        recursive: true,
        force: false,
    };
    fs::remove_with(target.join("sub"), recursive)
        .await
        .unwrap();
    fs::symlink(source.join("sub"), target.join("sub"))
        .await
        .unwrap();
    let overwrite = CopyOptions {
        overwrite: true,
        ..Default::default()
    };
    fs::copy_with(&source, &target, overwrite)
        .await
        .unwrap_err();
    let hard_link = folder.join("hard-link");
    fs::link(&file, &hard_link).await.unwrap();
    fs::copy_file(&file, &hard_link).await.unwrap();
    fs::remove_with(target.join("sub/"), recursive)
        .await
        .unwrap();
    assert!(!fs::exists(target.join("sub")).await.unwrap());
    assert_eq!(fs::read_file_string(&file).await.unwrap(), "kept");
    scope.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_pipe_is_not_copied_and_reads_while_it_is_written() {
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let pipe = folder.join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    fs::copy(&pipe, folder.join("copy")).await.unwrap_err();

    let options = OpenOptions {
        flag: OpenFlag::ReadWrite,
        ..Default::default()
    };
    let file = fs::open_with(&pipe, options).await.unwrap();
    let (read, ()) = tokio::join!(file.read_alloc(5), async {
        file.seek(0);
        file.write_all("hello").await.unwrap();
    });
    assert_eq!(read.unwrap().unwrap(), b"hello");
    scope.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn windows_errors_have_the_reason_node_gives() {
    use std::os::windows::fs::OpenOptionsExt;
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let file = folder.join("file");
    let held = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let error = fs::read_file(&file).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::Busy));
    let moved = folder.with_extension("moved");
    let error = fs::rename(&folder, moved).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::PermissionDenied));
    assert!(!fs::exists(folder.join("a?b")).await.unwrap());
    let force = RemoveOptions {
        force: true,
        ..Default::default()
    };
    fs::remove_with(folder.join("a?b"), force).await.unwrap();
    drop(held);
    scope.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn a_copy_replaces_a_junction_and_leaves_what_it_points_to() {
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let (shared, junction) = (folder.join("shared"), folder.join("junction"));
    let file = shared.join("file");
    fs::make_directory(&shared).await.unwrap();
    fs::write_file_string(&file, "kept").await.unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&junction, &shared])
        .output();
    assert!(made.unwrap().status.success());

    let overwrite = CopyOptions {
        overwrite: true,
        ..Default::default()
    };
    let other = folder.join("other");
    fs::make_directory(&other).await.unwrap();
    fs::copy_with(&other, &junction, overwrite)
        .await
        .unwrap_err();
    fs::copy_with(&junction, folder.join("other/../junction"), overwrite)
        .await
        .unwrap_err();
    assert!(fs::lstat(&junction).await.unwrap().kind == FileType::SymbolicLink);
    fs::copy_with(&file, &junction, overwrite).await.unwrap();
    assert_eq!(fs::read_file_string(&junction).await.unwrap(), "kept");
    assert_eq!(fs::read_file_string(&file).await.unwrap(), "kept");
    scope.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn times_can_be_set_on_a_file_its_owner_cannot_read() {
    use std::time::SystemTime;
    let scope = Scope::new();
    let path = folder(&scope).await.join("file");
    fs::write_file_string(&path, "").await.unwrap();
    fs::chmod(&path, 0o200).await.unwrap();
    let before_1970 = SystemTime::UNIX_EPOCH - Duration::from_millis(1500);
    fs::utimes(&path, SystemTime::UNIX_EPOCH, before_1970)
        .await
        .unwrap();
    assert_eq!(fs::stat(&path).await.unwrap().mtime, Some(before_1970));
    scope.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn no_follow_refuses_a_link() {
    let scope = Scope::new();
    let folder = folder(&scope).await;
    let link = folder.join("link");
    fs::write_file_string(folder.join("file"), "a")
        .await
        .unwrap();
    fs::symlink("file", &link).await.unwrap();
    fs::open(&link).await.unwrap();
    let options = OpenOptions {
        no_follow: true,
        ..Default::default()
    };
    let error = fs::open_with(&link, options).await.unwrap_err();
    assert_eq!(error.tag(), Some(SystemErrorTag::BadResource));
    scope.close().await;
}
