import "vite-plus/test/config";
import { defaultServerConditions, defineConfig } from "vite-plus";

// `.repos/` and `.test-repos/` are other projects' source. No tool of ours touches them.
const IGNORED = [".repos/**", ".test-repos/**", ".data/**", "target/**", "node_modules/**"];

export default defineConfig({
  // Vite, not Node, loads the `@rsfx` npm packages here, so tests run their source and never a
  // stale build.
  ssr: {
    noExternal: [/^@rsfx\//],
    resolve: { conditions: ["rsfx-source", ...defaultServerConditions] },
  },
  test: { exclude: IGNORED.map((pattern) => `**/${pattern}`) },
  // `node scripts/ai-docgen.ts` writes every `LLMS.md`, and `--check` holds them to its output.
  // `rsfx::testing::typescript` writes these, and its test compares them byte for byte.
  fmt: {
    ignorePatterns: [
      ...IGNORED,
      "**/LLMS.md",
      "ai-docs/src/11_schema/fixtures/presence.ts",
      "conformance/import/contracts/src/presence.ts",
    ],
  },
  lint: { ignorePatterns: IGNORED },
});
