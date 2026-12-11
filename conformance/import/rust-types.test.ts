// TypeScript imports Rust types: `crates/presence` keeps types with `#[derive(Schema)]`, its test
// writes their Effect schemas to `contracts/src/presence.ts`, and the contracts import that file
// like any other. Real Effect must find each the schema a TypeScript user would write, and the
// crate's tests fail while the committed file is stale.

import { spawnSync } from "node:child_process";
import { toExport } from "@rsfx/codegen";
import { Schema } from "effect";
import { describe, expect, it } from "vite-plus/test";
import { canonical, firstDifference } from "../../packages/codegen/eval/values.ts";
import * as Presence from "./contracts/src/presence.ts";

const UserId = Schema.String.check(Schema.isPattern(/^[0-9A-Za-z]{8}$/));
const UserStatus = Schema.Struct({
  user_id: UserId,
  profile_name: Schema.NullOr(Schema.String),
  last_update: Schema.DateTimeUtc,
});

/** What a TypeScript user writes for each Rust type. */
const expected: Record<keyof typeof Presence, Schema.Top> = {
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
};

describe("TypeScript imports Rust types", () => {
  it.each(Object.keys(expected) as Array<keyof typeof Presence>)(
    "%s is the schema a TypeScript user would write",
    (name) => {
      const written = toExport([{ name, schema: expected[name] }]);
      const imported = toExport([{ name, schema: Presence[name] }]);
      expect(
        firstDifference(
          canonical(written.representations[0], written.references),
          canonical(imported.representations[0], imported.references),
        ),
      ).toBeUndefined();
    },
  );

  // crates/owner also has two types named `Id`, and a contract that holds one gets that one back.
  it("the committed files are current, and `import!` brings them back to Rust", () => {
    const test = spawnSync("cargo", ["test", "-p", "presence", "-p", "owner"], {
      cwd: import.meta.dirname,
      env: { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" },
      encoding: "utf8",
    });
    expect(test.status, test.stdout + test.stderr).toBe(0);
  }, 900_000);
});
