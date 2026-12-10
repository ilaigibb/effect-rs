// TypeScript contracts cross to Rust: the eval pipeline run on test/fixtures/contracts.ts, where
// every schema form we support must generate, compile, round-trip Effect's values unchanged, reject
// what Effect rejects, and describe itself back as the same document.

import { join } from "node:path";
import { beforeAll, describe, expect, it } from "vite-plus/test";
import { evalRepo, type RepoReport } from "../eval/run.ts";

// Rust's Option<T> sends a key Effect wrote as `undefined` back as missing (a known, chosen gap).
const KNOWN = new Set(["optional key: undefined comes back missing"]);

let report: RepoReport;

beforeAll(async () => {
  report = await evalRepo(join(import.meta.dirname, "fixtures"));
}, 900_000);

describe("TypeScript contracts in Rust", () => {
  it("loads the contracts module", () => {
    expect(report.loaded).toBe(report.files);
    expect(report.results.length).toBeGreaterThan(15);
  });

  it("every schema survives the trip", () => {
    const failures = report.results
      .filter((result) => result.failure && !KNOWN.has(result.failure.category))
      .map((result) => `${result.name}: ${result.failure!.category}: ${result.failure!.detail}`);
    expect(failures).toEqual([]);
  });

  it("every generated Rust type describes the original document", () => {
    const differences = report.results
      .filter(
        (result) =>
          !result.document?.equivalent ||
          !result.document.effectReads ||
          !result.document.typescript,
      )
      .map((result) => `${result.name}: ${result.document?.difference ?? "no document"}`);
    expect(differences).toEqual([]);
  });
});
