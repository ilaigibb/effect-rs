import { mergeConfig } from "vite-plus";
import base from "../vite.config.ts";

// The crates TypeScript imports here become packages before any test loads them.
export default mergeConfig(base, { test: { globalSetup: ["./import/generate.ts"] } });
