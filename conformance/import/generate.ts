// Writes the package of each crate this workspace's TypeScript imports, as `rsfx-codegen rust` does
// before tsc or a dev server runs.
import { generate } from "../../packages/codegen/src/rust.ts";

export default async function setup(): Promise<void> {
  await generate(import.meta.dirname);
}
