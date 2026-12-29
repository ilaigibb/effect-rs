//! What `effect/Path` does and [`std::path`] does not. For joining, splitting, extensions and
//! `is_absolute`, use the methods of [`Path`].
//!
//! Each follows the rules of the OS it runs on, as `NodePath.layer` does. A failure is an
//! [`io::Error`]: of kind `InvalidInput` for what Effect fails with `BadArgument`.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, MAIN_SEPARATOR_STR, Path, PathBuf, Prefix, is_separator};

/// `Path.normalize`: resolves `.` and `..` by the text alone, without reading the disk, so a link
/// before a `..` is not followed. Keeps a trailing separator, and an empty path is `.`.
pub fn normalize(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let mut normal = lexical(path);
    if normal.is_empty() {
        normal.push(".");
    } else if is_bare_drive(Path::new(&normal)) {
        // `C:` is the current directory of its drive.
        normal.push(".");
    }
    if ends_with_separator(path) && !ends_with_separator(Path::new(&normal)) {
        normal.push(MAIN_SEPARATOR_STR);
    }
    normal.into()
}

/// `Path.resolve` for one path: absolute, from the current directory, and normalized without a
/// trailing separator. To resolve from another directory, [`Path::join`] onto it first.
///
/// [`std::path::absolute`] is close, but keeps `..` on Unix. Fails only when the current directory
/// is needed and cannot be read.
pub fn resolve(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = path.as_ref();
    if path.is_absolute() {
        return Ok(lexical(path).into());
    }
    let mut components = path.components();
    let joined = match components.next() {
        // `C:a` is relative to the current directory of its drive, which `join` does not know.
        Some(Component::Prefix(drive)) => {
            let mut joined = std::path::absolute(drive.as_os_str())?.into_os_string();
            // As text: `join` would let the `D:` of `C:D:\x` replace the drive.
            joined.push(MAIN_SEPARATOR_STR);
            joined.push(components.as_path());
            joined.into()
        }
        _ => std::env::current_dir()?.join(path),
    };
    Ok(lexical(&joined).into())
}

/// `Path.resolveWithin`: `path` resolved from `root`, or `None` when it is absolute or leaves
/// `root`. By the text alone: a link in there may still lead out.
///
/// On Windows a path that starts at a drive or a separator counts as absolute. This does not refuse
/// the other names Windows gives a file, such as `a.txt::$DATA`.
pub fn resolve_within(
    root: impl AsRef<Path>,
    path: impl AsRef<Path>,
) -> io::Result<Option<PathBuf>> {
    let path = path.as_ref();
    let is_rooted = matches!(
        path.components().next(),
        Some(Component::Prefix(_) | Component::RootDir)
    );
    if is_rooted {
        return Ok(None);
    }
    let root = resolve(root)?;
    let resolved = resolve(root.join(path))?;
    Ok(resolved.starts_with(&root).then_some(resolved))
}

