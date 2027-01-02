#!/usr/bin/env node
// Builds and runs a new app on the packed crates and npm packages, as someone who installs rsfx
// gets them. A file missing from a package shows only here: every other check runs on the checkout.
//
//   cargo package --workspace && node scripts/try-packages.ts

import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const shell = process.platform === "win32";
const run = (command: string, args: ReadonlyArray<string>, cwd: string) =>
  execFileSync(command, args, { cwd, shell, stdio: "inherit" });
const slashes = (path: string) => path.replaceAll("\\", "/");

const { version } = JSON.parse(readFileSync(join(root, "packages/codegen/package.json"), "utf8"));
const packed = join(root, "target/package");
const crates = readdirSync(packed, { withFileTypes: true })
  .filter((entry) => entry.isDirectory() && entry.name.endsWith(`-${version}`))
  .map((entry) => entry.name);
if (!crates.includes(`rs-effx-${version}`))
  throw new Error(`no packed crates in ${packed}. Fix: cargo package --workspace`);

const app = mkdtempSync(join(tmpdir(), "rsfx-app-"));
const tarballs = join(app, "packed");
mkdirSync(join(app, "src"), { recursive: true });
mkdirSync(tarballs);
for (const name of ["codegen", "vitest", "effect", "platform/tauri"])
  run("pnpm", ["pack", "--pack-destination", tarballs], join(root, "packages", name));
const tarball = (name: string) => `file:packed/rsfx-${name}-${version}.tgz`;

const files = {
  "package.json": JSON.stringify({
    name: "rsfx-app",
    exports: { ".": "./contract.ts" },
    private: true,
    type: "module",
    dependencies: {
      "@rsfx/codegen": tarball("codegen"),
      "@rsfx/effect": tarball("effect"),
      "@rsfx/platform-tauri": tarball("platform-tauri"),
      "@rsfx/vitest": tarball("vitest"),
      effect: "~4.2.2",
    },
  }),
  "pnpm-workspace.yaml": "allowBuilds:\n  esbuild: true\n",
  "contract.ts": `import { Schema } from "effect";
export const Todo = Schema.Struct({ id: Schema.String, title: Schema.String });
`,
  // Node loads these from `node_modules`, where it does not strip types.
  "packages.ts": `import "@rsfx/effect";
import "@rsfx/platform-tauri/vite";
`,
  "Cargo.toml": `[package]
name = "rsfx-app"
version = "0.0.0"
edition = "2024"

[dependencies]
rs-effx = { version = "${version}", features = ["workflow", "websocket", "http-api", "process", "watch"] }

[patch.crates-io]
${crates
  .map((crate) => {
    const name = crate.slice(0, -version.length - 1);
    return `${name} = { path = ${JSON.stringify(slashes(join(packed, crate)))} }`;
  })
  .join("\n")}
`,
  "src/main.rs": `rsfx::import!({ Todo } from "./contract.ts");

fn main() {
    let todo = Todo { id: "1".into(), title: "Ship rsfx".into() };
    println!("{}", rsfx::schema::encode(&todo).unwrap());
}
`,
};
for (const [path, text] of Object.entries(files)) writeFileSync(join(app, path), text);

run("pnpm", ["install"], app);
run("node", ["packages.ts"], app);
run("cargo", ["run"], app);
rmSync(app, { recursive: true, force: true });
console.log(`try-packages: a new app runs on ${crates.join(", ")} and the npm packages`);
