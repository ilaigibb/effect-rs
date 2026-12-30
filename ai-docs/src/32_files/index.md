## Files and platform errors

`rsfx::file_system` is Effect's `FileSystem` as `NodeFileSystem` behaves, for
code that wants its errors: every call fails with a `PlatformError` that names
the operation, the path and a reason (`NotFound`, `PermissionDenied`, `Busy`)
that is the same on every OS. They are free functions, like `tokio::fs`. Where
Effect takes an options object, the plain name uses its defaults and the `_with`
one takes the options:

```rust
use rsfx::SystemErrorTag;
use rsfx::file_system::{self as fs, RemoveOptions};

fs::write_file_string("settings.json", "{}").await?;
fs::remove_with("cache", RemoveOptions { recursive: true, force: true }).await?;

match fs::read_file_string("settings.json").await {
    Err(error) if error.tag() == Some(SystemErrorTag::NotFound) => defaults(),
    text => parse(&text?),
}
```

- `make_temp_directory_scoped` and `make_temp_file_scoped` remove what they made
  when the `Scope` closes. An open `File` closes when dropped.
- `stream` reads a file in chunks. To write one, `open_with` it and `write_all`.
- `glob("src/**/*.rs")` answers the paths that match, relative to the current
  folder, or to the `root` of `glob_with`. It takes a list of patterns too, where
  one after `!` excludes, or a `PathFilter`: `gitignore(&text)` or
  `PathFilter::select(["**"])?.restrict(gitignore(&text))`. A folder nothing can
  match is never read, and a pattern that is wrong is a `BadArgument`.
- `watch("logs").await?`, behind the feature `watch`, is a stream of what is
  created, updated and removed in a folder, from the moment it returns until it
  is dropped. `watch_with` watches the folders below it too. One change can be
  several events, so wait for them to settle before slow work. `Rescan` means
  some were lost: read the folder again.
- Code of your own that asks the OS for something gets the same errors with
  `PlatformError::from_io("Module", "method", error).with_path(path)`.
- `PlatformError` stays inside Rust. Give an RPC its contract's error.
