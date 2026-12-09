// TypeScript contracts the TS -> Rust test generates Rust for. One of each schema form we support.

import { type Option, type Redacted, Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";

export const UserId = Schema.String.check(Schema.isUUID())
  .pipe(Schema.brand("UserId"))
  .annotate({ identifier: "UserId" });

export class User extends Schema.Class<User>("User")({
  id: UserId,
  name: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(64)),
  email: Schema.String.check(Schema.isPattern(/^[^@\s]+@[^@\s]+$/)),
  age: Schema.Int,
  level: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 255 })),
  karma: Schema.Number,
  ratio: Schema.Finite,
  tags: Schema.Array(Schema.String.check(Schema.isTrimmed(), Schema.isMinLength(1))),
  bio: Schema.optional(Schema.String),
  avatar: Schema.optionalKey(Schema.String),
  manager: Schema.NullOr(UserId),
  lastSeen: Schema.optional(Schema.NullOr(Schema.DateTimeUtc)),
  createdAt: Schema.DateTimeUtc,
  role: Schema.Literals(["admin", "member", "guest"]),
}) {}

export class UserNotFound extends Schema.TaggedError<UserNotFound>()("UserNotFound", {
  id: UserId,
}) {}

export const Shape = Schema.Union([
  Schema.TaggedStruct("Circle", { radius: Schema.Number.check(Schema.isGreaterThan(0)) }),
  Schema.TaggedStruct("Rect", { width: Schema.Number, height: Schema.Number }),
  Schema.TaggedStruct("Empty", {}),
]);

export const Event = Schema.Union([
  Schema.Struct({ type: Schema.Literal("created"), user: User }),
  Schema.Struct({
    type: Schema.Literal("deleted"),
    id: UserId,
    reason: Schema.optional(Schema.String),
  }),
]);

export const Scalar = Schema.Union([Schema.String, Schema.Number, Schema.Boolean, Schema.Null]);
export const Scores = Schema.Record(
  Schema.String,
  Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
);
export const Point = Schema.Tuple([Schema.Number, Schema.Number]);
export const Tags = Schema.NonEmptyArray(Schema.String);
export const Blob = Schema.Struct({
  data: Schema.Uint8Array,
  size: Schema.BigInt,
  checksum: Schema.optional(Schema.String.check(Schema.isBase64())),
});
export const Settings = Schema.Struct({
  theme: Schema.Option(Schema.Literals(["dark", "light"])),
  token: Schema.Redacted(Schema.String),
  extra: Schema.Unknown,
  raw: Schema.Json,
});
export const Port = Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: 65535 }));
export const Slug = Schema.String.check(
  Schema.isPattern(/^[a-z0-9]+(?:-[a-z0-9]+)*$/),
  Schema.isMaxLength(40),
);

interface Category {
  readonly name: string;
  readonly children: ReadonlyArray<Category>;
}
export const Category = Schema.Struct({
  name: Schema.String,
  children: Schema.Array(Schema.suspend((): Schema.Codec<Category> => Category)),
}).annotate({ identifier: "Category" });

export const Users = RpcGroup.make(
  Rpc.make("GetUser", { payload: { id: UserId }, success: User, error: UserNotFound }),
  Rpc.make("ListUsers", {
    payload: {
      limit: Schema.optional(Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 100 }))),
    },
    success: Schema.Array(User),
  }),
);

// Shapes the generator once got wrong: an integer union member, fields named like the codec's
// locals, `null` kept apart from a missing key, and numbers mixed into a tuple.
export const Edge = Schema.Union([
  Schema.Struct({ kind: Schema.Literal("box"), object: Schema.String, json: Schema.Number }),
  Schema.Struct({
    kind: Schema.Literal("count"),
    value: Schema.Union([Schema.Int, Schema.String]),
  }),
]);
export const Optionals = Schema.Struct({
  note: Schema.optionalKey(Schema.NullOr(Schema.String)),
  score: Schema.optional(Schema.NullOr(Schema.Number)),
  pair: Schema.Tuple([Schema.Number, Schema.String]),
});

// Named tagged members whose fields overlap: a `Held` value fits `Missing`'s fields, so only the
// tag can pick it.
export class Missing extends Schema.TaggedError<Missing>()("Missing", { id: Schema.String }) {}
export class Held extends Schema.TaggedError<Held>()("Held", {
  id: Schema.String,
  until: Schema.String,
}) {}
export const Failures = Schema.Union([Missing, Held]);

// Not a tagged union (one member's `kind` is itself a union), so members are tried in order and
// only `kind` keeps a `simlock` value out of the `eas` member.
export const Hosts = Schema.Union([
  Schema.Struct({ kind: Schema.Literals(["local", "ssh"]), id: Schema.String }),
  Schema.Struct({ kind: Schema.Literal("eas"), id: Schema.String }),
  Schema.Struct({ kind: Schema.Literal("simlock"), id: Schema.String }),
]);

// Also untagged: only the absent `result` key keeps an error response out of the first member,
// whose `result` would accept `null`.
export const RpcResponse = Schema.Union([
  Schema.Struct({ id: Schema.Number, result: Schema.NullOr(Schema.String) }),
  Schema.Struct({ id: Schema.Number, error: Schema.Struct({ code: Schema.Number }) }),
]);

// Recursive through a container Rust holds inline, Option, Redacted or a union member, so the
// recursion needs a box to have a size.
interface Chain {
  readonly label: string;
  readonly next: Option.Option<Chain>;
}
export const Chain = Schema.Struct({
  label: Schema.String,
  next: Schema.Option(Schema.suspend((): Schema.Codec<Chain> => Chain)),
});
interface Vault {
  readonly name: string;
  readonly inner: Redacted.Redacted<Vault> | null;
}
export const Vault = Schema.Struct({
  name: Schema.String,
  inner: Schema.NullOr(Schema.Redacted(Schema.suspend((): Schema.Codec<Vault> => Vault))),
});
interface Branch {
  readonly value: number;
  readonly child: string | Branch;
}
export const Branch = Schema.Struct({
  value: Schema.Number,
  child: Schema.Union([Schema.String, Schema.suspend((): Schema.Codec<Branch> => Branch)]),
});
