/**
 * @title Importing the crate into a contract
 *
 * The crate is a package of plain Effect schemas, so a contract imports and re-exports them like
 * any other. `rsfx-codegen rust` writes it before tsc runs; `--watch` keeps it current in dev.
 */
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";
import { UserStatus } from "@acme/presence";

export { UserId, UserStatus } from "@acme/presence";

export const FriendRpcs = RpcGroup.make(
  Rpc.make("ListFriends", { success: Schema.Array(UserStatus) }),
);
