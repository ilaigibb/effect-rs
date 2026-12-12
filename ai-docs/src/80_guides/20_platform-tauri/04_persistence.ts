/**
 * @title A cache in the app's Rust
 *
 * `TauriPersistence.layerMemory` is Effect's `Persistence` with its stores in the app's Rust
 * memory, not the page's. `RequestResolver.persisted` works on it unchanged, the cache outlives
 * the webview (an app that destroys it on minimize finds its answers when it opens again), and
 * the app's Rust reads and writes the same entries by store id and primary key. Entries expire on
 * the page's `Clock`. Nothing is written to disk.
 */
import { TauriPersistence } from "@rsfx/platform-tauri";
import { Effect, RequestResolver, Schema } from "effect";
import { Persistable } from "effect/persistence";

class GetProject extends Persistable.Class<{ payload: { id: string } }>()("GetProject", {
  // The key Rust uses too: `store.get_exit("GetProject:AANobbMI")` in the store "projects".
  primaryKey: ({ id }) => `GetProject:${id}`,
  // The project's title.
  success: Schema.String,
}) {}

export const getProject = (id: string) =>
  Effect.gen(function* () {
    // Asks Modrinth, in a real app. A fresh entry in the store answers without asking.
    const resolver = yield* RequestResolver.fromFunction<GetProject>(
      ({ request }) => `Project ${request.id}`,
    ).pipe(RequestResolver.persisted({ storeId: "projects", timeToLive: () => "5 minutes" }));
    return yield* Effect.request(new GetProject({ id }), resolver);
  }).pipe(Effect.scoped, Effect.provide(TauriPersistence.layerMemory));
