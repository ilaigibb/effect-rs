/**
 * Workflow annotations that rsfx's engine reads and Effect's engines have no counterpart for.
 * Effect's engines ignore an annotation they do not know, so a contract that sets one stays valid
 * Effect. `rsfx::import!` carries each into Rust as it carries `Workflow.CaptureDefects`.
 *
 * @since 0.1.0
 */
import * as Context from "effect/Context";

/**
 * With `true`, a compensation that dies leaves the run suspended as failed instead of complete,
 * and a resume or another interrupt runs every compensation again. By default, as in Effect, the
 * failure is final.
 *
 * @since 0.1.0
 */
export const SuspendOnCompensationFailure = Context.Reference<boolean>(
  "rsfx/workflow/SuspendOnCompensationFailure",
  { defaultValue: () => false },
);
