---
title: "Durable workflows with rsfx::workflow"
description: "Run an Effect workflow's steps in Rust, stored in SQLite, so a run a crash stops continues where it was."
---

`rsfx::workflow` is `effect/workflow`'s engine in Rust. Write the workflow once,
with `Workflow.make` in TypeScript, and import it. Rust runs its body and
activities, and keeps every result in SQLite, so a run that a crash or a restart
stops continues where it was the next time the program registers the workflow.
Read Effect's `LLMS.md` on workflows first: the model is the same.

- A run replays the body from the start. An activity that already finished
  returns its stored result instead of running again. One that a crash cut
  short runs again, so give outside services `workflow.idempotency_key(name)`.
- `activity_retry(name, policy, |attempt| ..)` is `Activity.retry`: a `Schedule`
  or `schedule::Options` says when to go again. Attempts and waits are stored, so
  a restart continues with the attempt it was at. Prefer it to `rsfx::retry`
  inside an activity, which starts over.
- `Workflow.SuspendOnFailure` suspends a failed run instead of failing it, and
  `resume` runs the failed step again.
- `with_compensation` undoes a step when the workflow fails, last step first.
  As in Effect, a crash while compensations run runs them all again, so make
  them idempotent.
- `sleep` waits on a durable clock past a restart, and `await_deferred` waits
  until something calls `deferred_done`.
- `interrupt` stops a run at its next activity and runs its compensations.
  `interrupt_unsafe` also ends the activity in progress, without storing it,
  so that step has no compensation: register a compensation before the step
  that makes what it undoes.
- A compensation that panics (`rsfx::die`) is part of the failure, as in
  Effect. rsfx adds `WorkflowAnnotations.SuspendOnCompensationFailure` (from
  `@rsfx/effect`), an annotation with no Effect counterpart: with it, the run
  waits as failed instead, and a resume or another interrupt runs the
  compensations again.
- `RpcServerBuilder::workflow` serves the three RPCs `WorkflowProxy` makes of a
  workflow. `workflow_with` also takes a `BeforeStart`, which can refuse a new
  run with an error the contract gives both the RPC and its `Discard`. A call
  whose run has started joins it without asking. As in Effect's durable engines,
  a `Resume` does nothing for an id of another workflow.
- `runs()` is a `SubscriptionRef` of every live run: running or suspended, and
  the activities it is in.

Turn on the `workflow` feature, which brings `sql-sqlite`:

```toml
[dependencies]
rs-effx = { version = "0.0", features = ["workflow"] }
```

`idempotencyKey` is a TypeScript function, so it cannot cross: pass the same
one to `register`. A different key makes a different execution id, and a
TypeScript caller then reaches another execution. Export a workflow's error as
a schema of its own, such as a `Schema.TaggedError`, and a struct or union it
succeeds with too, so the workflow and its `WorkflowProxy` RPCs return the same
Rust type. A workflow given an exported schema as its payload cannot be
imported: Rust names the payload after the workflow, so give `Workflow.make`
the payload's fields.

Not built yet: child workflows.
