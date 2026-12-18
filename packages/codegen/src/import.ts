// The TypeScript half of `rsfx::import!`: loads every module of the configured contract packages
// in one bundle and describes what each module exports. Rust's `rsfx-build` turns the description
// into the cache crate, one Rust file per TypeScript file.
//
// A value one module re-exports from another is one item with one home, the file that defines it,
// so `Todo` imported from a barrel and from its own file is the same Rust type.

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { build } from "esbuild";
import { ByteSize, Predicate, Schema, SchemaAST, SchemaRepresentation } from "effect";
import type { HttpApi, HttpApiEndpoint, HttpApiSchema } from "effect/http-api";
import { RpcMiddleware, RpcSchema, type Rpc, type RpcGroup } from "effect/rpc";
import type { Workflow } from "effect/workflow";
import { isConstant, wireForm } from "./document.ts";
import { loadModules } from "./load.ts";

export interface ImportJson {
  readonly packages: ReadonlyArray<PackageInfo>;
  readonly files: ReadonlyArray<FileInfo>;
  /** What Rust can generate: schemas, constants and RPC groups, each defined once in its home file. */
  readonly items: ReadonlyArray<Item>;
  /** Every RPC the groups hold, once each however many groups share it. */
  readonly rpcs: ReadonlyArray<RpcItem>;
  /** The representations schema items and RPC parts point at, sharing `references`. */
  readonly representations: ReadonlyArray<unknown>;
  readonly references: Record<string, unknown>;
  /**
   * Every file the load read, outside `effect`, and each directory a wildcard export lists: the
   * cache is stale when one changes.
   */
  readonly inputs: ReadonlyArray<string>;
}

export interface PackageInfo {
  readonly name: string;
  readonly dir: string;
  /** Export subpath (`.`, `./todos`) to the file it resolves to, relative to `dir`. */
  readonly exports: Record<string, string>;
}

export interface FileInfo {
  readonly package: number;
  /** Relative to the package directory, with `/` separators. */
  readonly file: string;
  readonly exports: ReadonlyArray<ExportInfo>;
}

export type ExportInfo =
  | { readonly name: string; readonly item: number }
  | ({ readonly name: string; readonly home: number } & Unsupported);

/** What an export Rust never generates is, and where it is defined. */
interface Unsupported {
  readonly unsupported: "schema" | "function" | "http-api" | "value";
  readonly detail: string;
}

export type Item = { readonly name: string; readonly home: number } &
  /** A schema, or a `Workflow.make`'s payload, named after the workflow. */
  (
    | { readonly kind: "schema"; readonly representation: number; readonly workflow?: WorkflowItem }
    | { readonly kind: "constant"; readonly value: unknown }
    | { readonly kind: "rpc-group"; readonly members: ReadonlyArray<MemberItem> }
    /** An `RpcMiddleware.Service`: the key RPCs list it by, and its error, or null for none. */
    | { readonly kind: "middleware"; readonly key: string; readonly error: number | null }
    | {
        readonly kind: "http-api";
        readonly identifier: string;
        readonly groups: ReadonlyArray<GroupItem>;
      }
  );

export interface GroupItem {
  readonly identifier: string;
  readonly topLevel: boolean;
  readonly endpoints: ReadonlyArray<EndpointItem>;
}

/**
 * One endpoint, as Effect's client and server encode it. Each part is the representation of the
 * schema it was declared with, before Effect wraps it for the string tree or JSON, or null for none.
 * A payload or success of raw bytes or text (`asUint8Array`, `asText`, `StreamUint8Array`) has
 * none. A success declared `WithHeaders` also has the representation of its response headers.
 * `errors` holds each declared error's status, `_tag` and, for one the server sends as an empty
 * body, the JSON it decodes from that body. An endpoint Rust cannot make has only its `problem`.
 */
export interface EndpointItem {
  readonly name: string;
  readonly method: string;
  readonly path: string;
  readonly params: number | null;
  readonly query: number | null;
  readonly headers: number | null;
  readonly payload:
    | { readonly encoding: "json" | "form"; readonly representation: number }
    | { readonly encoding: RawEncoding }
    | StreamPayload
    | null;
  readonly success: {
    readonly status: number;
    readonly representation: number | null;
    readonly encoding: "json" | RawEncoding | "stream";
    readonly headers: number | null;
    /** A raw body's content type when it is not its encoding's default. */
    readonly contentType: string | null;
  };
  readonly error: number | null;
  readonly errors: ReadonlyArray<ErrorCaseItem>;
  readonly problem?: string;
}

/** A body Rust holds as it comes: bytes (`asUint8Array`) or text (`asText`). */
export type RawEncoding = "uint8array" | "text";

/** A `StreamUint8Array` payload, with its `maxBytes`. */
export interface StreamPayload {
  readonly encoding: "stream";
  readonly maxBytes: number | null;
}

export interface ErrorCaseItem {
  readonly status: number;
  readonly tag: string | null;
  readonly empty: string | null;
}

/**
 * What a `Workflow.make` adds to its payload: its tag, its success and error as representations,
 * or null for void and for one that cannot fail, and its annotations whose values are JSON.
 */
export interface WorkflowItem {
  readonly tag: string;
  readonly success: number | null;
  readonly error: number | null;
  readonly annotations?: Readonly<Record<string, unknown>>;
}

/**
 * One RPC, as Effect's client and server encode it. Each part is a representation, or null for a
 * void payload or success and for an RPC that cannot fail. `error` is what its handler can fail
 * with: its error and its stream's error. An RPC Rust cannot make has no parts, only the
 * `problem`.
 *
 * `RpcGroup.merge` shares an RPC between groups, and `RpcGroup.middleware` copies it, so one RPC is
 * the tag and schemas the copies share, whatever middleware each group adds.
 */
export interface RpcItem {
  readonly tag: string;
  readonly stream: boolean;
  readonly payload: number | null;
  readonly success: number | null;
  readonly error: number | null;
  readonly problem?: string;
}

/**
 * An RPC in one group. `failure` is every failure its `Exit` carries there, as `Rpc.exitSchema`
 * builds it, when the group's middleware adds to `error`. A `problem` is why this group's copy
 * cannot cross, such as a middleware every client must run. `middleware` holds the keys of its
 * middleware there, and `annotations` the annotations whose values are JSON, by key.
 */
export interface MemberItem {
  readonly rpc: number;
  readonly failure?: number;
  readonly problem?: string;
  readonly middleware?: ReadonlyArray<string>;
  readonly annotations?: Readonly<Record<string, unknown>>;
}