/// `Path.relative`: the path that leads from the directory `from` to `to`, by the text alone.
/// Both are resolved first, and equal paths give an empty one.
///
/// On Windows names compare without case, `\\?\C:\` is the same root as `C:\`, and with no way
/// from one root to the other, such as between drives, the answer is `to` itself, absolute.
pub fn relative(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<PathBuf> {
    let (from, to) = (resolve(from)?, resolve(to)?);
    let (from_prefix, from_names) = split_absolute(&from);
    let (to_prefix, to_names) = split_absolute(&to);
    if !same_root(from_prefix, to_prefix) {
        return Ok(to);
    }
    let shared = from_names
        .iter()
        .zip(&to_names)
        .take_while(|(from, to)| same_name(from, to))
        .count();
    let mut names = vec![OsStr::new(".."); from_names.len() - shared];
    names.extend(&to_names[shared..]);
    Ok(join_names(OsString::new(), &names).into())
}

/// `Path.fromFileUrl`: the path a `file:` URL names, such as `url.as_str()` of a parsed one.
///
/// Fails on another scheme, malformed percent-encoding, an encoded separator, and a host on Unix.
/// On Windows a host is a UNC server, and a path without one must start at a drive.
pub fn from_file_url(url: &str) -> io::Result<PathBuf> {
    let rest = match url.split_at_checked("file:".len()) {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("file:") => rest,
        _ => return Err(invalid("the URL must be of scheme file")),
    };
    // URLs of this scheme read `\` as `/`.
    let rest = rest
        .split(['?', '#'])
        .next()
        .unwrap_or(rest)
        .replace('\\', "/");
    let (host, path) = match rest.strip_prefix("//") {
        Some(rest) => {
            let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            // `file://C:/x` has a drive where the host should be.
            if is_drive(host) {
                ("", rest)
            } else {
                (host, path)
            }
        }
        None => ("", rest.as_str()),
    };
    let encoded = path.to_ascii_lowercase();
    if encoded.contains("%2f") || (cfg!(windows) && encoded.contains("%5c")) {
        return Err(invalid("a file URL must not have an encoded separator"));
    }
    let path = percent_decode(path)?;
    let path = path.strip_prefix('/').unwrap_or(&path);
    let has_host = !host.is_empty() && !host.eq_ignore_ascii_case("localhost");
    if !cfg!(windows) {
        return if has_host {
            Err(invalid("a file URL must not have a host here"))
        } else {
            Ok(normalize(format!("/{path}")))
        };
    }
    let path = if has_host {
        format!("//{}/{path}", file_host(host)?)
    } else if path.starts_with('/') {
        // Its leading separators would read as a share, or as `\\?\`.
        return Err(invalid("a file URL without a host must start at a drive"));
    } else if is_drive(path) {
        format!("{path}/")
    } else {
        path.to_owned()
    };
    let is_rooted = matches!(
        Path::new(&path).components().next(),
        Some(Component::Prefix(_))
    ) && Path::new(&path).is_absolute();
    if is_rooted {
        Ok(normalize(path))
    } else {
        Err(invalid(
            "a file URL's path must start at a drive or a share",
        ))
    }
}

/// `Path.toFileUrl`: the `file:` URL of a path, which is resolved first. Keeps a trailing
/// separator.
///
/// Fails on a path that is not Unicode, and on Windows device paths such as `\\.\pipe\x`.
pub fn to_file_url(path: impl AsRef<Path>) -> io::Result<String> {
    let path = path.as_ref();
    let resolved = resolve(path)?;
    let (prefix, names) = split_absolute(&resolved);
    let unicode = |name: &OsStr| {
        name.to_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("a file URL needs a Unicode path"))
    };
    let mut url = String::from("file://");
    match prefix {
        None => {}
        Some(Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) => {
            url.extend(['/', drive.into(), ':']);
        }
        Some(Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share)) => {
            url.push_str(&file_host(&unicode(server)?)?);
            url.push('/');
            percent_encode(&unicode(share)?, &mut url);
        }
        Some(_) => return Err(invalid("a device path has no file URL")),
    }
    for name in &names {
        url.push('/');
        percent_encode(&unicode(name)?, &mut url);
    }
    let is_share = matches!(prefix, Some(Prefix::UNC(..) | Prefix::VerbatimUNC(..)));
    if ends_with_separator(path) || (names.is_empty() && !is_share) {
        url.push('/');
    }
    Ok(url)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// The path without `.`, `..` it can resolve, or a trailing separator. Empty for no segments.
fn lexical(path: &Path) -> OsString {
    let mut root = OsString::new();
    let mut names: Vec<&OsStr> = Vec::new();
    let mut rooted = false;
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                // Written with `/` it stays so in the component.
                Prefix::UNC(server, share) => {
                    for part in [r"\\".as_ref(), server, r"\".as_ref(), share] {
                        root.push(part);
                    }
                }
                Prefix::DeviceNS(device) => {
                    root.push(r"\\.\");
                    root.push(device);
                    // `components` gives a bare device, such as `\\.\COM1`, a root it does not have.
                    if prefix.as_os_str().len() == path.as_os_str().len() {
                        return root;
                    }
                }
                _ => root.push(prefix.as_os_str()),
            },
            Component::RootDir => {
                rooted = true;
                root.push(MAIN_SEPARATOR_STR);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if names.last().is_some_and(|name| *name != "..") {
                    names.pop();
                } else if !rooted {
                    names.push("..".as_ref());
                }
            }
            Component::Normal(name) => names.push(name),
        }
    }
    join_names(root, &names)
}

