# AI docs

`LLMS.md` at the repo root is generated from `ai-docs/src`, the way Effect's is. It teaches an
agent to write code with rsfx, and is the only user documentation.

## Add content

1. Add or update markdown in `ai-docs/src/**/index.md` for section intro text.
2. Add examples as `.ts` or `.rs` files in the same folder.
3. Run `node scripts/ai-docgen.ts` to regenerate `LLMS.md`. CI runs it with `--check`.

## Source file conventions

- Numeric filename prefixes order everything. Examples starting with `0` are inlined in
  `LLMS.md`; the rest are linked, under "More examples" from `10_` on.
- A `.ts` example starts with a JSDoc block, and a `.rs` example with `//!` lines, holding
  `@title` and an optional description.
- `fixtures` directories are ignored by the generator.

## Examples are checked

- This folder is the `@acme/contracts` package the examples import (see `exports` in
  `package.json`), so a contract example is the contract Rust imports.
- `.ts` examples type-check with `pnpm --filter @acme/contracts check`.
- Each `.rs` example is an `[[example]]` (or `[[test]]`) of the `ai-docs` crate, so
  `cargo check --all-targets` compiles it. The generator fails on one that is not. The Tauri
  guide's Rust builds as an example of the sample app, in the Tauri workspace.

Write examples as real usage, in the service style, commented on the how and why. Cover only
what rsfx adds or where Rust differs, and link to the section of Effect's `LLMS.md` for the rest.

## Guides

A section that would add a lot to `LLMS.md` moves into its own guide: give its `index.md`
frontmatter with a quoted `title` and `description`. The generator writes the section to
`LLMS.md` in that folder and links it from the parent. Links inside a guide are relative to the
guide. Don't edit generated `LLMS.md` files; commit them with the sources.