const SOURCE = /\.(?:ts|tsx|mts|cts)$/;
const NOT_SOURCE = /\.d\.[cm]?ts$|\.(?:test|spec)\.[cm]?tsx?$/;
// Conditions read when an export points at different files: the TypeScript source wins.
const CONDITIONS = new Set(["source", "types", "import", "module", "node", "default"]);

/** Describes the configured packages for the Rust cache crate. */
export async function importPackages(directories: ReadonlyArray<string>): Promise<ImportJson> {
  // Directories a wildcard export reads: a file added to one is a new export.
  const watched = new Set<string>();
  const packages = directories.map((directory) => readPackage(resolve(directory), watched));
  const entries = packages.flatMap((pkg) =>
    Object.values(pkg.exports).map((file) => join(pkg.dir, file)),
  );
  if (entries.length === 0) throw new Error("the configured packages export no TypeScript files");
  const sources = await firstPartyFiles(entries, packages);
  const { modules, graph } = await loadModules(sources);

  const packageOf = (path: string) =>
    packages.findIndex((pkg) => path.startsWith(pkg.dir + sep) || path === pkg.dir);
  const reaches = reachability(graph);

  // Group every export by the value it holds; the group's home is the file deepest in the
  // import graph, the one the others re-export from.
  interface Group {
    readonly value: unknown;
    readonly holders: Array<{ readonly file: number; readonly name: string }>;
  }
  const groups = new Map<unknown, Group>();
  // Every `Schema.String` is the same object, so identity alone would make one export a
  // re-export of any other: a built-in is shared only by an import that keeps its name.
  const builtIns: Array<{ readonly value: unknown; readonly name: string; files: Array<number> }> =
    [];
  const builtInKey = (value: unknown, name: string, file: number) => {
    const related = (other: number) =>
      reaches(sources[file]!, sources[other]!) || reaches(sources[other]!, sources[file]!);
    let key = builtIns.find(
      (entry) => entry.value === value && entry.name === name && entry.files.some(related),
    );
    if (!key) builtIns.push((key = { value, name, files: [] }));
    key.files.push(file);
    return key;
  };
  const files: Array<{ package: number; file: string; exports: Array<ExportInfo> }> = [];
  const pending: Array<{ readonly file: number; readonly name: string; readonly group: Group }> =
    [];
  sources.forEach((path, index) => {
    const exports: Array<ExportInfo> = [];
    files.push({
      package: packageOf(path),
      file: relative(packages[packageOf(path)]!.dir, path).split(sep).join("/"),
      exports,
    });
    for (const [name, value] of Object.entries(modules[index]!)) {
      const key = BUILT_IN.has(value)
        ? builtInKey(value, name, index)
        : isObject(value)
          ? value
          : `${name}\0${typeof value}\0${String(value)}`;
      let group = groups.get(key);
      if (!group) groups.set(key, (group = { value, holders: [] }));
      group.holders.push({ file: index, name });
      pending.push({ file: index, name, group });
    }
  });

  const items: Array<Item> = [];
  const rpcs: Array<RpcItem> = [];
  const rpcOf = new Map<string, number>();
  const ids = new Map<unknown, number>();
  const idOf = (value: unknown) => {
    if (!ids.has(value)) ids.set(value, ids.size);
    return ids.get(value)!;
  };
  const itemOf = new Map<Group, number>();
  const unsupported = new Map<Group, Unsupported & { readonly home: number }>();
  const schemas: Array<{ readonly name: string; readonly schema: Schema.Top }> = [];
  const workflows: Array<{ readonly item: number; readonly workflow: Workflow.AnyWithProps }> = [];
  // RPC and middleware parts follow the schemas in the document, unnamed so inline ones stay
  // inline, so RPC groups and middleware come last.
  const parts: Array<SchemaAST.AST> = [];
  const part = (ast: SchemaAST.AST) => {
    parts.push(ast);
    return schemas.length + parts.length - 1;
  };
  const exported = new Set<SchemaAST.AST>();
  for (const group of groups.values())
    if (Schema.isSchema(group.value)) exported.add(group.value.ast);
  // A workflow's payload is named after it, so `WorkflowProxy`'s RPCs take that type.
  const payloads = new Set<SchemaAST.AST>();
  for (const group of groups.values())
    if (isWorkflow(group.value) && !exported.has(group.value.payloadSchema.ast))
      payloads.add(group.value.payloadSchema.ast);
  payloads.forEach((ast) => exported.add(ast));
  const last = (value: unknown) =>
    Number(isRpcGroup(value) || isMiddleware(value) || isHttpApi(value));
  // `asNoContent` wraps a schema in a new one: an export is found again by what its type side keeps.
  const exportedByType = new Map<unknown, Schema.Top>();
  for (const group of groups.values())
    if (Schema.isSchema(group.value)) exportedByType.set(typeKey(group.value.ast), group.value);
  const ordered = [...groups.values()].sort((a, b) => last(a.value) - last(b.value));
  const homeOf = (group: Group) =>
    group.holders.find(
      (holder) =>
        !group.holders.some(
          (other) =>
            other.file !== holder.file && reaches(sources[holder.file]!, sources[other.file]!),
        ),
    ) ?? group.holders[0]!;
  // Exported schemas Effect cannot describe, so a schema that uses one names it: the fix is there.
  const broken = new Map<SchemaAST.AST, { readonly name: string; readonly problem: string }>();
  for (const group of groups.values()) {
    if (!Schema.isSchema(group.value)) continue;
    const problem = jsonProblem(group.value);
    if (problem !== undefined) broken.set(group.value.ast, { name: homeOf(group).name, problem });
  }
  // An RPC part that is itself a broken export names it too; an export never names itself.
  const problemOf = (schema: Schema.Top, part = false) => {
    const problem = jsonProblem(schema);
    if (problem === undefined) return undefined;
    const used = brokenReached(schema.ast, broken);
    if (part && broken.has(schema.ast)) used.push(schema.ast);
    // The first one that uses no other broken schema itself.
    const root = used.find((ast) => brokenReached(ast, broken).length === 0) ?? used[0];
    const cause = root && broken.get(root)!;
    return cause ? `uses \`${cause.name}\`, which ${cause.problem}` : problem;
  };
  for (const group of ordered) {
    const home = homeOf(group);
    const classified = classify(group.value);
    if (classified) {
      unsupported.set(group, { ...classified, home: home.file });
    } else if (Schema.isSchema(group.value)) {
      const problem = problemOf(group.value);
      if (problem !== undefined) {
        unsupported.set(group, { unsupported: "schema", detail: problem, home: home.file });
        continue;
      }
      itemOf.set(group, items.length);
      items.push({
        name: home.name,
        home: home.file,
        kind: "schema",
        representation: schemas.length,
      });
      schemas.push({ name: home.name, schema: group.value });
    } else if (isWorkflow(group.value)) {
      const workflow = group.value;
      const problem = workflowProblem(workflow, payloads, problemOf);
      if (problem !== undefined) {
        unsupported.set(group, { unsupported: "schema", detail: problem, home: home.file });
        continue;
      }
      itemOf.set(group, items.length);
      workflows.push({ item: items.length, workflow });
      items.push({
        name: home.name,
        home: home.file,
        kind: "schema",
        representation: schemas.length,
      });
      schemas.push({ name: home.name, schema: workflow.payloadSchema });
    } else if (isMiddleware(group.value)) {
      const error = group.value.error;
      const problem = SchemaAST.isNever(error.ast) ? undefined : problemOf(error, true);
      if (problem !== undefined) {
        const detail = `has an error that ${problem}`;
        unsupported.set(group, { unsupported: "schema", detail, home: home.file });
        continue;
      }
      itemOf.set(group, items.length);
      items.push({
        name: home.name,
        home: home.file,
        kind: "middleware",
        key: group.value.key,
        error: SchemaAST.isNever(error.ast) ? null : part(error.ast),
      });
    } else if (isRpcGroup(group.value)) {
      const members = [...(group.value.requests.values() as Iterable<Rpc.AnyWithProps>)].map(
        (rpc): MemberItem => {
          const own = describeRpc(rpc, exported, problemOf);
          const identity = [
            rpc.payloadSchema,
            rpc.successSchema,
            rpc.errorSchema,
            rpc.defectSchema,
          ];
          const key = [rpc._tag, ...identity.map(idOf)].join("\0");
          let index = rpcOf.get(key);
          if (index === undefined) {
            rpcOf.set(key, (index = rpcs.length));
            const stream = RpcSchema.isStreamSchema(rpc.successSchema);
            rpcs.push(
              typeof own === "string"
                ? { tag: rpc._tag, stream, payload: null, success: null, error: null, problem: own }
                : {
                    tag: rpc._tag,
                    stream,
                    payload: own.payload && part(own.payload),
                    success: own.success && part(own.success),
                    error: own.failures.length === 0 ? null : part(unionOf(own.failures)),
                  },
            );
          }
          if (typeof own === "string") return { rpc: index };
          const added = describeMiddleware(rpc, own.failures, exported, problemOf);
          if (typeof added === "string") return { rpc: index, problem: added };
          const contract = contractOf(rpc);
          return added === undefined
            ? { rpc: index, ...contract }
            : { rpc: index, failure: part(added), ...contract };
        },
      );
      itemOf.set(group, items.length);
      items.push({ name: home.name, home: home.file, kind: "rpc-group", members });
    } else if (isHttpApi(group.value)) {
      const http = await import("effect/http-api");
      const api = group.value;
      const groupItems = Object.values(api.groups).map((apiGroup): GroupItem => ({
        identifier: apiGroup.identifier,
        topLevel: apiGroup.topLevel,
        endpoints: Object.values(apiGroup.endpoints).map((endpoint) => {
          const own = describeEndpoint(endpoint, http, exportedByType, problemOf);
          if (typeof own === "string") return emptyEndpoint(endpoint, own);
          const at = (ast: SchemaAST.AST | null) => (ast === null ? null : part(ast));
          return {
            name: endpoint.identifier,
            method: endpoint.method,
            path: endpoint.path,
            params: at(own.params),
            query: at(own.query),
            headers: at(own.headers),
            payload:
              own.payload &&
              ("ast" in own.payload
                ? { encoding: own.payload.encoding, representation: part(own.payload.ast) }
                : own.payload),
            success: {
              status: own.success.status,
              representation: at(own.success.ast),
              encoding: own.success.encoding,
              headers: at(own.success.headers),
              contentType: own.success.contentType,
            },
            error: own.errors.length === 0 ? null : part(unionOf(own.errors)),
            errors: own.cases,
          };
        }),
      }));
      itemOf.set(group, items.length);
      items.push({
        name: home.name,
        home: home.file,
        kind: "http-api",
        identifier: api.identifier,
        groups: groupItems,
      });
    } else {
      itemOf.set(group, items.length);
      items.push({ name: home.name, home: home.file, kind: "constant", value: group.value });
    }
  }
  // Parts follow every schema, so a workflow's are added once all are in.
  for (const { item, workflow } of workflows) {
    const annotations = Object.fromEntries(
      [...workflow.annotations.mapUnsafe].filter(([, value]) => isConstant(value)),
    );
    const success = workflow.successSchema.ast;
    const error = workflow.errorSchema.ast;
    items[item] = {
      ...(items[item] as Extract<Item, { kind: "schema" }>),
      workflow: {
        tag: workflow._tag,
        success: isVoid(success) ? null : part(success),
        error: SchemaAST.isNever(error) ? null : part(error),
        ...(Object.keys(annotations).length > 0 && { annotations }),
      },
    };
  }
  for (const { file, name, group } of pending) {
    const item = itemOf.get(group);
    files[file]!.exports.push(
      item === undefined ? { name, ...unsupported.get(group)! } : { name, item },
    );
  }

  const document = toDocument(schemas, parts);
  const inputs = new Set<string>([
    ...packages.map((pkg) => join(pkg.dir, "package.json")),
    ...watched,
  ]);
  for (const path of graph.keys()) {
    const modulesAt = path.lastIndexOf(`${sep}node_modules${sep}`);
    if (modulesAt === -1) inputs.add(path);
    else inputs.add(join(packageRoot(path), "package.json"));
  }
  return {
    packages,
    files,
    items,
    rpcs,
    ...document,
    inputs: [...inputs].sort(),
  };
}

