// A contract that holds `owner::b::Id`, one of two Rust types named `Id` (crates/owner).
import * as Schema from "effect/Schema";
import { Id as BId } from "owner/b";

export const OwnerBadge = Schema.Struct({ id: BId, label: Schema.String });
