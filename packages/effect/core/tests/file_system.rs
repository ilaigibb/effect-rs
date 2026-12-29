extern crate rsfx_core as rsfx;

use std::future::poll_fn;
use std::path::PathBuf;
use std::pin::Pin;

use futures_core::Stream;
use rsfx::file_system::{self as fs, *};
use rsfx::{Scope, SystemErrorTag};

async fn folder(scope: &Scope) -> PathBuf {
    let options = TempOptions {
        prefix: "rsfx-fs-".into(),
        ..Default::default()
    };
    fs::make_temp_directory_scoped(scope, options)
        .await
        .unwrap()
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
    fs::copy(&tree, tree.join("inside")).await.unwrap_err();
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
