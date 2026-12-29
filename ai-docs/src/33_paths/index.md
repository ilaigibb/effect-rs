## Paths, globs and ignore files

`rsfx::glob`, `rsfx::path_filter` and `rsfx::ignore_file` are Effect's `Glob`,
`PathFilter` and `IgnoreFile`, and match exactly as they do. Compile a
`Glob::new("src/**/*.ts")` once and ask `is_match` many times; build a
`PathFilter` from patterns with `select(["src/**", "!**/*.test.ts"])?` or from a
file with `gitignore`, and ask `excludes(path, is_directory)`. Patterns use `/`
on every OS. So do paths given as text, while a `&Path` is read as its OS writes
it, so pass Windows paths as a `&Path`. A `PathFilter` takes paths relative to
its root and panics on an absolute `&Path`: `strip_prefix` the root first.
`rsfx::path` holds only what `std::path`
lacks of Effect's `Path`: `normalize`, `relative`, `resolve`, `resolve_within`,
`from_file_url` and `to_file_url`.