/** Exports Rust never generates, with what they are. Schemas and plain constants return nothing. */
function classify(value: unknown): Unsupported | undefined {
  if (
    Schema.isSchema(value) ||
    isRpcGroup(value) ||
    isMiddleware(value) ||
    isWorkflow(value) ||
    isHttpApi(value)
  )
    return undefined;
  // The id `isHttpApiGroup` checks; importing it loads `effect/http-api` each run.
  if (Predicate.hasProperty(value, "~effect/http-api/HttpApiGroup"))
    return { unsupported: "http-api", detail: "an HttpApiGroup" };
  if (typeof value === "function") return { unsupported: "function", detail: "a function" };
  if (isConstant(value)) return undefined;
  return { unsupported: "value", detail: describe(value) };
}

// The id `isHttpApi` checks; importing it loads `effect/http-api` each run.
function isHttpApi(value: unknown): value is HttpApi.Top {
  return Predicate.hasProperty(value, "~effect/http-api/HttpApi");
}

type HttpApiModule = typeof import("effect/http-api");

// Effect 4.2.0 marks these `@internal`, so its published types leave them out.
type HttpApiSchemaHelpers = HttpApiModule["HttpApiSchema"] & {
  isStreamSchema(value: unknown): boolean;
  isStreamUint8Array(value: unknown): value is HttpApiSchema.StreamUint8Array;
  isUpgrade(value: unknown): boolean;
  getStatusSuccessSchema(schema: Schema.Top): number;
  getStatusErrorSchema(schema: Schema.Top): number;
};

