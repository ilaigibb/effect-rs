// rsfx::workflow against real Effect: a client of `WorkflowProxy`'s RPCs gets the same answers,
// errors and execution ids from a Rust engine as from Effect's own.

import { spawnSync } from "node:child_process";
import { join } from "node:path";
import { NodeServices } from "@effect/platform-node";
import { RustProgram } from "@rsfx/vitest";
import { Effect, Layer, Schema, type Scope } from "effect";
import { type RpcClient, type RpcClientError, RpcTest } from "effect/rpc";
import { Activity, WorkflowEngine, WorkflowProxyServer } from "effect/workflow";
import { beforeAll, describe, expect, it } from "vite-plus/test";
import {
  CarrierDown,
  OrderRpcs,
  PaymentDeclined,
  ProcessOrder,
  ShipOrder,
} from "./contracts/src/orders.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const env = { ...process.env, CARGO_BUILD_JOBS: process.env.CARGO_BUILD_JOBS ?? "2" };

beforeAll(() => {
  const build = spawnSync("cargo", ["build", "-p", "orders"], {
    cwd: workspace,
    env,
    encoding: "utf8",
  });
  if (build.status !== 0) throw new Error(build.stderr);
}, 900_000);

const run = <A, E>(effect: Effect.Effect<A, E, NodeServices.NodeServices | Scope.Scope>) =>
  Effect.runPromise(effect.pipe(Effect.scoped, Effect.provide(NodeServices.layer)));

/** crates/orders's Effect twin, on Effect's in-memory engine. */
const OrdersHandlers = Layer.unwrap(
  Effect.sync(() => {
    const shipped = new Set<string>();
    const workflows = Layer.mergeAll(
      ProcessOrder.toLayer(({ orderId, amount }) =>
        Activity.make({
          name: "charge",
          success: Schema.String,
          error: PaymentDeclined,
          execute:
            amount > 0
              ? Effect.succeed(`paid ${orderId}`)
              : Effect.fail(new PaymentDeclined({ reason: "nothing to charge" })),
        }),
      ),
      ShipOrder.toLayer(({ orderId }) =>
        Activity.make({
          name: "ship",
          success: Schema.String,
          error: CarrierDown,
          execute: Effect.suspend(() => {
            if (shipped.has(orderId)) return Effect.succeed(`shipped ${orderId}`);
            shipped.add(orderId);
            return Effect.fail(new CarrierDown());
          }),
        }),
      ),
    );
    return WorkflowProxyServer.layerRpcHandlers([ProcessOrder, ShipOrder]).pipe(
      Layer.provide(workflows),
      Layer.provide(WorkflowEngine.layerMemory),
    );
  }),
);

type Client = RpcClient.FromGroup<typeof OrderRpcs, RpcClientError.RpcClientError>;

const twins: ReadonlyArray<
  readonly [string, Effect.Effect<Client, unknown, NodeServices.NodeServices | Scope.Scope>]
> = [
  [
    "Effect",
    Effect.gen(function* () {
      const handlers = yield* Layer.build(OrdersHandlers);
      return yield* Effect.provideContext(RpcTest.makeClient(OrderRpcs), handlers);
    }),
  ],
  [
    "Rust",
    Effect.gen(function* () {
      const program = yield* RustProgram.make({
        command: join(workspace, "target", "debug", `orders${exe}`),
      });
      return yield* program.client(OrderRpcs);
    }),
  ],
];

describe("WorkflowProxy's RPCs run a workflow", () => {
  for (const [name, twin] of twins) {
    it(name, () =>
      run(
        Effect.gen(function* () {
          const client = yield* twin;
          expect(yield* client.ProcessOrder({ orderId: "a", amount: 5 })).toBe("paid a");
          // Executing it again answers the stored result.
          expect(yield* client.ProcessOrder({ orderId: "a", amount: 0 })).toBe("paid a");

          const declined = yield* Effect.flip(client.ProcessOrder({ orderId: "b", amount: 0 }));
          expect(declined).toBeInstanceOf(PaymentDeclined);
          expect(declined).toMatchObject({ reason: "nothing to charge" });

          // `ShipOrder` suspends on its first failure, and `ShipOrderResume` ships it.
          const executionId = yield* client.ShipOrderDiscard({ orderId: "c" });
          expect(executionId).toBe(yield* ShipOrder.executionId({ orderId: "c" }));
          yield* client.ShipOrderResume({ executionId });
          expect(yield* client.ShipOrder({ orderId: "c" })).toBe("shipped c");
        }),
      ),
    );
  }
});
