// State keyed by an id another file defines, as t3code keys its threads by `ThreadId`.
import { Schema } from "effect";
import { TodoId } from "./ids.ts";
import { Todo } from "./todos.ts";

export const TodoIndex = Schema.Record(TodoId, Todo);
