// JSON helpers for the eval: deterministic mutations and structural equality.

export type Json =
  | null
  | boolean
  | number
  | string
  | ReadonlyArray<Json>
  | { readonly [key: string]: Json };

/** A small deterministic PRNG (mulberry32), so every run mutates the same way. */
export function random(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

type Path = ReadonlyArray<string | number>;

function paths(value: Json, prefix: Path = [], out: Array<Path> = []): Array<Path> {
  out.push(prefix);
  if (Array.isArray(value)) value.forEach((item, index) => paths(item, [...prefix, index], out));
  else if (value !== null && typeof value === "object")
    for (const [key, item] of Object.entries(value)) paths(item, [...prefix, key], out);
  return out;
}

function update(value: Json, path: Path, replace: (old: Json) => Json | undefined): Json {
  if (path.length === 0) return replace(value) ?? null;
  const [head, ...rest] = path;
  if (Array.isArray(value)) {
    const copy = [...value];
    const next = update(copy[head as number]!, rest, replace);
    if (rest.length === 0 && replace(copy[head as number]!) === undefined)
      copy.splice(head as number, 1);
    else copy[head as number] = next;
    return copy;
  }
  const record = { ...(value as Record<string, Json>) };
  if (rest.length === 0 && replace(record[head as string]!) === undefined)
    delete record[head as string];
  else record[head as string] = update(record[head as string]!, rest, replace);
  return record;
}

const REPLACEMENTS: ReadonlyArray<Json | undefined> = [
  null,
  0,
  -1,
  1.5,
  1e21,
  2 ** 53,
  "",
  "x",
  "NaN",
  "2020-01-01",
  "AQ==",
  "-1",
  true,
  [],
  {},
  undefined,
];

/** Values near `value` that may or may not still be valid: each changes one place. */
export function mutations(value: Json, count: number, next: () => number): Array<Json> {
  const all = paths(value);
  const out: Array<Json> = [];
  for (let index = 0; index < count; index++) {
    const path = all[Math.floor(next() * all.length)]!;
    const replacement = REPLACEMENTS[Math.floor(next() * REPLACEMENTS.length)];
    if (path.length === 0 && replacement === undefined) continue;
    out.push(update(value, path, () => replacement));
  }
  if (value !== null && typeof value === "object" && !Array.isArray(value))
    out.push({ ...value, rsfxUnknownKey: 1 });
  return out;
}

export function deepEqual(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (typeof left !== typeof right || left === null || right === null || typeof left !== "object") {
    return (
      typeof left === "number" &&
      typeof right === "number" &&
      Number.isNaN(left) &&
      Number.isNaN(right)
    );
  }
  if (Array.isArray(left) !== Array.isArray(right)) return false;
  const leftKeys = Object.keys(left as object);
  const rightKeys = Object.keys(right as object);
  return (
    leftKeys.length === rightKeys.length &&
    leftKeys.every(
      (key) =>
        Object.hasOwn(right as object, key) &&
        deepEqual((left as Record<string, unknown>)[key], (right as Record<string, unknown>)[key]),
    )
  );
}

const LONE_SURROGATE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;

/** True if any string in the value holds a lone UTF-16 surrogate, which Rust strings cannot. */
export function hasLoneSurrogate(value: unknown): boolean {
  if (typeof value === "string") return LONE_SURROGATE.test(value);
  if (Array.isArray(value)) return value.some(hasLoneSurrogate);
  if (value !== null && typeof value === "object")
    return Object.entries(value).some(
      ([key, item]) => LONE_SURROGATE.test(key) || hasLoneSurrogate(item),
    );
  return false;
}

/** A document's root with references unfolded, annotations dropped and properties sorted: what
 *  two documents must agree on to describe the same JSON with the same rules. */
export function canonical(
  node: unknown,
  references: Record<string, unknown>,
  path: ReadonlyArray<string> = [],
): unknown {
  if (Array.isArray(node)) return node.map((item) => canonical(item, references, path));
  if (node === null || typeof node !== "object") return node;
  const record = node as Record<string, unknown>;
  if (record._tag === "Reference") {
    const ref = record.$ref as string;
    const depth = path.indexOf(ref);
    if (depth >= 0) return { cycle: path.length - depth };
    return canonical(references[ref], references, [...path, ref]);
  }
  if (record._tag === "Suspend") return canonical(record.thunk, references, path);
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(record)) {
    if (key === "annotations" || key === "isMutable") continue;
    out[key] = canonical(value, references, path);
  }
  if (Array.isArray(out.propertySignatures)) {
    out.propertySignatures = [
      ...(out.propertySignatures as Array<{ name: { value: string } }>),
    ].sort((a, b) => String(a.name.value).localeCompare(String(b.name.value)));
  }
  return out;
}

export function firstDifference(left: unknown, right: unknown, path = "$"): string | undefined {
  if (deepEqual(left, right)) return undefined;
  if (
    left &&
    right &&
    typeof left === "object" &&
    typeof right === "object" &&
    Array.isArray(left) === Array.isArray(right)
  ) {
    const keys = new Set([...Object.keys(left), ...Object.keys(right)]);
    for (const key of keys) {
      const found = firstDifference(
        (left as Record<string, unknown>)[key],
        (right as Record<string, unknown>)[key],
        `${path}.${key}`,
      );
      if (found) return found;
    }
  }
  const show = (value: unknown) => JSON.stringify(value)?.slice(0, 120);
  return `${path}: TypeScript ${show(left)} vs Rust ${show(right)}`;
}
