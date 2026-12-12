import { Schema } from "effect";

export const TodoId = Schema.String.check(Schema.isUUID()).pipe(Schema.brand("TodoId"));
export const UserId = Schema.String.check(Schema.isMinLength(1)).pipe(Schema.brand("UserId"));
// The same object as ticker.ts's `TickerName`, in a file that does not import it.
export const Revision = Schema.String;
