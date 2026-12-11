/**
 * @title Importing the Rust type into a contract
 *
 * The file the test wrote holds plain Effect schemas, so a contract imports and re-exports them
 * like any other module. Everything on the wire then lives in the contracts package.
 */
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";
import { UserStatus } from "./fixtures/presence.ts";

export { UserId, UserStatus } from "./fixtures/presence.ts";

export const FriendRpcs = RpcGroup.make(
  Rpc.make("ListFriends", { success: Schema.Array(UserStatus) }),
);
