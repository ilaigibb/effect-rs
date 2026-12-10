# rsfx docs

## Using rsfx

- [LLMS.md](../LLMS.md): writing code with rsfx, by example
- [Install rsfx](./user/install.md)
- [Use rsfx from git](./user/from-git.md)
- [Test a Rust program from TypeScript](./user/testing.md)
- [Databases with `rsfx::sql`](./user/sql.md)
- [Build a Tauri app](./user/tauri.md)

## Working on rsfx

Start with the [development runbook](./operations/00_development.md) and [AGENTS.md](../AGENTS.md).

Internal docs keep architectural decisions, constraints that span components, and traps the source alone does not explain. Most code changes need no internal docs update; follow the [documentation rules](../AGENTS.md#documentation) before adding one.

### Internals

- [Roadmap](./internals/roadmap.md)
- [Schema](./internals/schema.md)
- [Importing TypeScript contracts](./internals/import.md)
- [`rsfx::sql`](./internals/sql.md)
- [Tauri](./internals/platform-tauri.md)

### Operations

- [00 · Development](./operations/00_development.md)
- [01 · Release](./operations/01_release.md)
