## Child processes

`rsfx::process`, behind the `process` feature, is `effect/process`. A `Command`
describes a program or a pipeline, and a `ChildProcessSpawner` runs it: take an
`Arc<dyn ChildProcessSpawner>`, give it `TokioChildProcessSpawner`, and in a
test give it your own. `lines`, `string` and `exit_code` run a command to its
end. `spawn` answers a handle, and closing its `Scope` kills the process with
everything it started, unless it is `detached(true)` or was `unref`ed. Dropping
the handle does not. Where Effect has a `Stream` or a `Sink`, the handle has an
`AsyncRead` or an `AsyncWrite`. As in Effect, `env` replaces the inherited
environment unless `extend_env(true)`. `process::command_line` is `CommandLine`:
`quote`, `join`, `display` and `parse`.
