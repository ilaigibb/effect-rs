// What `src/effect.ts` reads of Effect beyond its public types, against the installed Effect. When
// an upgrade fails here, fix that file first: later failures likely follow from it.

import { Schema, SchemaAST } from "effect";
import * as Http from "effect/http-api";
import { Workflow } from "effect/workflow";
import { describe, expect, it } from "vite-plus/test";
import { Ast, httpApiSchema, isHttpApi, isHttpApiGroup, isWorkflow } from "../src/effect.ts";

const { HttpApi, HttpApiGroup, HttpApiSchema } = Http;

describe("the ids of Effect's contract values", () => {
  // A renamed id fails silently in use: `import!` would call the contract a plain constant.
  const values = {
    api: HttpApi.make("api"),
    group: HttpApiGroup.make("group"),
    workflow: Workflow.make("Workflow", { payload: {}, idempotencyKey: () => "key" }),
  };
  it.each([
    ["isHttpApi", isHttpApi, "api"],
    ["isHttpApiGroup", isHttpApiGroup, "group"],
    ["isWorkflow", isWorkflow, "workflow"],
  ] as const)("%s finds the value Effect makes, and no other", (_, guard, own) => {
    const found = Object.entries(values).filter(([, value]) => guard(value));
    expect(found.map(([name]) => name)).toEqual([own]);
  });
});

describe("Effect's internal functions", () => {
  it("SchemaAST replaces and finds what a transformed schema is written as", () => {
    const { ast } = Schema.NumberFromString;
    const [link] = ast.encoding!;
    expect(Ast.replaceEncoding(ast, undefined).encoding).toBeUndefined();
    expect(Ast.replaceEncoding(Schema.Number.ast, [link!]).encoding).toEqual([link]);
    const optional = Schema.optionalKey(Schema.String).ast;
    expect(SchemaAST.isOptional(optional)).toBe(true);
    expect(SchemaAST.isOptional(Ast.replaceContext(optional, undefined))).toBe(false);
    const struct = Schema.Struct({ id: Schema.String }).ast;
    expect(Ast.getContextOwner(Ast.replaceContext(struct, optional.context))).toBe(struct);
  });

  it("HttpApiSchema tells streams and upgrades apart and reads statuses", () => {
    const Internal = httpApiSchema(Http);
    const bytes = HttpApiSchema.StreamUint8Array();
    expect(Internal.isStreamSchema(bytes)).toBe(true);
    expect(Internal.isStreamUint8Array(bytes)).toBe(true);
    expect(Internal.isStreamSchema(Schema.String)).toBe(false);
    expect(Internal.isUpgrade(HttpApiSchema.Upgrade({ protocol: "echo" }))).toBe(true);
    expect(Internal.isUpgrade(Schema.String)).toBe(false);
    expect(Internal.getStatusSuccessSchema(Schema.String)).toBe(200);
    expect(Internal.getStatusErrorSchema(Schema.String)).toBe(500);
    const teapot = Schema.String.pipe(HttpApiSchema.status(418));
    expect(Internal.getStatusSuccessSchema(teapot)).toBe(418);
    expect(Internal.getStatusErrorSchema(teapot)).toBe(418);
  });

  it("a missing one is named, with the fix", () => {
    const { isUpgrade: _, ...rest } = HttpApiSchema as typeof HttpApiSchema & {
      isUpgrade: unknown;
    };
    expect(() => httpApiSchema({ ...Http, HttpApiSchema: rest as never })).toThrow(
      "the installed Effect has no `HttpApiSchema.isUpgrade`, which @rsfx/codegen needs. Fix: install",
    );
  });
});
