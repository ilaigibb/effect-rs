//! Effect's glob tests, from `FileSystem.test-utils.ts` and `FileSystem.test.ts`, and our own.

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};

use rsfx::glob::escape;
use rsfx::ignore_file::{dockerignore, gitignore};
use rsfx::path_filter::{
    PathFilter, PathMatcher, exclude, exclude_matcher, include, include_matcher,
};

use super::*;

async fn tree(scope: &Scope, files: &[&str]) -> PathBuf {
    let root = folder(scope).await;
    for file in files {
        write(&root, file);
    }
    root
}

/// Makes an empty file and the folders above it.
fn write(root: &Path, file: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

async fn fixture(scope: &Scope) -> PathBuf {
    let files = [
        "README.md",
        ".env",
        "src/index.ts",
        "src/sub/deep.ts",
        "src/sub/deep.js",
        "a/x.ts",
        "b/y.ts",
        ".hidden/secret.ts",
        "node_modules/pkg/index.ts",
    ];
    tree(scope, &files).await
}

async fn try_find(root: impl Into<PathBuf>, input: impl Into<GlobInput>) -> Result<Vec<String>> {
    let root = root.into();
    let paths = fs::glob_with(input, GlobOptions { root }).await?;
    let text = |path: PathBuf| path.into_os_string().into_string().unwrap();
    Ok(paths.into_iter().map(text).collect())
}

async fn find(root: impl Into<PathBuf>, input: impl Into<GlobInput>) -> Vec<String> {
    try_find(root, input).await.unwrap()
}

/// A pattern whose wildcards match names that start with `.`.
fn dotted(pattern: &str) -> PathFilter {
    PathFilter::select([include(pattern).unwrap()]).unwrap()
}

fn plain(pattern: &str) -> PathFilter {
    PathFilter::select([pattern]).unwrap()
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

/// `input`, and every entry the walk looked at while it searched for it.
fn watched(input: PathFilter) -> (PathFilter, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = {
        let seen = Arc::clone(&seen);
        move |path: &str, _: bool| {
            seen.lock().unwrap().push(path.to_owned());
            false
        }
    };
    let filter = input.restrict(PathFilter::new([exclude_matcher(record)]));
    (filter, seen)
}

#[tokio::test]
async fn finds_what_effect_finds() {
    let scope = Scope::new();
    let root = fixture(&scope).await;
    let git = |source| gitignore(source);
    let docker = |source| dockerignore(source).unwrap();
    let but = |excluded: &[&str]| {
        PathFilter::new(excluded.iter().map(|pattern| exclude(*pattern).unwrap()))
    };
    let sources = [
        "a/x.ts",
        "b/y.ts",
        "node_modules/pkg/index.ts",
        "src/index.ts",
        "src/sub/deep.ts",
    ];
    let cases: [(GlobInput, &[&str]); _] = [
        ("**/*.ts".into(), &sources),
        (".*".into(), &[".env", ".hidden"]),
        (
            "src/**".into(),
            &[
                "src",
                "src/index.ts",
                "src/sub",
                "src/sub/deep.js",
                "src/sub/deep.ts",
            ],
        ),
        ("*/".into(), &["a", "b", "node_modules", "src"]),
        ("{a,b}/*.ts".into(), &["a/x.ts", "b/y.ts"]),
        ("src/index.ts".into(), &["src/index.ts"]),
        ("readme.*".into(), &[]),
        ("**/.".into(), &[]),
        ("src/index.ts/.".into(), &[]),
        ("src/.".into(), &["src"]),
        (".".into(), &[]),
        (
            dotted("**/*.ts").restrict(but(&["node_modules"])).into(),
            &[
                ".hidden/secret.ts",
                "a/x.ts",
                "b/y.ts",
                "src/index.ts",
                "src/sub/deep.ts",
            ],
        ),
        (
            plain("*")
                .restrict(but(&["**/src/", "**/README.md/"]))
                .into(),
            &["README.md", "a", "b", "node_modules"],
        ),
        (
            dotted("**/*.ts")
                .restrict(docker(
                    "node_modules\n.hidden\n!node_modules/pkg/index.ts\n",
                ))
                .into(),
            &sources,
        ),
        (
            dotted("**/*.ts")
                .restrict(docker("node_modules\nsrc\n!**/index.ts\n"))
                .into(),
            &[
                ".hidden/secret.ts",
                "a/x.ts",
                "b/y.ts",
                "node_modules/pkg/index.ts",
                "src/index.ts",
            ],
        ),
        (
            dotted("**/*.ts")
                .restrict(docker("src\n!src/index.ts\nsrc\n"))
                .into(),
            &[
                ".hidden/secret.ts",
                "a/x.ts",
                "b/y.ts",
                "node_modules/pkg/index.ts",
                "src/index.ts",
            ],
        ),
        (
            dotted("**/*.ts")
                .restrict(git("node_modules\n!node_modules/pkg/index.ts\n"))
                .into(),
            &[
                ".hidden/secret.ts",
                "a/x.ts",
                "b/y.ts",
                "src/index.ts",
                "src/sub/deep.ts",
            ],
        ),
        (
            plain("**/*.ts")
                .restrict(
                    git("a\n!.hidden/secret.ts\n!node_modules/pkg/index.ts\n")
                        .concat(but(&["node_modules"]))
                        .unwrap(),
                )
                .into(),
            &["b/y.ts", "src/index.ts", "src/sub/deep.ts"],
        ),
        (
            dotted("*").restrict(git("/*/\n!/src/\n")).into(),
            &[".env", "README.md", "src"],
        ),
        (
            dotted("node_modules/**")
                .restrict(docker("node_modules\n!node_modules/*/**\n"))
                .into(),
            &["node_modules/pkg/index.ts"],
        ),
        // The selection does not bypass a rule that drops a folder above.
        (
            plain("**/*.ts").restrict(git("node_modules\n")).into(),
            &["a/x.ts", "b/y.ts", "src/index.ts", "src/sub/deep.ts"],
        ),
        (plain("src/*.ts").restrict(but(&["src"])).into(), &[]),
        // A list with only exclusions keeps the rest.
        (
            ["!**/*.ts", "!node_modules", "!src/sub"].into(),
            &[".env", ".hidden", "README.md", "a", "b", "src"],
        ),
        (
            ["**/*.ts", "!**/index.ts"].into(),
            &["a/x.ts", "b/y.ts", "src/sub/deep.ts"],
        ),
        (
            PathFilter::empty().into(),
            &[
                ".env",
                ".hidden",
                ".hidden/secret.ts",
                "README.md",
                "a",
                "a/x.ts",
                "b",
                "b/y.ts",
                "node_modules",
                "node_modules/pkg",
                "node_modules/pkg/index.ts",
                "src",
                "src/index.ts",
                "src/sub",
                "src/sub/deep.js",
                "src/sub/deep.ts",
            ],
        ),
    ];
    for (input, expected) in cases {
        let found = find(&root, input.clone()).await;
        assert_eq!(found, expected, "{input:?}");
    }
    scope.close().await;
}

#[tokio::test]
async fn reads_only_folders_that_may_hold_a_kept_path() {
    let scope = Scope::new();
    let files = ["d/other/x.ts", "d/sub/keep", "d/sub/x.ts", "d/x.ts", "e/f"];
    let root = tree(&scope, &files).await;
    let whole = [
        "d",
        "d/other",
        "d/other/x.ts",
        "d/sub",
        "d/sub/keep",
        "d/sub/x.ts",
        "d/x.ts",
    ];
    let git = gitignore("d\n!d/sub/keep\n");
    let docker = |source| dockerignore(source).unwrap();
    let inherited = [
        exclude("d").unwrap().self_only(),
        include("d").unwrap().inherit(),
    ];
    let top = ["d", "e", "e/f"];
    let through_sub = [
        "d",
        "d/other",
        "d/sub",
        "d/sub/keep",
        "d/sub/x.ts",
        "d/x.ts",
        "e",
        "e/f",
    ];
    let cases: [(PathFilter, &[&str], &[&str]); _] = [
        (plain("**").restrict(git), &["e", "e/f"], &top),
        (
            plain("**").restrict(docker("d\n!d/sub/keep\n")),
            &["d/sub/keep", "e", "e/f"],
            &through_sub,
        ),
        (
            plain("**").restrict(docker("d\n!d/sub/keep\nd\n")),
            &["d/sub/keep", "e", "e/f"],
            &through_sub,
        ),
        // Names are looked up, not listed.
        (plain("d/x.ts"), &["d/x.ts"], &["d", "d/x.ts"]),
        (
            PathFilter::select(["d/x.ts", "d/sub/x.ts"]).unwrap(),
            &["d/sub/x.ts", "d/x.ts"],
            &["d", "d/sub", "d/sub/x.ts", "d/x.ts"],
        ),
        (plain("d"), &["d"], &["d"]),
        (
            PathFilter::select([include("keep").unwrap().with_scope("d/sub").unwrap()]).unwrap(),
            &["d/sub/keep"],
            &["d", "d/sub", "d/sub/keep"],
        ),
        (PathFilter::select(inherited).unwrap(), &whole, &whole),
    ];
    for (input, expected, looked_at) in cases {
        let (filter, seen) = watched(input.clone());
        assert_eq!(find(&root, filter).await, expected, "{input:?}");
        let mut seen = std::mem::take(&mut *seen.lock().unwrap());
        seen.sort();
        assert_eq!(seen, looked_at, "{input:?}");
    }
    scope.close().await;
}

#[tokio::test]
async fn a_matcher_can_say_which_folders_to_skip() {
    struct Index {
        hints: bool,
    }
    impl PathMatcher for Index {
        fn matches(&self, path: &str, _: bool) -> bool {
            path == "node_modules/pkg/index.ts"
        }
        fn matches_below(&self, directory: &str) -> bool {
            !self.hints || ["", "node_modules", "node_modules/pkg"].contains(&directory)
        }
    }
    let scope = Scope::new();
    let root = fixture(&scope).await;
    for hints in [false, true] {
        let top = exclude_matcher(|path: &str, _: bool| !path.contains('/')).inherit();
        let rules = PathFilter::new([top, include_matcher(Index { hints })]);
        let (filter, seen) = watched(plain("**/*.ts").restrict(rules));
        assert_eq!(find(&root, filter).await, ["node_modules/pkg/index.ts"]);
        let entered = seen.lock().unwrap().contains(&"src/index.ts".to_owned());
        assert_eq!(entered, !hints);
    }
    scope.close().await;
}

#[tokio::test]
async fn an_absolute_pattern_ignores_the_root_and_answers_absolute_paths() {
    let scope = Scope::new();
    let root = fixture(&scope).await;
    write(&root, "!src/wanted.ts");
    let start = root.to_str().unwrap().replace('\\', "/");
    let under = |paths: &[&str]| -> Vec<String> {
        paths.iter().map(|path| format!("{start}{path}")).collect()
    };
    let pattern = |rest: &str| escape(&start) + rest;

    let expected = under(&[
        "/src",
        "/src/index.ts",
        "/src/sub",
        "/src/sub/deep.js",
        "/src/sub/deep.ts",
    ]);
    assert_eq!(find("", pattern("/src/**")).await, expected);
    assert_eq!(find(root.join("a"), pattern("/src/**")).await, expected);
    let wanted = under(&["/!src/wanted.ts"]);
    assert_eq!(find("", pattern("/!src/*.ts")).await, wanted);

    let top = &start[..start.find('/').unwrap() + 1];
    assert_eq!(find("missing", top).await, [top]);
    assert_eq!(find("missing", format!("{top}**/.")).await, [""; 0]);
    let found = find("missing", format!("{top}{{,no such file}}")).await;
    assert_eq!(found, [top]);
    #[cfg(unix)]
    {
        // `C:` below `/` is a folder's name, not a drive.
        write(&root, "C:/file.ts");
        let file = under(&["/C:/file.ts"]);
        assert_eq!(find("", pattern("/C:/*")).await, file);
        assert_eq!(find(&root, "*/file.ts").await, ["C:/file.ts"]);
    }
    scope.close().await;
}

#[tokio::test]
async fn a_root_can_be_written_in_any_way() {
    let scope = Scope::new();
    let root = fixture(&scope).await;
    let parts = ["index.ts", "sub", "sub/deep.js", "sub/deep.ts"];
    let slash = PathBuf::from(format!("{}/", root.join("src").display()));
    let canonical = std::fs::canonicalize(root.join("src")).unwrap();
    for src in [
        root.join("src"),
        root.join("a").join("..").join("src"),
        slash,
        canonical,
    ] {
        assert_eq!(find(&src, "**").await, parts, "{src:?}");
        assert_eq!(find(&src, "sub/deep.ts").await, ["sub/deep.ts"], "{src:?}");
    }
    assert_eq!(find(root.join("missing"), "**").await, [""; 0]);
    assert_eq!(find(root.join("README.md"), "**").await, [""; 0]);
    // Cargo runs tests in the package's folder.
    let own = fs::glob("tests/file_system/*.rs").await.unwrap();
    assert!(own.contains(&PathBuf::from("tests/file_system/glob.rs")));
    let listed = fs::glob("*.toml").await.unwrap();
    assert_eq!(listed, [PathBuf::from("Cargo.toml")]);
    scope.close().await;
}

#[tokio::test]
async fn a_link_is_followed_only_when_a_segment_names_it() {
    let scope = Scope::new();
    let root = tree(&scope, &["target/file.ts", "target/other.ts"]).await;
    let target = root.join("target");
    link_folder(&target, &root.join("link"));
    // `**` would never end if it followed this one.
    link_folder(&root, &target.join("loop"));

    let all = [
        "link",
        "target",
        "target/file.ts",
        "target/loop",
        "target/other.ts",
    ];
    assert_eq!(find(&root, "**").await, all);
    assert_eq!(find(&root, PathFilter::empty()).await, all);
    let behind = ["link/file.ts", "link/other.ts"];
    assert_eq!(find(&root, "link/*.ts").await, behind);
    assert_eq!(find(&root, "l*/*.ts").await, behind);
    let files = ["link/file.ts", "target/file.ts", "target/other.ts"];
    assert_eq!(find(&root, ["link/file.ts", "**/*.ts"]).await, files);
    // A link is not a folder itself.
    assert_eq!(find(&root, "link/").await, [""; 0]);
    let both = PathFilter::select(["link/file.ts", "**/*.ts"]).unwrap();
    let found = find(&root, both.restrict(plain("link/*"))).await;
    assert_eq!(found, ["link/file.ts"]);

    let inherited = |pattern: &str| {
        let rule = include(pattern).unwrap().inherit();
        PathFilter::select([rule]).unwrap()
    };
    let named = [
        "link",
        "link/file.ts",
        "link/loop",
        "link/other.ts",
        "target",
        "target/file.ts",
        "target/loop",
        "target/other.ts",
    ];
    assert_eq!(find(&root, inherited("*")).await, named);
    assert_eq!(find(&root, inherited("**")).await, all);

    let folders = gitignore("link/\ntarget/\n");
    let except = |pattern: &str| plain(pattern).restrict(folders.clone());
    assert_eq!(find(&root, except("**")).await, ["link"]);
    assert_eq!(find(&root, except("link")).await, ["link"]);
    let file = find(&root, except("link/file.ts")).await;
    assert_eq!(file, ["link/file.ts"]);
    scope.close().await;
}

#[tokio::test]
async fn a_broken_link_is_an_entry() {
    let scope = Scope::new();
    let root = tree(&scope, &["gone/file", "file"]).await;
    link_folder(&root.join("gone"), &root.join("dangling"));
    std::fs::remove_dir_all(root.join("gone")).unwrap();
    // On Windows a junction, which leads nowhere when it is to a file.
    link_folder(&root.join("file"), &root.join("to_file"));
    for link in ["dangling", "to_file"] {
        assert_eq!(find(&root, link).await, [link]);
        assert_eq!(find(&root, format!("{link}/*")).await, [""; 0]);
    }
    assert_eq!(find(&root, "**").await, ["dangling", "file", "to_file"]);
    scope.close().await;
}

#[tokio::test]
async fn a_pattern_no_path_can_match_is_a_bad_argument() {
    let scope = Scope::new();
    let root = tree(&scope, &["a/b/file.ts"]).await;
    let start = escape(&root.to_str().unwrap().replace('\\', "/"));
    let inputs: [GlobInput; _] = [
        "//server/share".into(),
        "../a/*.ts".into(),
        "src/../a/*.ts".into(),
        "src\\/index.ts".into(),
        "{**/src\\/index.ts/.,README.md}".into(),
        format!("{start}/a\\/b/file.ts").into(),
        format!("{start}/a/../a").into(),
        ["*.ts", "/a"].into(),
        "!/a".into(),
    ];
    for input in inputs {
        let error = try_find(&root, input.clone()).await.unwrap_err();
        assert_eq!(error.tag(), None, "{input:?}: {error}");
    }
    let error = try_find(&root, "../a").await.unwrap_err().to_string();
    assert!(error.starts_with("FileSystem.glob: "), "{error}");
    assert!(error.ends_with("../a"), "{error}");
    scope.close().await;
}

#[tokio::test]
async fn names_sort_as_in_javascript() {
    let scope = Scope::new();
    // By UTF-16, an emoji comes before U+FF5E, and `Z` before `a`.
    let sorted = ["Z", "a", "a-b", "a.b", "é", "😀", "～"];
    let mut files = sorted;
    files.reverse();
    let root = tree(&scope, &files).await;
    assert_eq!(find(&root, "*").await, sorted);
    let looked_up = GlobInput::from(files);
    assert_eq!(find(&root, looked_up).await, sorted);
    scope.close().await;
}

/// The walk is held at the first entry until its caller is gone.
#[tokio::test]
async fn dropping_the_future_ends_the_walk() {
    let scope = Scope::new();
    let files = ["a/x", "b/x", "c/x"];
    let root = tree(&scope, &files).await;
    let (started, has_started) = tokio::sync::oneshot::channel();
    let (release, released) = mpsc::channel::<()>();
    let (visit, visited) = tokio::sync::mpsc::unbounded_channel();
    let hold = Mutex::new(Some((started, released)));
    let matcher = move |path: &str, _: bool| {
        if let Some((started, released)) = hold.lock().unwrap().take() {
            started.send(()).unwrap();
            let _ = released.recv();
        }
        visit.send(path.to_owned()).unwrap();
        true
    };
    let filter = PathFilter::select([include_matcher(matcher)]).unwrap();
    let options = GlobOptions { root };
    let walk = tokio::spawn(fs::glob_with(filter, options));
    has_started.await.unwrap();
    walk.abort();
    walk.await.unwrap_err();
    drop(release);
    let mut visited = visited;
    let mut seen = Vec::new();
    // Ends once the walk has dropped the filter.
    while let Some(path) = visited.recv().await {
        seen.push(path);
    }
    assert_eq!(seen, ["a", "b", "c"], "nothing in them was read");
    scope.close().await;
}

#[cfg(unix)]
mod unix {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[tokio::test]
    async fn an_unreadable_folder_fails_only_when_it_is_named() {
        let scope = Scope::new();
        let root = tree(&scope, &["open/x.ts", "secret/x.ts", "src/x.ts"]).await;
        let secret = root.join("secret");
        set_mode(&secret, 0o000);
        // Root reads everything.
        if std::fs::read_dir(&secret).is_err() {
            let readable = ["open/x.ts", "src/x.ts"];
            assert_eq!(find(&root, "*/x.ts").await, readable);
            assert_eq!(find(&root, "**/*.ts").await, readable);
            for (root, pattern) in [
                (&secret, "**"),
                (&root, "secret/**"),
                (&root, "secret/*.ts"),
                (&root, "secret/x.ts"),
            ] {
                let error = try_find(root, pattern).await.unwrap_err();
                assert_eq!(error.tag(), Some(SystemErrorTag::PermissionDenied));
            }
            // A folder that cannot be listed still has the names one knows.
            set_mode(&root, 0o111);
            assert_eq!(find(&root, "src/*.ts").await, ["src/x.ts"]);
            try_find(&root, "*").await.unwrap_err();
            set_mode(&root, 0o755);
        }
        set_mode(&secret, 0o755);
        scope.close().await;
    }

    #[tokio::test]
    async fn a_name_that_is_not_unicode_is_kept_as_it_is() {
        let scope = Scope::new();
        let root = folder(&scope).await;
        let name = Path::new(std::ffi::OsStr::from_bytes(b"bad\xff"));
        std::fs::create_dir(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("file"), "").unwrap();
        let options = GlobOptions { root: root.clone() };
        let found = fs::glob_with("bad?/*", options).await.unwrap();
        assert_eq!(found, [name.join("file")]);
        assert!(root.join(&found[0]).exists());
        scope.close().await;
    }

    #[tokio::test]
    async fn a_link_to_itself_is_an_entry_but_leads_nowhere() {
        let scope = Scope::new();
        let root = folder(&scope).await;
        std::os::unix::fs::symlink("loop", root.join("loop")).unwrap();
        assert_eq!(find(&root, "*").await, ["loop"]);
        assert_eq!(find(&root, "*/*").await, [""; 0]);
        // Looking the name up fails to find it, as in Effect.
        assert_eq!(find(&root, "loop").await, [""; 0]);
        scope.close().await;
    }
}
