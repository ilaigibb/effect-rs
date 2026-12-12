/**
 * @title A workflow contract
 *
 * The workflow and the RPC group `WorkflowProxy` makes of it, written once in TypeScript. A
 * TypeScript app calls the group whether Effect's engine or Rust's runs the workflow.
 */
import { Schema } from "effect";
import { Workflow, WorkflowProxy } from "effect/workflow";

export class PaymentDeclined extends Schema.TaggedError<PaymentDeclined>()("PaymentDeclined", {
  reason: Schema.String,
}) {}

export const ProcessOrder = Workflow.make("ProcessOrder", {
  payload: { orderId: Schema.String, amount: Schema.Int },
  success: Schema.String,
  error: PaymentDeclined,
  idempotencyKey: ({ orderId }) => orderId,
});

// `ProcessOrder`, `ProcessOrderDiscard` and `ProcessOrderResume`.
export const OrderRpcs = WorkflowProxy.toRpcGroup([ProcessOrder]);
