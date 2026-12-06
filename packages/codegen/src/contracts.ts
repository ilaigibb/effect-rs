// Finds the schemas a module exposes: exported schemas, and every payload, success and error
// schema inside exported RPC groups and HTTP APIs.

import { Schema } from "effect";

export interface NamedSchema {
  readonly name: string;
  readonly schema: Schema.Top;
}

// Effect's contract values (RpcGroup, Rpc, Schema classes) are often functions with properties.
const isRecord = (value: unknown): value is Record<string, unknown> =>
  (typeof value === "object" && value !== null) || typeof value === "function";

/** A schema with values to send: `Schema.Never` (an RPC without errors) has none. */
const asSchema = (value: unknown): Schema.Top | undefined =>
  Schema.isSchema(value) && value.ast._tag !== "Never" ? value : undefined;

/** A stream RPC's success schema carries its element and error schemas. */
function streamParts(schema: Schema.Top): ReadonlyArray<readonly [string, Schema.Top]> | undefined {
  const stream = schema as unknown as Record<string, unknown>;
  const success = asSchema(stream.success);
  const error = asSchema(stream.error);
  if (
    success === undefined ||
    error === undefined ||
    !Object.getOwnPropertySymbols(stream).some((symbol) => String(symbol).includes("Stream"))
  ) {
    return undefined;
  }
  return [
    ["streamSuccess", success],
    ["streamError", error],
  ];
}

function rpcGroupSchemas(
  name: string,
  value: Record<string, unknown>,
): Array<NamedSchema> | undefined {
  const requests = value.requests;
  if (!(requests instanceof Map)) return undefined;
  const out: Array<NamedSchema> = [];
  for (const [tag, rpc] of requests) {
    if (!isRecord(rpc)) continue;
    for (const part of ["payload", "success", "error"] as const) {
      const schema = asSchema(rpc[`${part}Schema`]);
      if (schema === undefined) continue;
      const stream = part === "success" ? streamParts(schema) : undefined;
      if (stream) {
        for (const [streamPart, streamSchema] of stream)
          out.push({ name: `${name}.${tag}.${streamPart}`, schema: streamSchema });
      } else {
        out.push({ name: `${name}.${tag}.${part}`, schema });
      }
    }
  }
  return out;
}

function endpointSchemas(name: string, endpoint: Record<string, unknown>): Array<NamedSchema> {
  const out: Array<NamedSchema> = [];
  for (const part of ["params", "query", "headers"] as const) {
    const schema = asSchema(endpoint[part]);
    if (schema) out.push({ name: `${name}.${part}`, schema });
  }
  if (endpoint.payload instanceof Map) {
    let index = 0;
    for (const entry of endpoint.payload.values()) {
      for (const schema of isRecord(entry) && Array.isArray(entry.schemas) ? entry.schemas : []) {
        if (Schema.isSchema(schema)) out.push({ name: `${name}.payload${index++}`, schema });
      }
    }
  }
  for (const part of ["success", "error"] as const) {
    const set = endpoint[part];
    if (!(set instanceof Set)) continue;
    let index = 0;
    for (const schema of set)
      if (Schema.isSchema(schema)) out.push({ name: `${name}.${part}${index++}`, schema });
  }
  return out;
}

function httpGroupSchemas(
  name: string,
  value: Record<string, unknown>,
): Array<NamedSchema> | undefined {
  if (!isRecord(value.endpoints) || Schema.isSchema(value)) return undefined;
  return Object.entries(value.endpoints).flatMap(([key, endpoint]) =>
    isRecord(endpoint) ? endpointSchemas(`${name}.${key}`, endpoint) : [],
  );
}

function httpApiSchemas(
  name: string,
  value: Record<string, unknown>,
): Array<NamedSchema> | undefined {
  if (!isRecord(value.groups) || Schema.isSchema(value)) return undefined;
  return Object.entries(value.groups).flatMap(([key, group]) =>
    isRecord(group) ? (httpGroupSchemas(`${name}.${key}`, group) ?? []) : [],
  );
}

/** Every schema reachable from a module's exports, each schema object once. */
export function collectSchemas(exports: Record<string, unknown>): Array<NamedSchema> {
  const seen = new Set<unknown>();
  const out: Array<NamedSchema> = [];
  const add = (entry: NamedSchema) => {
    if (seen.has(entry.schema)) return;
    seen.add(entry.schema);
    out.push(entry);
  };
  for (const [name, value] of Object.entries(exports)) {
    const schema = asSchema(value);
    if (schema) {
      add({ name, schema });
      continue;
    }
    if (!isRecord(value)) continue;
    const record = value;
    for (const entry of rpcGroupSchemas(name, record) ??
      httpApiSchemas(name, record) ??
      httpGroupSchemas(name, record) ??
      []) {
      add(entry);
    }
  }
  return out;
}
