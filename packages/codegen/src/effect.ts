// What rsfx reads of Effect that Effect's public types do not promise. It is all here, so an
// Effect upgrade that moves any of it fails by name instead of importing contracts wrongly.

import { Predicate, Schema, SchemaAST } from "effect";
import type { HttpApi, HttpApiGroup, HttpApiSchema } from "effect/http-api";
import type { Workflow } from "effect/workflow";

/** `module` with the functions Effect marks `@internal`, which are gone from its types. */
function withInternals<Internals>() {
  return <Module extends object>(
    path: string,
    module: Module,
    names: ReadonlyArray<keyof Internals & string>,
  ): Module & Internals => {
    const missing = names.filter((name) => !Predicate.isFunction(Reflect.get(module, name)));
    if (missing.length > 0)
      throw new Error(
        `the installed Effect has no \`${missing.map((name) => `${path}.${name}`).join("`, `")}\`, which @rsfx/codegen needs. Fix: install the \`effect\` version in @rsfx/codegen's peerDependencies`,
      );
    return module as Module & Internals;
  };
}

interface AstInternals {
  annotate<A extends SchemaAST.AST>(ast: A, annotations: Schema.Annotations.Annotations): A;
  replaceEncoding<A extends SchemaAST.AST>(
    ast: A,
    encoding: ReadonlyArray<SchemaAST.Link> | undefined,
  ): A;
  replaceContext<A extends SchemaAST.AST>(ast: A, context: SchemaAST.Context | undefined): A;
  getContextOwner(ast: SchemaAST.AST): SchemaAST.AST;
}

export const Ast = withInternals<AstInternals>()("SchemaAST", SchemaAST, [
  "annotate",
  "replaceEncoding",
  "replaceContext",
  "getContextOwner",
]);

type Recur = (f: (ast: SchemaAST.AST) => SchemaAST.AST) => SchemaAST.AST;

withInternals<{ recur: Recur }>()("SchemaAST.Objects", Schema.Struct({}).ast, ["recur"]);

/** `ast` with `f` applied to its children. A node with none has no `recur`. */
export const mapChildren = (
  ast: SchemaAST.AST,
  f: (ast: SchemaAST.AST) => SchemaAST.AST,
): SchemaAST.AST => (ast as { readonly recur?: Recur }).recur?.(f) ?? ast;

interface HttpApiSchemaInternals {
  isStreamSchema(value: unknown): boolean;
  isStreamUint8Array(value: unknown): value is HttpApiSchema.StreamUint8Array;
  isUpgrade(value: unknown): boolean;
  getStatusSuccessSchema(schema: Schema.Top): number;
  getStatusErrorSchema(schema: Schema.Top): number;
}

export type HttpApiModule = typeof import("effect/http-api");

export const httpApiSchema = (http: HttpApiModule) =>
  withInternals<HttpApiSchemaInternals>()("HttpApiSchema", http.HttpApiSchema, [
    "isStreamSchema",
    "isStreamUint8Array",
    "isUpgrade",
    "getStatusSuccessSchema",
    "getStatusErrorSchema",
  ]);

// The ids Effect's own guards check. Importing the guards loads `effect/http-api` and
// `effect/workflow` on every run.
export const isHttpApi = (value: unknown): value is HttpApi.Top =>
  Predicate.hasProperty(value, "~effect/http-api/HttpApi");

export const isHttpApiGroup = (value: unknown): value is HttpApiGroup.Top =>
  Predicate.hasProperty(value, "~effect/http-api/HttpApiGroup");

export const isWorkflow = (value: unknown): value is Workflow.AnyWithProps =>
  Predicate.hasProperty(value, "~effect/workflow/Workflow");
