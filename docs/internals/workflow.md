# `rsfx::workflow`

`rsfx::workflow` is `effect/workflow`'s engine in Rust. A TypeScript client of a workflow must not be able to tell it apart from Effect's, so it keeps Effect's model: a run replays the body from the start, each activity returns its stored exit when it has one, and a run either completes or suspends. Read Effect's [`WorkflowEngine.ts`](../../.repos/effect/packages/effect/src/workflow/WorkflowEngine.ts) first. This page records only where Rust differs, and why.

## The model it copies

Effect ships two durable engines. The cluster one shards executions across runners; the Cloudflare one keeps everything for one workflow in one Durable Object's SQLite. rsfx copies the Cloudflare one: one process, one SQLite file, the same four tables (executions, activities, deferreds, clocks) keyed by execution id, and its `resume_pending` column, which stays set while a replay is owed or running. A process that dies mid-run leaves it set, and registering the workflow again replays it.

The Durable Object writes a deferred's exit and the wake it owes in one batch. Here they commit in one transaction, with the clock it fires: two commits would let a stop between them leave a run waiting forever on a deferred that is done. Every clock is durable, as there, since `InMemoryThreshold` is zero.

Execution ids, activity keys (`{name}/{attempt}`), idempotency keys, the `Workflow.Result` and `Exit` JSON, the interrupt signal (`Workflow/InterruptSignal`) and the clock deferreds (`DurableClock/{name}`) are Effect's, byte for byte, so a stored row means the same thing to both.

## Importing a workflow

`import!` of a `Workflow.make` gives its payload type, named after the workflow, with `Workflow` implemented on it. The payload is a named schema, so `WorkflowProxy`'s RPCs wrap that same type and their handlers pass it straight to the engine. A payload that is already an exported schema would need two names, so it fails on use. The impl goes through `rsfx::__workflow!`, which is empty without the `workflow` feature: generated code compiles the same either way, and only a crate that turns the feature on pays for SQLite.

## Where Rust differs

- **The idempotency key is a function.** `Workflow.make`'s `idempotencyKey` is TypeScript code, which `import!` cannot carry. The Rust side passes the same function to `register`. A different key makes a different execution id, so the two sides must agree.
- **The workflow's context is a handle.** Effect reaches the running instance through the Effect context. Rust has no ambient context, so the body gets a `WorkflowInstance`, and `Activity.make`, `DurableDeferred.await`, `DurableClock.sleep` and `Workflow.withCompensation` are its methods.
- **A wake waits for the run.** Effect's Cloudflare engine interrupts a live run to replay it when a deferred completes. Rust queues the wake and replays once the run suspends, which reaches the same state without interrupting an activity mid-way. Once the wake a run waits for has come, the run suspends before it starts another activity, so a deadline beside a loop of activities ends it. The activity in progress always finishes first, so a deadline beside one long activity waits for that one.
- **Compensations are plain futures.** As in Effect, they run only when the workflow fails, last first, and are rebuilt on replay from stored activity results. As in Effect, they run before the result is saved, so a crash while they run runs them all again on replay: make them idempotent. As in Effect, a compensation that dies is part of the failure, which is final.
- **An unsafe interrupt drops the step in progress.** `interrupt_unsafe` ends the run in progress at once: the activities it is in store no result, so only activities stored before the cut have compensations. A step that makes something must therefore have its compensation registered before it runs. The cut lands under the lock that queues the interrupt's wake, only when that call stored the signal, so a repeat never cuts the replay that compensates.
- **A storage error stops the run, not the workflow.** Effect retries a failing store, then dies, and the defect becomes the result. Here a run whose own read or write fails saves nothing and replays after a backoff, and on restart, since `resume_pending` is still set, so a busy database never ends a workflow for good. `CaptureDefects: false` takes the same path for a defect, as Effect fails the run without a result, but waits for a `resume` or a restart.
- **An extension with no Effect counterpart: `SuspendOnCompensationFailure`.** `@rsfx/effect`'s `WorkflowAnnotations.SuspendOnCompensationFailure` is a normal Effect annotation key, which Effect's engines ignore and `import!` carries like any other. With it, a compensation that dies saves no result: the run shows as a failure suspension, and a resume or another interrupt runs every compensation again, so a cleanup that failed is not final. Effect's answer is a compensation that cannot fail, so retry inside the compensation first; this is for a cleanup that still fails.
- **Not built yet:** child workflows and their parent links. Add them when a workflow needs one.