interface EndpointParts {
  readonly params: SchemaAST.AST | null;
  readonly query: SchemaAST.AST | null;
  readonly headers: SchemaAST.AST | null;
  readonly payload:
    | { readonly encoding: "json" | "form"; readonly ast: SchemaAST.AST }
    | { readonly encoding: RawEncoding }
    | StreamPayload
    | null;
  readonly success: {
    readonly status: number;
    readonly ast: SchemaAST.AST | null;
    readonly encoding: EndpointItem["success"]["encoding"];
    readonly headers: SchemaAST.AST | null;
    readonly contentType: string | null;
  };
  /** Each declared error once, as the union the endpoint fails with. */
  readonly errors: ReadonlyArray<SchemaAST.AST>;
  readonly cases: ReadonlyArray<ErrorCaseItem>;
}

/** An endpoint Rust cannot make: its route, and why. */
function emptyEndpoint(endpoint: HttpApiEndpoint.Top, problem: string): EndpointItem {
  return {
    name: endpoint.identifier,
    method: endpoint.method,
    path: endpoint.path,
    params: null,
    query: null,
    headers: null,
    payload: null,
    success: {
      status: 204,
      representation: null,
      encoding: "json",
      headers: null,
      contentType: null,
    },
    error: null,
    errors: [],
    problem,
  };
}

/**
 * The schemas an endpoint was declared with, as Effect's client and server encode them, or why
 * it cannot cross. Effect wraps each declared schema for its wire and keeps it at `.schema`.
 */
