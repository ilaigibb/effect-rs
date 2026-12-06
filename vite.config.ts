import "vite-plus/test/config";
import { defineConfig } from "vite-plus";

// `.repos/` is other projects' source. No tool of ours touches it.
const IGNORED = [".repos/**", ".test-repos/**", "target/**", "node_modules/**"];

export default defineConfig({
  test: { exclude: IGNORED.map((pattern) => `**/${pattern}`) },
  fmt: { ignorePatterns: IGNORED },
  lint: { ignorePatterns: IGNORED },
});
