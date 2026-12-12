# `rsfx::workflow`

`rsfx::workflow` is `effect/workflow`'s engine in Rust. A TypeScript client of a workflow must not be able to tell it apart from Effect's, so it keeps Effect's model: a run replays the body from the start, each activity returns its stored exit when it has one, and a run either completes or suspends. Read Effect's [`WorkflowEngine.ts`](../../.repos/effect/packages/effect/src/workflow/WorkflowEngine.ts) first. This page records only where Rust differs, and why.

## The model it copies

Effect ships two durable engines. The cluster one shards executions across runners; the Cloudflare one keeps everything for one workflow in one Durable Object's SQLite. rsfx copies the Cloudflare one: one process, one SQLite file, the same four tables (executions, activities, deferreds, clocks) keyed by execution id, and its `resume_pending` column, which stays set while a replay is owed or running. A process that dies mid-run leaves it set, and registering the workflow again replays it.

Execution ids, activity keys (`{name}/{attempt}`), idempotency keys, the `Workflow.Result` and `Exit` JSON, the interrupt signal (`Workflow/InterruptSignal`) and the clock deferreds (`DurableClock/{name}`) are Effect's, byte for byte, so a stored row means the same thing to both.

## Where Rust differs

- **The idempotency key is a function.** `Workflow.make`'s `idempotencyKey` is TypeScript code, which `import!` cannot carry. The Rust side passes the same function to `register`. A different key makes a different execution id, so the two sides must agree.
- **The workflow's context is a handle.** Effect reaches the running instance through the Effect context. Rust has no ambient context, so the body gets a `WorkflowInstance`, and `Activity.make`, `DurableDeferred.await`, `DurableClock.sleep` and `Workflow.withCompensation` are its methods.
- **A wake waits for the run.** Effect's Cloudflare engine interrupts a live run to replay it when a deferred completes. Rust queues the wake and replays once the run suspends, which reaches the same state without interrupting an activity mid-way.
- **Compensations are plain futures.** As in Effect, they run only when the workflow fails, last first, and are rebuilt on replay from stored activity results. They are not activities, so one that a crash cuts short runs again: make them idempotent.
- **Not built yet:** `Activity.retry` (the attempt is always 1), child workflows and their parent links, `Workflow.interruptUnsafe`, and turning off `CaptureDefects` (defects are always captured). Add them when a workflow needs one.