function describeEndpoint(
  endpoint: HttpApiEndpoint.Top,
  http: HttpApiModule,
  exportedByType: ReadonlyMap<unknown, Schema.Top>,
  problemOf: Problems,
): EndpointParts | string {
  const HttpApiSchema = http.HttpApiSchema as HttpApiSchemaHelpers;
  const name = `\`${endpoint.identifier}\``;
  const middleware = [...endpoint.middlewares][0];
  if (middleware !== undefined)
    return `endpoint ${name} uses the middleware \`${middleware.key}\`, and a Rust client or server cannot run TypeScript middleware. Fix: declare what it reads as headers`;
  const mixed = endpoint.path
    .split("/")
    .find((segment) => /[:*]/.test(segment) && !/^(\*|:\w+\??)$/.test(segment));
  if (mixed !== undefined)
    return `endpoint ${name} has the path segment \`${mixed}\`, and rsfx matches a parameter or \`*\` only as a whole segment. Fix: give the parameter a segment of its own, such as \`/:id\``;
  const special = (schema: Schema.Top) =>
    HttpApiSchema.isStreamSchema(schema) ||
    HttpApiSchema.isUpgrade(schema) ||
    HttpApiSchema.isWithHeaders(schema);
  const successes = [...endpoint.success];
  if (successes.length > 1)
    return `endpoint ${name} declares several successes, and rsfx imports one. Fix: declare one success`;
  const octetOnly = (schema: HttpApiSchema.StreamUint8Array) =>
    schema.contentTypes.length === 1 && mediaType(schema.contentType) === OCTET_STREAM
      ? undefined
      : `endpoint ${name} streams bytes as \`${schema.contentTypes.join(", ")}\`, and rsfx sends and accepts \`${OCTET_STREAM}\` only. Fix: drop the \`contentType\` option`;
  let success: EndpointParts["success"] = {
    status: 204,
    ast: null,
    encoding: "json",
    headers: null,
    contentType: null,
  };
  if (successes[0] !== undefined) {
    // `WithHeaders` keeps its body schema at `.schema` and its headers' codec at `.headers`.
    const withHeaders = HttpApiSchema.isWithHeaders(successes[0]) ? successes[0] : undefined;
    const declared = withHeaders?.schema ?? successes[0];
    const headers = withHeaders === undefined ? null : original(withHeaders.headers).ast;
    const status = HttpApiSchema.getStatusSuccessSchema(successes[0]);
    if (HttpApiSchema.isStreamUint8Array(declared)) {
      const problem = octetOnly(declared);
      if (problem) return problem;
      success = { status, ast: null, encoding: "stream", headers, contentType: null };
    } else {
      const schema = original(declared);
      if (special(declared) || special(schema))
        return `endpoint ${name} answers with a stream of values or an upgrade, which rsfx does not import yet. Fix: answer with one JSON schema or \`StreamUint8Array\``;
      const { _tag: encoding, contentType } = HttpApiSchema.getResponseEncodingSchema(declared);
      // Effect's server encodes with the wrapper's encoding and its client decodes with the body's.
      const outer = withHeaders && HttpApiSchema.getResponseEncodingSchema(withHeaders);
      if (outer && (outer._tag !== encoding || mediaType(outer.contentType) !== mediaType(contentType)))
        return `endpoint ${name} gives its \`WithHeaders\` an encoding apart from its body's, so Effect's server sends \`${outer.contentType}\` and its client reads \`${contentType}\`. Fix: set the encoding on the body`;
      const raw = rawBody(encoding, schema);
      if (typeof raw === "string") return `endpoint ${name} answers ${raw}`;
      const expected = DEFAULT_CONTENT_TYPES[encoding as keyof typeof DEFAULT_CONTENT_TYPES];
      // Effect's server sends the wrapper's content type, parameters and all.
      const sent = outer ? outer.contentType : contentType;
      // A client reads raw bytes and text whatever their content type, so only the server's differs.
      const own = raw !== undefined && sent !== expected ? sent : null;
      // A header value holds only visible ASCII, spaces and tabs.
      if (own !== null && /[^\x20-\x7e\t]/.test(own))
        return `endpoint ${name} declares the content type ${JSON.stringify(own)}, which holds a character no header can carry. Fix: use only visible ASCII in \`contentType\``;
      if (HttpApiSchema.isNoContent(schema.ast))
        success = { status, ast: null, encoding: "json", headers, contentType: null };
      else if (raw !== undefined)
        success = { status, ast: null, encoding: raw.raw, headers, contentType: own };
      else if (encoding !== "Json")
        return `endpoint ${name} answers as ${encoding}, and rsfx imports JSON, bytes, text and \`StreamUint8Array\` successes only. Fix: answer with JSON`;
      else success = { status, ast: schema.ast, encoding: "json", headers, contentType: null };
    }
  }
  const payloads = [...endpoint.payload.values()];
  const schemas = payloads.flatMap((payload) => payload.schemas);
  const bytes = schemas.find(HttpApiSchema.isStreamUint8Array);
  const bytesProblem = bytes && octetOnly(bytes);
  if (bytesProblem) return bytesProblem;
  if (schemas.length > 1)
    return `endpoint ${name} takes several payloads, and rsfx imports one. Fix: declare one payload`;
  let payload: EndpointParts["payload"] = null;
  if (bytes !== undefined) {
    const maxBytes = bytes.maxBytes === undefined ? null : ByteSize.toNumberUnsafe(bytes.maxBytes);
    payload = { encoding: "stream", maxBytes };
  } else if (schemas[0] !== undefined) {
    const { _tag: encoding, contentType } = payloads[0]!.encoding;
    const raw = special(schemas[0]) ? undefined : rawBody(encoding, original(schemas[0]));
    if (typeof raw === "string") return `endpoint ${name} takes ${raw}`;
    if (
      special(schemas[0]) ||
      (raw === undefined && encoding !== "Json" && encoding !== "FormUrlEncoded")
    )
      return `endpoint ${name} takes a ${encoding} payload, and rsfx imports JSON, URL-encoded, bytes, text and \`StreamUint8Array\` payloads only. Fix: take JSON`;
    const expected = DEFAULT_CONTENT_TYPES[encoding as keyof typeof DEFAULT_CONTENT_TYPES];
    if (mediaType(contentType) !== expected)
      return `endpoint ${name} takes its payload as \`${contentType}\`, and rsfx sends and accepts \`${expected}\` only. Fix: drop the \`contentType\` option`;
    const form = encoding === "FormUrlEncoded";
    payload =
      raw !== undefined
        ? { encoding: raw.raw }
        : { encoding: form ? "form" : "json", ast: original(schemas[0]).ast };
  }
  const errors: Array<SchemaAST.AST> = [];
  const cases: Array<ErrorCaseItem> = [];
  for (const declared of endpoint.error) {
    const schema = original(declared);
    if (special(declared) || special(schema))
      return `endpoint ${name} fails with a stream or headers, which rsfx does not import. Fix: fail with a JSON schema`;
    const status = HttpApiSchema.getStatusErrorSchema(declared);
    let error = schema;
    let empty: string | null = null;
    if (HttpApiSchema.isNoContent(schema.ast)) {
      const target = exportedByType.get(typeKey(SchemaAST.toType(schema.ast)));
      if (target === undefined)
        return `endpoint ${name} fails with an empty body that decodes to a schema no module exports, and Rust names the error after its export. Fix: export the schema \`asNoContent\` wraps`;
      try {
        const value = Schema.decodeUnknownSync(schema as Schema.Codec<unknown>)(undefined);
        const json = Schema.toCodecJson(target as Schema.Codec<unknown>);
        empty = JSON.stringify(Schema.encodeUnknownSync(json)(value) ?? null);
      } catch (cause) {
        return `endpoint ${name} fails with an empty body whose value cannot be made: ${String(cause)}. Fix: make \`asNoContent\`'s \`decode\` return a value its schema encodes`;
      }
      error = target;
    } else if (HttpApiSchema.getResponseEncodingSchema(declared)._tag !== "Json") {
      return `endpoint ${name} fails with a body that is not JSON, and rsfx imports JSON errors only. Fix: fail with JSON`;
    }
    if (!errors.includes(error.ast)) errors.push(error.ast);
    cases.push({ status, tag: tagOf(error.ast), empty });
  }
  if (errors.length > 1 && cases.some((item) => item.tag === null))
    return `endpoint ${name} declares several errors and one has no \`_tag\`, so a Rust server cannot tell which status to send. Fix: give each error a \`_tag\``;
  const tags = errors.map(tagOf);
  const shared = tags.find((tag, index) => tag !== null && tags.indexOf(tag) !== index);
  if (shared !== undefined)
    return `endpoint ${name} declares several errors tagged \`${shared}\`, so Rust cannot tell them apart. Fix: give each error its own \`_tag\``;
  const parts = {
    params: endpoint.params && keepContent(original(endpoint.params).ast),
    query: endpoint.query && keepContent(original(endpoint.query).ast),
    headers: endpoint.headers && keepContent(original(endpoint.headers).ast),
    payload: payload !== null && "ast" in payload ? payload.ast : undefined,
    success: success.ast,
    "response headers": success.headers,
    error: errors.length === 0 ? undefined : unionOf(errors),
  };
  for (const [part, ast] of Object.entries(parts)) {
    const problem = ast && problemOf(Schema.make(ast), true);
    if (problem) return `the ${part} of endpoint ${name} ${problem}`;
  }
  return {
    params: parts.params ?? null,
    query: parts.query ?? null,
    headers: parts.headers ?? null,
    payload,
    success,
    errors,
    cases,
  };
}

/**
 * Effect's representation of `Schema.encodeKeys` drops the content of a `Schema.fromJsonString`
 * field, so this rebuilds such a struct from its declared fields under their wire names.
 */
function keepContent(ast: SchemaAST.AST): SchemaAST.AST {
  const renamed = ast.encoding?.length === 1 ? ast.encoding[0]!.to : undefined;
  if (!SchemaAST.isObjects(ast) || renamed === undefined || !SchemaAST.isObjects(renamed))
    return ast;
  const fields = ast.propertySignatures;
  const wire = renamed.propertySignatures;
  const same =
    fields.length === wire.length &&
    fields.every((field, index) => wire[index]!.type === SchemaAST.toEncoded(field.type));
  if (!same || !fields.some((field) => field.type.encoding !== undefined)) return ast;
  return new SchemaAST.Objects(
    wire.map((property, index) => new SchemaAST.PropertySignature(property.name, fields[index]!.type)),
    renamed.indexSignatures,
    renamed.annotations,
    renamed.checks,
  );
}

const OCTET_STREAM = "application/octet-stream";

/** A `content-type`'s media type, as Effect matches it: lowercased, without its parameters. */
function mediaType(contentType: string): string {
  return contentType.toLowerCase().split(";")[0]!.trim();
}

