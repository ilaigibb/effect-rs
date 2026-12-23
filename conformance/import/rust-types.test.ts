// TypeScript imports a Rust crate as a package: `crates/presence` keeps types with
// `#[derive(Schema)]`, `rsfx-codegen rust` (this folder's `generate.ts`) writes the crate as the
// package `presence`, and TypeScript imports it like any other. Real Effect must find each the
// schema a TypeScript user would write, and tsc the crate's real types.

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { generate, toExport } from "@rsfx/codegen";
import { Schema } from "effect";
import Presence from "presence";
import * as All from "presence";
import * as Status from "presence/status";
import { describe, expect, it, vi } from "vite-plus/test";
import { canonical, firstDifference } from "../../packages/codegen/eval/values.ts";
import * as Contracts from "./contracts/src/presence.ts";

const workspace = import.meta.dirname;

const UserId = Schema.String.check(Schema.isPattern(/^[0-9A-Za-z]{8}$/));
const UserStatus = Schema.Struct({
  user_id: UserId,
  profile_name: Schema.NullOr(Schema.String),
  last_update: Schema.DateTimeUtc,
});

/** What a TypeScript user writes for each Rust type. */
const expected = {
  UserId,
  UserStatus,
  ServerMessage: Schema.Union([
    Schema.Struct({ type: Schema.Literal("status_update"), status: UserStatus }),
    Schema.Struct({ type: Schema.Literal("user_offline"), id: UserId }),
    Schema.Struct({
      type: Schema.Literal("notice"),
      text: Schema.String.check(Schema.isMaxLength(280)),
      expiresInSeconds: Schema.optionalKey(
        Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 4294967295 })),
      ),
    }),
  ]),
} satisfies Record<string, Schema.Top>;

function cargo(args: ReadonlyArray<string>) {
  return spawnSync("cargo", args, {
    cwd: workspace,
    env: { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" },
    encoding: "utf8",
  });
}

describe("TypeScript imports a Rust crate", () => {
  it.each(Object.keys(expected) as Array<keyof typeof expected>)(
    "%s is the schema a TypeScript user would write",
    (name) => {
      const written = toExport([{ name, schema: expected[name] }]);
      const imported = toExport([{ name, schema: All[name] }]);
      expect(
        firstDifference(
          canonical(written.representations[0], written.references),
          canonical(imported.representations[0], imported.references),
        ),
      ).toBeUndefined();
    },
  );

  it("is one set of schemas however it is imported", () => {
    expect(Presence.UserStatus).toBe(All.UserStatus);
    expect(Status.UserStatus).toBe(All.UserStatus);
    expect(Contracts.ServerMessage).toBe(All.ServerMessage);
    expect(Object.keys(Status).sort()).toEqual(["UserId", "UserStatus", "default"]);
  });

  it("type-checks with the crate's own types", () => {
    const tsc = spawnSync(
      process.execPath,
      [join(workspace, "../node_modules/typescript/bin/tsc"), "-p", workspace],
      { encoding: "utf8" },
    );
    expect(tsc.status, tsc.stdout + tsc.stderr).toBe(0);
  }, 120_000);

  // crates/owner also has two types named `Id`, and a contract that holds one gets that one back.
  it("comes back to Rust through `import!` with the same rules", () => {
    const test = cargo(["test", "-p", "presence", "-p", "owner"]);
    expect(test.status, test.stdout + test.stderr).toBe(0);
  }, 900_000);
});

describe("a crate's package follows its source", () => {
  it("regenerates when the Rust changes, and fails loudly when it cannot", async () => {
    // No `-`, so the package name is the crate name.
    const name = `edited_${Date.now()}`;
    const crate = join(workspace, "crates", name);
    const project = join(crate, "ts");
    const outside = join(workspace, "crates", `${name}_extra.rs`);
    const lock = readFileSync(join(workspace, "Cargo.lock"), "utf8");
    const write = (body: string) => writeFileSync(join(crate, "src", "lib.rs"), body);
    const schemas = () => readFileSync(join(project, ".rsfx", name, "schemas.ts"), "utf8");
    mkdirSync(join(crate, "src"), { recursive: true });
    mkdirSync(project, { recursive: true });
    writeFileSync(
      join(crate, "Cargo.toml"),
      `[package]\nname = "${name}"\nversion = "0.1.0"\nedition.workspace = true\npublish.workspace = true\n\n[dependencies]\nrsfx.workspace = true\nserde.workspace = true\n`,
    );
    writeFileSync(join(project, "index.ts"), `export { Note } from "${name}";\n`);
    const note = (fields: string) =>
      `use rsfx::schema::Schema;\nuse serde::{Deserialize, Serialize};\n\n#[derive(Schema, Serialize, Deserialize)]\npub struct Note {\n${fields}}\n`;
    try {
      write(note("    pub text: String,\n"));
      expect(await generate(project)).toEqual([name]);
      expect(schemas()).not.toContain("pinned");

      write(note("    pub text: String,\n    pub pinned: bool,\n"));
      await generate(project);
      expect(schemas()).toContain('"pinned": Schema.Boolean');

      // A new checkout of the same sources has no target folder, and reuses the build above. A CI
      // machine has none of cargo's downloads either, so resolving the workspace there would fail.
      const cache = join(workspace, "target", "rsfx-typescript", name);
      rmSync(cache, { recursive: true, force: true });
      const home = mkdtempSync(join(tmpdir(), "rsfx-cargo-home-"));
      vi.stubEnv("CARGO_HOME", home);
      vi.stubEnv("CARGO_NET_OFFLINE", "true");
      await generate(project);
      vi.unstubAllEnvs();
      rmSync(home, { recursive: true, force: true });
      expect(existsSync(join(cache, "Cargo.toml"))).toBe(false);
      expect(schemas()).toContain('"pinned": Schema.Boolean');

      // A manifest edit that leaves the lockfile as it is still resolves the workspace again.
      const manifest = readFileSync(join(crate, "Cargo.toml"), "utf8");
      writeFileSync(
        join(crate, "Cargo.toml"),
        `${manifest}\n[features]\ndefault = ["tags"]\ntags = []\n`,
      );
      write(note('    pub text: String,\n    #[cfg(feature = "tags")]\n    pub tags: bool,\n'));
      await generate(project);
      expect(schemas()).toContain('"tags": Schema.Boolean');

      // A module outside the crate's folder, through `#[path]`, is a source too. The second
      // generation records it, so the edit below is the only change the third one sees.
      const extra = (fields: string) =>
        writeFileSync(
          outside,
          `use rsfx::schema::Schema;\nuse serde::{Deserialize, Serialize};\n\n#[derive(Schema, Serialize, Deserialize)]\npub struct Extra {\n${fields}}\n`,
        );
      extra("    pub a: String,\n");
      write(
        `${note("    pub text: String,\n")}\n#[path = "../../${name}_extra.rs"]\npub mod extra;\n`,
      );
      await generate(project);
      await generate(project);
      expect(schemas()).not.toContain('"b"');
      extra("    pub a: String,\n    pub b: bool,\n");
      await generate(project);
      expect(schemas()).toContain('"b": Schema.Boolean');

      write(note("    pub text: Missing,\n"));
      await expect(generate(project)).rejects.toThrow(
        `cannot build the schemas of the crate \`${name}\``,
      );
    } finally {
      vi.unstubAllEnvs();
      rmSync(crate, { recursive: true, force: true });
      rmSync(outside, { force: true });
      rmSync(join(workspace, "target", "rsfx-typescript", name), { recursive: true, force: true });
      writeFileSync(join(workspace, "Cargo.lock"), lock);
    }
  }, 600_000);
});