fn join_names(root: OsString, names: &[&OsStr]) -> OsString {
    let mut path = root;
    // `a\..\C:\x` must not turn into the absolute `C:\x`.
    if path.is_empty()
        && let Some(first) = names.first()
        && matches!(
            Path::new(first).components().next(),
            Some(Component::Prefix(_))
        )
    {
        path.push(".");
        path.push(MAIN_SEPARATOR_STR);
    }
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            path.push(MAIN_SEPARATOR_STR);
        }
        path.push(name);
    }
    path
}

/// Whether `path` is only a drive, such as `C:`.
fn is_bare_drive(path: &Path) -> bool {
    let mut components = path.components();
    matches!(
        components.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    ) && components.next().is_none()
}

fn ends_with_separator(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes
        .last()
        .is_some_and(|byte| is_separator((*byte).into()))
}

/// The prefix and the names of a resolved path.
fn split_absolute(path: &Path) -> (Option<Prefix<'_>>, Vec<&OsStr>) {
    let mut prefix = None;
    let mut names = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(found) => prefix = Some(found.kind()),
            Component::Normal(name) => names.push(name),
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
        }
    }
    (prefix, names)
}

fn same_root(from: Option<Prefix<'_>>, to: Option<Prefix<'_>>) -> bool {
    use Prefix::{Disk, UNC, VerbatimDisk, VerbatimUNC};
    match (from, to) {
        (Some(Disk(from) | VerbatimDisk(from)), Some(Disk(to) | VerbatimDisk(to))) => {
            from.eq_ignore_ascii_case(&to)
        }
        (
            Some(UNC(from_server, from_share) | VerbatimUNC(from_server, from_share)),
            Some(UNC(to_server, to_share) | VerbatimUNC(to_server, to_share)),
        ) => same_name(from_server, to_server) && same_name(from_share, to_share),
        (from, to) => from == to,
    }
}

fn same_name(from: &OsStr, to: &OsStr) -> bool {
    from == to
        || cfg!(windows)
            && matches!(
                (from.to_str(), to.to_str()),
                (Some(from), Some(to)) if from.to_lowercase() == to.to_lowercase()
            )
}

fn is_drive(name: &str) -> bool {
    matches!(name.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

/// A server's name as a URL's host. Any other character would need punycode, or end the host.
fn file_host(server: &str) -> io::Result<String> {
    let valid = !server.starts_with('.')
        && server
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'$'));
    if valid {
        Ok(server.to_ascii_lowercase())
    } else {
        Err(invalid("invalid server name in a file URL"))
    }
}

/// Encodes what Node's `pathToFileURL` does.
fn percent_encode(name: &str, url: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!$&'()*+,-.:;=@_".contains(&byte) {
            url.push(byte.into());
        } else {
            url.push('%');
            url.push(HEX[usize::from(byte >> 4)].into());
            url.push(HEX[usize::from(byte & 15)].into());
        }
    }
}

fn percent_decode(path: &str) -> io::Result<String> {
    let malformed = || invalid("malformed percent-encoding in a file URL");
    let digit = |byte: Option<u8>| {
        byte.and_then(|byte| char::from(byte).to_digit(16))
            .ok_or_else(malformed)
    };
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'%' => (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8,
            byte => byte,
        });
    }
    String::from_utf8(decoded).map_err(|_| malformed())
}

// The expected values are those of Node, which Effect's `NodePath` layers call.
#[cfg(test)]
mod tests {
    use super::*;

    /// Compared as text: two `Path`s are equal with and without a trailing separator.
    fn text(path: PathBuf) -> String {
        path.into_os_string().into_string().expect("Unicode")
    }

    fn assert_invalid(url: &str) {
        let error = from_file_url(url).expect_err(url);
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{url}");
    }

    #[test]
    fn resolves_from_the_current_directory() -> io::Result<()> {
        let current = std::env::current_dir()?;
        assert_eq!(resolve("")?, current);
        assert_eq!(resolve("a/../b/.")?, current.join("b"));
        assert_eq!(text(resolve("b/")?), text(current.join("b")));
        assert_eq!(
            text(relative("a/b", "a/c/d")?),
            text(Path::new("..").join("c").join("d"))
        );
        assert_eq!(text(relative("a", "a/")?), "");
        Ok(())
    }