const DEFAULT_CONTENT_TYPES = {
  Json: "application/json",
  FormUrlEncoded: "application/x-www-form-urlencoded",
  Uint8Array: OCTET_STREAM,
  Text: "text/plain",
};

/**
 * A body Rust holds as it comes, `Schema.Uint8Array` with `asUint8Array` or `Schema.String` with
 * `asText`: its encoding, undefined for another encoding, or why it cannot cross. Rust does not
 * check raw bytes or text, so the schema may not check or transform them.
 */
function rawBody(
  encoding: string,
  schema: Schema.Top,
): { readonly raw: RawEncoding } | string | undefined {
  const { ast } = schema;
  const unchecked = ast.checks === undefined && ast.encoding === undefined;
  const bytes = Schema.Uint8Array.ast;
  if (encoding === "Uint8Array")
    return unchecked &&
      SchemaAST.isDeclaration(ast) &&
      SchemaAST.isDeclaration(bytes) &&
      ast.run === bytes.run
      ? { raw: "uint8array" }
      : "bytes with a schema other than `Schema.Uint8Array`, which Rust cannot check. Fix: declare `Schema.Uint8Array` and check the bytes in the handler";
  if (encoding === "Text")
    return unchecked && SchemaAST.isString(ast)
      ? { raw: "text" }
      : "text with a schema other than `Schema.String`, which Rust cannot check. Fix: declare `Schema.String` and check the text in the handler";
  return undefined;
}

/** The schema an endpoint was declared with: Effect keeps it at `.schema` of the codec it wraps. */
function original(schema: Schema.Top): Schema.Top {
  return Predicate.hasProperty(schema, "schema") && Schema.isSchema(schema.schema)
    ? schema.schema
    : schema;
}

/** What a schema's type side shares with every schema made from it, such as a class's `run`. */
function typeKey(ast: SchemaAST.AST): unknown {
  const type = SchemaAST.toType(ast);
  if (type._tag === "Declaration") return type.run;
  if (type._tag === "Objects") return type.propertySignatures;
  return type.annotations ?? type;
}

/** The `_tag` a schema's JSON carries, if it has one. */
function tagOf(ast: SchemaAST.AST): string | null {
  const encoded = SchemaAST.toEncoded(ast);
  if (encoded._tag !== "Objects") return null;
  const tag = encoded.propertySignatures.find((property) => property.name === "_tag")?.type;
  return tag?._tag === "Literal" && typeof tag.literal === "string" ? tag.literal : null;
}

// The id `Workflow.make` sets; importing `effect/workflow` to check it loads it each run.
function isWorkflow(value: unknown): value is Workflow.AnyWithProps {
  return Predicate.hasProperty(value, "~effect/workflow/Workflow");
}

/** Why a workflow cannot cross, or nothing. */
function workflowProblem(
  workflow: Workflow.AnyWithProps,
  payloads: ReadonlySet<SchemaAST.AST>,
  problemOf: Problems,
): string | undefined {
  if (!payloads.has(workflow.payloadSchema.ast))
    return "takes an exported schema, or another workflow's, as its payload, and Rust names a workflow's payload after the workflow. Fix: give `Workflow.make` the payload's fields";
  const parts = {
    payload: workflow.payloadSchema,
    success: workflow.successSchema,
    error: workflow.errorSchema,
  };
  for (const [part, schema] of Object.entries(parts)) {
    const problem = problemOf(schema, part !== "payload");
    if (problem) return `has a ${part} that ${problem}`;
  }
  return undefined;
}

function isMiddleware(value: unknown): value is RpcMiddleware.AnyService {
  return typeof value === "function" && Predicate.hasProperty(value, RpcMiddleware.TypeId);
}

// `RpcGroup`'s type id exists only in its type: at runtime a group is a bare function with
// `requests`, and Effect exports no guard.
function isRpcGroup(value: unknown): value is RpcGroup.Any {
  return isObject(value) && value.requests instanceof Map;
}

interface RpcParts {
  readonly payload: SchemaAST.AST | null;
  readonly success: SchemaAST.AST | null;
  /** What its handler can fail with: its error and its stream's error, in `exitSchema`'s order. */
  readonly failures: ReadonlyArray<SchemaAST.AST>;
}

type Problems = (schema: Schema.Top, part: boolean) => string | undefined;

/** The schemas that cross for an RPC, whatever group holds it, or why it cannot cross. */
function describeRpc(
  rpc: Rpc.AnyWithProps,
  exported: ReadonlySet<SchemaAST.AST>,
  problemOf: Problems,
): RpcParts | string {
  const tag = `\`${rpc._tag}\``;
  if (encodedSide(rpc.defectSchema.ast) !== ANY_JSON)
    return `RPC ${tag} has a defect schema whose encoded side is not any JSON value, and a Rust defect can be any JSON value. Fix: remove its \`defect\` option, or use \`Schema.Defect()\``;
  const stream = RpcSchema.isStreamSchema(rpc.successSchema) ? rpc.successSchema : undefined;
  const failures = failureList([], exported, [
    rpc.errorSchema.ast,
    ...(stream ? [stream.error.ast] : []),
  ]);
  const success = (stream?.success ?? rpc.successSchema).ast;
  const parts = {
    payload: isVoid(rpc.payloadSchema.ast) ? null : rpc.payloadSchema.ast,
    success: isVoid(success) ? null : success,
    error: failures.length === 0 ? null : unionOf(failures),
  };
  for (const [part, ast] of Object.entries(parts)) {
    const problem = ast && problemOf(Schema.make(ast), true);
    if (problem) return `the ${part} of RPC ${tag} ${problem}`;
  }
  return { payload: parts.payload, success: parts.success, failures };
}

/**
 * What a server reads of a group's copy of an RPC besides its schemas: its middleware keys, and
 * its annotations whose values have a JSON form. Others, such as functions, cannot cross.
 */
function contractOf(rpc: Rpc.AnyWithProps): Pick<MemberItem, "middleware" | "annotations"> {
  const middleware = [...rpc.middlewares].map((middleware) => middleware.key);
  const annotations = Object.fromEntries(
    [...rpc.annotations.mapUnsafe].filter(([, value]) => isConstant(value)),
  );
  return {
    ...(middleware.length > 0 && { middleware }),
    ...(Object.keys(annotations).length > 0 && { annotations }),
  };
}

/**
 * Every failure a group's copy of an RPC carries, when its middleware adds to the RPC's own
 * `failures`: `undefined` when it adds none, or why the copy cannot cross.
 */
