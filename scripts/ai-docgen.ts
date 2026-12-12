// Writes LLMS.md from ai-docs/src, as Effect's `@effect/ai-docgen` does, for `.rs` examples too.
// `--check` writes nothing and fails if a file is out of date. See ai-docs/README.md.
//
//   node scripts/ai-docgen.ts [--check]

import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, extname, join, relative, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const source = join(root, "ai-docs", "src");
const guideFileName = "LLMS.md";
const check = process.argv.includes("--check");

// Each `.rs` example is an `[[example]]`, a test or the library of one of these crates, so
// `cargo check --all-targets` compiles it. The Tauri guide's examples build in the Tauri
// workspace, which has Tauri.
const exampleManifests = [
  "ai-docs/Cargo.toml",
  "ai-docs/src/11_schema/fixtures/presence/Cargo.toml",
  "packages/platform/tauri/sample/src-tauri/Cargo.toml",
];

const examplePattern = /\.(tsx?|rs)$/;
const fence = { ".ts": "ts", ".tsx": "tsx", ".rs": "rust" } as Record<string, string>;

interface Guide {
  readonly title: string;
  readonly description: string;
}

interface RenderOptions {
  // Links are written relative to this directory.
  readonly linkBase: string;
  // The heading prefix for inlined examples.
  readonly heading: string;
}

// Every file the run would write, by path.
const outputs = new Map<string, string>();

const normalizeNewlines = (text: string) => text.replaceAll("\r\n", "\n");
const posix = (path: string) => path.replaceAll("\\", "/");

// A directory's `index.md`. Frontmatter with a title and a description marks it as a guide.
function readIndex(directory: string): { guide: Guide | undefined; body: string } {
  const path = join(directory, "index.md");
  const content = existsSync(path) ? normalizeNewlines(readFileSync(path, "utf8")) : "";
  const match = /^---\n([\s\S]*?)\n---(?:\n|$)/.exec(content);
  if (match === null) return { guide: undefined, body: content.trim() };
  const fields = new Map<string, string>();
  for (const line of match[1].split("\n")) {
    const field = /^(\w+):\s*"(.*)"\s*$/.exec(line);
    if (field) fields.set(field[1], field[2].replaceAll('\\"', '"'));
  }
  const title = fields.get("title");
  const description = fields.get("description");
  if (!title || !description) {
    throw new Error(
      `${posix(relative(root, path))}: frontmatter needs a quoted title and description`,
    );
  }
  return { guide: { title, description }, body: content.slice(match[0].length).trim() };
}

function linkItem(title: string, path: string, description: string | undefined): string {
  const link = `- **[${title}](./${posix(path)})**`;
  if (!description) return link;
  if (!description.includes("\n")) return `${link}: ${description}`;
  const indented = description
    .split("\n")
    .map((line) => `  ${line}`)
    .join("\n");
  return `${link}:\n${indented}`;
}

function directoryToMarkdown(directory: string, options: RenderOptions): string {
  const indexMd = readIndex(directory).body;
  const files = readdirSync(directory).sort();
  const hasInlineFiles = files.some((file) => file.startsWith("0") && examplePattern.test(file));

  const parts = files.map((file): string | null => {
    const path = join(directory, file);
    if (statSync(path).isDirectory()) {
      if (file === "fixtures") return null;
      // A guide is written to its own file and linked from here.
      const { guide } = readIndex(path);
      if (guide) {
        const markdown = directoryToMarkdown(path, { linkBase: path, heading: "##" });
        const guidePath = join(path, guideFileName);
        outputs.set(guidePath, `# ${guide.title}\n\n${markdown}\n`);
        return linkItem(guide.title, relative(options.linkBase, guidePath), guide.description);
      }
      return `${directoryToMarkdown(path, options)}\n`;
    }
    if (!examplePattern.test(file)) return null;

    const example = exampleMetadata(path);
    if (example.name.startsWith("0")) {
      const description = example.description ? `\n\n${example.description}` : "";
      return `${options.heading} ${example.title}${description}\n\n\`\`\`${fence[extname(file)]}\n${example.content}\n\`\`\`\n`;
    }
    const item = linkItem(example.title, relative(options.linkBase, path), example.description);
    return hasInlineFiles && example.name.startsWith("10")
      ? `${options.heading} More examples\n\n${item}`
      : item;
  });

  const body = parts
    .filter((part): part is string => part !== null && part.trim() !== "")
    .join("\n")
    .trim();
  return indexMd ? `${indexMd}\n\n${body}`.trim() : body;
}

// The title and description from the example's leading doc comment: a JSDoc block in TypeScript,
// `//!` lines in Rust. Both take `@title`.
function exampleMetadata(path: string) {
  let content = normalizeNewlines(readFileSync(path, "utf8"));
  const name = basename(path, extname(path));
  let title = name.replace(/^\d+/, "").replaceAll(/[-_]/g, " ").trim();
  title = title.charAt(0).toUpperCase() + title.slice(1);
  let description = "";

  const rust = path.endsWith(".rs");
  const start = rust ? content.indexOf("//!") : content.indexOf("/**");
  if (start !== -1) {
    const lines = content.slice(start).split("\n");
    let end = lines.length;
    for (let i = rust ? 0 : 1; i < lines.length; i++) {
      const line = lines[i];
      if (rust ? !line.startsWith("//!") : !line.startsWith(" *")) {
        end = i;
        break;
      }
      if (!rust && line.endsWith(" */")) {
        end = i + 1;
        break;
      }
      const text = line.replace(rust ? /^\/\/!\s?/ : /^ \*\s?/, "");
      if (text.startsWith("@title")) title = text.replace("@title", "").trim();
      else description += `${text}\n`;
    }
    content = lines.slice(end).join("\n").trim();
  }
  return { name, title, description: description.trim() || undefined, content } as const;
}

// Every `.rs` example outside a fixtures folder must be a cargo example, or nothing compiles it.
function unregisteredRustExamples(): string[] {
  const registered = new Set<string>();
  for (const manifest of exampleManifests) {
    const text = readFileSync(join(root, manifest), "utf8");
    for (const match of text.matchAll(/^\s*path\s*=\s*"([^"]+\.rs)"/gm)) {
      registered.add(resolve(root, dirname(manifest), match[1]));
    }
  }
  const missing: string[] = [];
  const walk = (directory: string) => {
    for (const file of readdirSync(directory)) {
      const path = join(directory, file);
      if (statSync(path).isDirectory()) {
        if (file !== "fixtures") walk(path);
      } else if (file.endsWith(".rs") && !registered.has(path)) {
        missing.push(posix(relative(root, path)));
      }
    }
  };
  walk(source);
  return missing;
}

const missing = unregisteredRustExamples();
if (missing.length > 0) {
  console.error(`Not an [[example]] of ${exampleManifests.join(" or ")}, so nothing compiles it:`);
  for (const path of missing) console.error(`  ${path}`);
  process.exit(1);
}

const rootOutput = join(root, "LLMS.md");
outputs.set(rootOutput, `${directoryToMarkdown(source, { linkBase: root, heading: "###" })}\n`);

const stale = [...outputs].filter(
  ([path, text]) => !existsSync(path) || readFileSync(path, "utf8") !== text,
);
if (check) {
  if (stale.length > 0) {
    console.error("Out of date. Run `node scripts/ai-docgen.ts`:");
    for (const [path] of stale) console.error(`  ${posix(relative(root, path))}`);
    process.exit(1);
  }
} else {
  for (const [path, text] of stale) writeFileSync(path, text);
  console.log(`ai-docgen: ${stale.length} of ${outputs.size} files updated`);
}