    #[test]
    fn stays_within_a_root() -> io::Result<()> {
        let root = resolve("root")?;
        for (path, expected) in [
            ("a/b.txt", "a/b.txt"),
            ("a/../b", "b"),
            ("", ""),
            (".", ""),
            ("a/..", ""),
            ("..a", "..a"),
        ] {
            let expected = resolve(root.join(expected))?;
            assert_eq!(resolve_within("root", path)?, Some(expected), "{path}");
        }
        for path in ["..", "../", "../root-b", "a/../../x", "/", "/a", "//a/b"] {
            assert_eq!(resolve_within("root", path)?, None, "{path}");
        }
        // Out and back in.
        assert_eq!(resolve_within("root", "../root/a")?, Some(root.join("a")));
        #[cfg(windows)]
        for path in [
            "C:",
            "C:a",
            "C:\\a",
            "\\a",
            "..\\a",
            "a\\..\\..\\b",
            r"\\?\C:\a",
            r"\\.\NUL",
        ] {
            assert_eq!(resolve_within("root", path)?, None, "{path}");
        }
        Ok(())
    }

    #[test]
    fn a_relative_path_keeps_its_trailing_slash_in_a_url() -> io::Result<()> {
        let url = to_file_url("./repro-migrations/")?;
        assert!(url.ends_with("/repro-migrations/"), "{url}");
        assert_eq!(from_file_url(&url)?, resolve("repro-migrations")?);
        let url = to_file_url("repro-migrations/1_init.ts")?;
        assert!(url.ends_with("/repro-migrations/1_init.ts"), "{url}");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn normalizes_as_node_does() {
        for (path, normal) in [
            ("", "."),
            (".", "."),
            ("./", "./"),
            ("a/..", "."),
            ("a/../", "./"),
            ("a/../..", ".."),
            ("/a/../..", "/"),
            ("//a//b/", "/a/b/"),
            ("/..", "/"),
            ("../a/../../b", "../../b"),
            ("./a/./b", "a/b"),
            ("a\\..\\b", "a\\..\\b"),
        ] {
            assert_eq!(text(normalize(path)), normal, "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn relates_absolute_paths() -> io::Result<()> {
        for (from, to, path) in [
            ("/var/lib", "/var", ".."),
            ("/var/lib", "/bin", "../../bin"),
            ("/var/lib", "/var/lib", ""),
            ("/var/", "/var/lib", "lib"),
            ("/", "/var/lib", "var/lib"),
            ("/foo/bar/baz-quux", "/foo/bar/baz", "../baz"),
            ("/baz", "/BAZ", "../BAZ"),
            ("/a/b", "/", "../.."),
        ] {
            assert_eq!(text(relative(from, to)?), path, "{from} to {to}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn converts_file_urls() -> io::Result<()> {
        for (path, url) in [
            ("/tmp/a b", "file:///tmp/a%20b"),
            ("/tmp/", "file:///tmp/"),
            ("/", "file:///"),
            ("/a\\b", "file:///a%5Cb"),
            ("/é%?#~", "file:///%C3%A9%25%3F%23%7E"),
        ] {
            assert_eq!(to_file_url(path)?, url);
            assert_eq!(text(from_file_url(url)?), path);
        }
        for (url, path) in [
            ("file:/tmp/x", "/tmp/x"),
            ("FILE://localhost/tmp/x?q#h", "/tmp/x"),
            ("file:///a/%2e%2E/b", "/b"),
            ("file://", "/"),
        ] {
            assert_eq!(text(from_file_url(url)?), path, "{url}");
        }
        for url in [
            "http://x/a",
            "/a",
            "file://srv/a",
            "file:///a%2Fb",
            "file:///%",
            "file:///%FF",
        ] {
            assert_invalid(url);
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn normalizes_as_node_does() {
        for (path, normal) in [
            ("", "."),
            ("./", r".\"),
            ("a/..", "."),
            ("a/../..", ".."),
            (r"a\.\b\", r"a\b\"),
            ("C:", "C:."),
            (r"C:\", r"C:\"),
            (r"C:a\..\..\x", r"C:..\x"),
            ("C:/a/../../b", r"C:\b"),
            ("c:/a//b/", r"c:\a\b\"),
            (r"\a\..\..\b", r"\b"),
            ("//server/share/a/../../b", r"\\server\share\b"),
            ("//server/share", r"\\server\share\"),
            ("//./pipe/a/../b", r"\\.\pipe\b"),
            (r"\\.\COM1", r"\\.\COM1"),
            (r"\\?\UNC\srv\share", r"\\?\UNC\srv\share"),
            (r"\\?\Volume{1}", r"\\?\Volume{1}"),
            (r"\\?\C:\a\..\b", r"\\?\C:\b"),
            (r"\\?\C:\a\.\b\", r"\\?\C:\a\b\"),
            // Node takes `\\?\UNC` for a whole share, and its `..` would leave this one.
            (r"\\?\UNC\s\h\a\..\..\b", r"\\?\UNC\s\h\b"),
            (r"a\..\C:\x", r".\C:\x"),
            ("./C:x", r".\C:x"),
            ("../a/../../b", r"..\..\b"),
        ] {
            assert_eq!(text(normalize(path)), normal, "{path}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolves_against_a_drive() -> io::Result<()> {
        let current = std::env::current_dir()?;
        let drive = &text(current.clone())[..2];
        assert_eq!(resolve(format!("{drive}a"))?, current.join("a"));
        assert_eq!(text(resolve(r"\a\b\")?), format!(r"{drive}\a\b"));
        assert_eq!(text(resolve("c:/a/..")?), r"c:\");
        assert_eq!(resolve(format!("{drive}a:b"))?, resolve("./a:b")?);
        assert_eq!(resolve(format!(r"{drive}D:\x"))?, resolve(r".\D:\x")?);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn relates_absolute_paths() -> io::Result<()> {
        for (from, to, path) in [
            (r"c:/blah\blah", "d:/games", r"d:\games"),
            ("c:/aaaa/bbbb", "c:/aaaa", ".."),
            ("c:/aaaa/bbbb", "c:/cccc", r"..\..\cccc"),
            ("c:/aaaa/bbbb", "c:/aaaa/bbbb", ""),
            ("c:/", r"c:\aaaa\bbbb", r"aaaa\bbbb"),
            ("c:/AaAa/bbbb", "C:/aaaa/cccc", r"..\cccc"),
            (r"\\foo\bar", r"\\foo\bar\baz", "baz"),
            (r"\\foo\bar\baz", r"\\foo\bar", ".."),
            (r"C:\baz", r"\\foo\bar\baz", r"\\foo\bar\baz"),
            (r"C:\a\b", r"C:\", r"..\.."),
            // Node answers `..\baz`, which leads nowhere, and `C:\a\b`.
            (r"\\foo\baz-quux", r"\\foo\baz", r"\\foo\baz\"),
            (r"\\?\C:\a", r"C:\a\b", "b"),
        ] {
            assert_eq!(text(relative(from, to)?), path, "{from} to {to}");
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn converts_file_urls() -> io::Result<()> {
        for (path, url) in [
            (r"C:\Users\me\file.txt", "file:///C:/Users/me/file.txt"),
            (r"C:\a b\", "file:///C:/a%20b/"),
            (r"C:\", "file:///C:/"),
            (r"C:\é%#~", "file:///C:/%C3%A9%25%23%7E"),
            (r"\\srv\share\a b", "file://srv/share/a%20b"),
            (r"\\wsl$\Ubuntu\home", "file://wsl$/Ubuntu/home"),
        ] {
            assert_eq!(to_file_url(path)?, url);
            assert_eq!(text(from_file_url(url)?), path);
        }
        assert_eq!(to_file_url(r"\\?\C:\a")?, "file:///C:/a");
        assert_eq!(to_file_url(r"\\?\UNC\SRV\share\x")?, "file://srv/share/x");
        assert_eq!(to_file_url(r"\\srv\share")?, "file://srv/share");
        assert!(to_file_url(r"\\.\pipe\x").is_err());
        for (url, path) in [
            ("file://C:/x", r"C:\x"),
            ("FILE:/C:/x?q#h", r"C:\x"),
            ("file://localhost/C:/x", r"C:\x"),
            ("file:///C:/a/%2e%2E/b", r"C:\b"),
            // Node answers `C:`, the current directory of the drive.
            ("file:///C:", r"C:\"),
        ] {
            assert_eq!(text(from_file_url(url)?), path, "{url}");
        }
        for url in [
            "http://x/C:/a",
            "C:/a",
            "file:///tmp/x",
            "file:///",
            "file://srv",
            "file://///srv/share/x",
            r"file:///\\srv\share\x",
            "file://///%3F/C:/x",
            "file:///C:/a%2Fb",
            "file:///C:/a%5cb",
            "file:///C:/%",
            "file:///C:/%FF",
            "file://a%20b/x/y",
        ] {
            assert_invalid(url);
        }
        Ok(())
    }
}