function describeMiddleware(
  rpc: Rpc.AnyWithProps,
  failures: ReadonlyArray<SchemaAST.AST>,
  exported: ReadonlySet<SchemaAST.AST>,
  problemOf: Problems,
): SchemaAST.AST | string | undefined {
  const tag = `\`${rpc._tag}\``;
  const middlewares = [...rpc.middlewares];
  const clientSide = middlewares.find((middleware) => middleware.requiredForClient);
  if (clientSide)
    return `RPC ${tag} uses the middleware \`${clientSide.key}\`, which every client must run, and a Rust client cannot run TypeScript middleware. Fix: drop \`requiredForClient\` and send what it adds as headers`;
  for (const middleware of middlewares) {
    const problem = problemOf(middleware.error, true);
    if (problem) return `the error of RPC ${tag}'s middleware \`${middleware.key}\` ${problem}`;
  }
  const all = failureList(
    failures,
    exported,
    middlewares.map((middleware) => middleware.error.ast),
  );
  return all.length === failures.length ? undefined : unionOf(all);
}

/** `failures` with each of `asts` added, inline unions flattened and repeats dropped. */
function failureList(
  failures: ReadonlyArray<SchemaAST.AST>,
  exported: ReadonlySet<SchemaAST.AST>,
  asts: ReadonlyArray<SchemaAST.AST>,
): Array<SchemaAST.AST> {
  const out = [...failures];
  const add = (ast: SchemaAST.AST) => {
    if (SchemaAST.isNever(ast)) return;
    const inline =
      ast.annotations === undefined &&
      ast.checks === undefined &&
      ast.encoding === undefined &&
      !exported.has(ast);
    if (SchemaAST.isUnion(ast) && inline && ast.options?.mode !== "oneOf") ast.types.forEach(add);
    else if (!out.includes(ast)) out.push(ast);
  };
  asts.forEach(add);
  return out;
}

const unionOf = (asts: ReadonlyArray<SchemaAST.AST>): SchemaAST.AST =>
  asts.length === 1 ? asts[0]! : Schema.Union(asts.map((ast) => Schema.make(ast))).ast;

const encodedSide = (ast: SchemaAST.AST) =>
  JSON.stringify(
    SchemaRepresentation.toJsonMultiDocument(SchemaRepresentation.toRepresentations([ast])),
  );
// `Schema.Defect()`, with any options, encodes to any JSON value.
const ANY_JSON = encodedSide(Schema.Defect().ast);

const isVoid = (ast: SchemaAST.AST) => SchemaAST.isVoid(ast) || SchemaAST.isUndefined(ast);

