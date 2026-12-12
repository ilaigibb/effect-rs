// Every way TypeScript imports a package works for a crate, with the crate's real types.
import { DateTime } from "effect";
import Presence, { ServerMessage, type UserStatus } from "presence";
import * as All from "presence";
import { UserId } from "presence/status";
import type { UserStatus as StatusType } from "presence/status";

export const status: UserStatus = {
  user_id: UserId.make("a1B2c3D4"),
  profile_name: null,
  last_update: DateTime.makeUnsafe(0),
};

export const same: StatusType = status;

// @ts-expect-error a Rust `Option<String>` is `string | null`, never a number
export const wrong: UserStatus = { ...status, profile_name: 1 };

export const schemas = [Presence.ServerMessage, ServerMessage, All.UserId] as const;
