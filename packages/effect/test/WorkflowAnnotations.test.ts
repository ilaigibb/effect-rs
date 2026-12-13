import { readFileSync } from "node:fs";
import { join } from "node:path";
import { expect, it } from "vite-plus/test";
import { WorkflowAnnotations } from "../src/index.ts";

it("SuspendOnCompensationFailure has the key the Rust engine reads, and is off by default", () => {
  const rust = readFileSync(join(import.meta.dirname, "../core/src/workflow/workflow.rs"), "utf8");
  expect(rust).toContain(
    `SUSPEND_ON_COMPENSATION_FAILURE: &str = "${WorkflowAnnotations.SuspendOnCompensationFailure.key}"`,
  );
  expect(WorkflowAnnotations.SuspendOnCompensationFailure.defaultValue()).toBe(false);
});
