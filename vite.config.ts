import "vite-plus/test/config";
import { defineConfig } from "vite-plus";

// `.repos/` and `.test-repos/` are other projects' source. No tool of ours touches them.
const IGNORED = [".repos/**", ".test-repos/**", ".data/**", "target/**", "node_modules/**"];

export default defineConfig({
  test: { exclude: IGNORED.map((pattern) => `**/${pattern}`) },
  fmt: { ignorePatterns: IGNORED },
  lint: { ignorePatterns: IGNORED },
});