function isObject(value: unknown): value is Record<string, unknown> {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

function describe(value: unknown): string {
  if (typeof value === "number") return `the number ${value}`;
  if (typeof value !== "object" || value === null) return `a ${typeof value}`;
  const name = Object.getPrototypeOf(value)?.constructor?.name;
  return name && name !== "Object"
    ? `a ${name}`
    : "an object holding values that are not constants";
}

/**
 * One document for every schema item. Each exported schema becomes a named reference, so a
 * schema used inside another one points at it instead of being copied.
 */
function toDocument(
  schemas: ReadonlyArray<{ readonly name: string; readonly schema: Schema.Top }>,
  unnamed: ReadonlyArray<SchemaAST.AST>,
): {
  readonly representations: ReadonlyArray<unknown>;
  readonly references: Record<string, unknown>;
} {
  const recorded = wireForm();
  const [first, ...rest] = [...schemas.map((entry) => entry.schema.ast), ...unnamed].map(recorded);
  if (first === undefined) return { representations: [], references: {} };
  const exported = new Map<SchemaAST.AST, string>();
  for (const { name, schema } of schemas) {
    const ast = recorded(schema.ast);
    if (ownsNode(ast) && !exported.has(ast)) exported.set(ast, name);
  }
  // A struct that renames its keys (`Schema.encodeKeys`) reaches the wire as a struct of its own,
  // where a schema that holds it references it: that struct takes the export's name too.
  for (const { name, schema } of schemas) {
    const end = renamedStruct(recorded(schema.ast));
    if (end !== undefined && !exported.has(end)) exported.set(end, name);
  }
  const document = SchemaRepresentation.toRepresentations([first, ...rest], {
    referencePolicy: ({ ast, identifier }) => identifier ?? exported.get(ast),
  });
  return SchemaRepresentation.toJsonMultiDocument(document) as {
    representations: Array<unknown>;
    references: Record<string, unknown>;
  };
}

/** The keys of `broken` that `root` reaches, other than itself. */
function brokenReached(
  root: SchemaAST.AST,
  broken: ReadonlyMap<SchemaAST.AST, unknown>,
): Array<SchemaAST.AST> {
  const found: Array<SchemaAST.AST> = [];
  const seen = new Set<unknown>();
  const visit = (value: unknown): void => {
    if (typeof value !== "object" || value === null || seen.has(value)) return;
    seen.add(value);
    if (value !== root && broken.has(value as SchemaAST.AST)) found.push(value as SchemaAST.AST);
    for (const [key, child] of Object.entries(value)) if (key !== "annotations") visit(child);
  };
  visit(root);
  return found;
}

/**
 * Why Effect cannot write a schema's document, if it cannot. A filter made from a JavaScript
 * function has no representation, so neither has any schema that uses it.
 */
function jsonProblem(schema: Schema.Top): string | undefined {
  let ast: SchemaAST.AST;
  try {
    ast = wireForm()(schema.ast);
  } catch (error) {
    return error instanceof Error ? error.message : String(error);
  }
  try {
    SchemaRepresentation.toJsonMultiDocument(SchemaRepresentation.toRepresentations([ast]));
    return undefined;
  } catch (error) {
    const text = error instanceof Error ? error.message : String(error);
    const at = /at (\[.*\])/.exec(text)?.[1] ?? "";
    if (/\["checks"\]\[\d+\]\["representation"\]/.test(at)) {
      const where = [...at.matchAll(/\["([^"]+)"\]/g)]
        .map((match) => match[1]!)
        .filter(
          (key) =>
            ![
              "representations",
              "references",
              "checks",
              "representation",
              "propertySignatures",
              "type",
              "name",
              "value",
            ].includes(key),
        );
      return `uses a JavaScript filter function${where.length > 0 ? ` (in ${where.join(".")})` : ""}`;
    }
    if (at.endsWith('["representation"]'))
      return "encodes through a custom declaration (`Schema.declare`) with no JSON form, so Rust cannot know its wire form. Fix: give it a `toCodecJson` annotation, or encode it with Schema's built-in transformations";
    return `has no Effect schema document: ${text.split("\n")[0]}`;
  }
}

// Effect's bare keywords (`Schema.String`, ...) are shared by every schema built on them.
const KEYWORDS = new Set([
  "String",
  "Number",
  "Boolean",
  "BigInt",
  "Symbol",
  "Unknown",
  "Any",
  "Never",
  "Null",
  "Undefined",
  "Void",
  "ObjectKeyword",
]);

// The schemas Effect itself exports, such as `Schema.String` and `Schema.NumberFromString`.
const BUILT_IN = new Set<unknown>(Object.values(Schema).filter(Schema.isSchema));

/**
 * Whether naming a reference after this export names only it. `toRepresentations` keys references
 * by the encoded end of a schema, which a transformation shares with whatever it decodes from,
 * and a bare keyword shares with every schema.
 */
/** The struct a transformed struct is written as on the wire, as `toRepresentations` keys it. */
function renamedStruct(ast: SchemaAST.AST): SchemaAST.AST | undefined {
  if (ast._tag !== "Objects" || ast.encoding === undefined) return undefined;
  let end = ast;
  while (end.encoding !== undefined) end = end.encoding[end.encoding.length - 1]!.to;
  // Effect 4.2.0 keeps `getContextOwner` out of its published types; rsfx pins that version.
  const owner = (
    SchemaAST as typeof SchemaAST & { getContextOwner(ast: SchemaAST.AST): SchemaAST.AST }
  ).getContextOwner(end);
  return owner._tag === "Objects" && ownsNode(owner) ? owner : undefined;
}

function ownsNode(ast: SchemaAST.AST): boolean {
  if (ast.encoding !== undefined) return false;
  return !(KEYWORDS.has(ast._tag) && ast.checks === undefined && ast.annotations === undefined);
}

function reachability(graph: ReadonlyMap<string, ReadonlyArray<string>>) {
  const memo = new Map<string, Set<string>>();
  const reachable = (from: string): Set<string> => {
    let seen = memo.get(from);
    if (seen) return seen;
    seen = new Set();
    memo.set(from, seen);
    const stack = [...(graph.get(from) ?? [])];
    while (stack.length > 0) {
      const next = stack.pop()!;
      if (seen.has(next)) continue;
      seen.add(next);
      stack.push(...(graph.get(next) ?? []));
    }
    return seen;
  };
  return (from: string, to: string) => reachable(from).has(to);
}

/**
 * The TypeScript files of the configured packages that their exports reach. Only esbuild runs
 * here; other packages stay external so nothing outside the packages is read.
 */
async function firstPartyFiles(
  entries: ReadonlyArray<string>,
  packages: ReadonlyArray<PackageInfo>,
): Promise<Array<string>> {
  const result = await build({
    entryPoints: [...entries],
    bundle: true,
    write: false,
    metafile: true,
    packages: "external",
    platform: "node",
    format: "esm",
    logLevel: "silent",
    outdir: "rsfx-discover",
    absWorkingDir: process.cwd(),
  });
  const files = new Set(entries);
  for (const input of Object.keys(result.metafile.inputs)) {
    const path = resolve(process.cwd(), input);
    if (SOURCE.test(path) && packages.some((pkg) => path.startsWith(pkg.dir + sep)))
      files.add(path);
  }
  return [...files].sort();
}

function readPackage(dir: string, watched: Set<string>): PackageInfo {
  const path = join(dir, "package.json");
  if (!existsSync(path)) throw new Error(`${dir} has no package.json`);
  const json = JSON.parse(readFileSync(path, "utf8")) as {
    name?: string;
    exports?: unknown;
    main?: string;
  };
  if (!json.name) throw new Error(`${path} has no "name"`);
  const exports: Record<string, string> = {};
  const map = exportMap(json.exports ?? json.main);
  for (const [subpath, target] of Object.entries(map)) {
    const file = pickTarget(target);
    if (file === undefined) continue;
    if (subpath.includes("*")) {
      for (const [match, path] of expandPattern(dir, file, watched))
        exports[subpath.replace("*", match)] = path;
    } else if (SOURCE.test(file) && !NOT_SOURCE.test(file) && existsSync(join(dir, file))) {
      exports[subpath] = normalize(file);
    }
  }
  return { name: json.name, dir, exports };
}

function exportMap(exports: unknown): Record<string, unknown> {
  if (typeof exports === "string" || Array.isArray(exports)) return { ".": exports };
  if (!isObject(exports)) return {};
  return Object.keys(exports).every((key) => key.startsWith(".")) ? exports : { ".": exports };
}

/** The file an export target resolves to, preferring TypeScript sources as `CONDITIONS` reads. */
function pickTarget(target: unknown): string | undefined {
  if (typeof target === "string") return target;
  if (Array.isArray(target)) return target.map(pickTarget).find((file) => file !== undefined);
  if (!isObject(target)) return undefined;
  let fallback: string | undefined;
  for (const [condition, value] of Object.entries(target)) {
    if (!CONDITIONS.has(condition)) continue;
    const file = pickTarget(value);
    if (file === undefined) continue;
    if (SOURCE.test(file) && !NOT_SOURCE.test(file)) return file;
    fallback ??= file;
  }
  return fallback;
}

/**
 * Files an export pattern such as `./src/*.ts` matches, with what `*` stands for. Adds each
 * directory it reads to `watched`, except one holding `node_modules`, which cargo would rescan
 * whole on every build.
 */
function expandPattern(
  dir: string,
  pattern: string,
  watched: Set<string>,
): Array<readonly [string, string]> {
  const [prefix, suffix] = normalize(pattern).split("*") as [string, string];
  const out: Array<readonly [string, string]> = [];
  const walk = (relativeDir: string) => {
    const absolute = join(dir, relativeDir);
    if (!existsSync(absolute)) return;
    const names = readdirSync(absolute);
    if (!names.includes("node_modules")) watched.add(absolute);
    for (const name of names) {
      if (name === "node_modules") continue;
      const path = relativeDir ? `${relativeDir}/${name}` : name;
      if (statSync(join(dir, path)).isDirectory()) walk(path);
      else if (
        path.startsWith(prefix) &&
        path.endsWith(suffix) &&
        SOURCE.test(path) &&
        !NOT_SOURCE.test(path)
      )
        out.push([path.slice(prefix.length, path.length - suffix.length), path]);
    }
  };
  walk(dirname(`${prefix}x`) === "." ? "" : dirname(`${prefix}x`));
  return out;
}

function normalize(file: string): string {
  return file.replace(/^\.\//, "");
}

function packageRoot(file: string): string {
  let dir = dirname(file);
  while (!existsSync(join(dir, "package.json")) && dirname(dir) !== dir) dir = dirname(dir);
  return dir;
}
