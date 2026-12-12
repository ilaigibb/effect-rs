# rsfx docs

## Using rsfx

- [LLMS.md](../LLMS.md): installing rsfx and writing code with it, by example. It is generated from [`ai-docs/`](../ai-docs/README.md).

## Working on rsfx

Start with the [development runbook](./operations/00_development.md) and [AGENTS.md](../AGENTS.md).

Internal docs keep architectural decisions, constraints that span components, and traps the source alone does not explain. Most code changes need no internal docs update; follow the [documentation rules](../AGENTS.md#documentation) before adding one.

### Internals

- [Roadmap](./internals/roadmap.md)
- [Schema](./internals/schema.md)
- [Importing TypeScript contracts](./internals/import.md)
- [`rsfx::sql`](./internals/sql.md)
- [`rsfx::workflow`](./internals/workflow.md)
- [Tauri](./internals/platform-tauri.md)

### Operations

- [00 · Development](./operations/00_development.md)
- [01 · Release](./operations/01_release.md)
