// Two durable workflows and the RPC group `WorkflowProxy` makes of them. Their Rust half is
// crates/orders; orders.test.ts drives it and Effect's own engine alike.
import * as Schema from "effect/Schema";
import * as Workflow from "effect/workflow/Workflow";
import * as WorkflowProxy from "effect/workflow/WorkflowProxy";

export class PaymentDeclined extends Schema.TaggedError<PaymentDeclined>()("PaymentDeclined", {
  reason: Schema.String,
}) {}

export class CarrierDown extends Schema.TaggedError<CarrierDown>()("CarrierDown", {}) {}

export const ProcessOrder = Workflow.make("ProcessOrder", {
  payload: { orderId: Schema.String, amount: Schema.Int },
  success: Schema.String,
  error: PaymentDeclined,
  idempotencyKey: ({ orderId }) => orderId,
});

// The carrier is down the first time each order ships: the run suspends, and `resume` ships it.
export const ShipOrder = Workflow.make("ShipOrder", {
  payload: { orderId: Schema.String },
  success: Schema.String,
  error: CarrierDown,
  idempotencyKey: ({ orderId }) => orderId,
}).annotate(Workflow.SuspendOnFailure, true);

export const OrderRpcs = WorkflowProxy.toRpcGroup([ProcessOrder, ShipOrder]);
