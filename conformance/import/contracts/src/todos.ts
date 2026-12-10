import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";
import { TodoId, UserId } from "./ids.ts";

export const TODO_TITLE_MAX = 120;

export const TodoLimits = {
  titleMax: TODO_TITLE_MAX,
  maxTags: 8,
  priorities: ["low", "normal", "high"],
} as const;

// No Rust type holds `null`; `index.ts` re-exports it, and that re-export must not break the build.
export const TODO_DEFAULTS = { title: "", dueAt: null } as const;

export const TodoPriority = Schema.Literals(TodoLimits.priorities);

export class Todo extends Schema.Class<Todo>("Todo")({
  id: TodoId,
  title: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(TODO_TITLE_MAX)),
  completed: Schema.Boolean,
  priority: TodoPriority,
  assignee: Schema.NullOr(UserId),
  notes: Schema.optionalKey(Schema.String),
  dueAt: Schema.optional(Schema.DateTimeUtc),
  tags: Schema.Array(Schema.String).check(Schema.isMaxLength(TodoLimits.maxTags)),
}) {}

export const TodoEvent = Schema.Union([
  Schema.Struct({ type: Schema.Literal("created"), todo: Todo }),
  Schema.Struct({ type: Schema.Literal("completed"), id: TodoId, at: Schema.DateTimeUtc }),
  Schema.Struct({ type: Schema.Literal("deleted"), id: TodoId }),
]);

export class TodoNotFound extends Schema.TaggedError<TodoNotFound>()("TodoNotFound", {
  id: TodoId,
}) {}

// A JavaScript filter: Rust cannot run it, so importing it must fail loudly.
export const NonBlank = Schema.String.check(
  Schema.makeFilter((value: string) => value.trim().length > 0, { expected: "a non-blank string" }),
);

export const slugify = (title: string) => title.toLowerCase().replace(/\s+/g, "-");

export const TodoRpcs = RpcGroup.make(
  Rpc.make("GetTodo", { payload: { id: TodoId }, success: Todo, error: TodoNotFound }),
  Rpc.make("ListTodos", { success: Schema.Array(Todo) }),
);
