/**
 * @title A cache in the app's Rust
 *
 * `TauriPersistence.layerMemory` is Effect's `Persistence` with its stores in the app's Rust,
 * not the page. `RequestResolver.persisted` works on it unchanged, the cache outlives
 * the webview (an app that destroys it on minimize finds its answers when it opens again), and
 * the app's Rust reads and writes the same entries by store id and primary key, through
 * `rsfx::persistence::Persistence` and `rsfx::request_resolver::persisted`. Entries expire on
 * the page's `Clock`. They are in memory unless the app passes a `BackingPersistence::sql` to
 * `Builder::persistence`.
 */
import { TauriPersistence } from "@rsfx/platform-tauri";
import { Effect, RequestResolver, Schema } from "effect";
import { Persistable } from "effect/persistence";

class GetProject extends Persistable.Class<{ payload: { id: string } }>()("GetProject", {
  // The key Rust's `PrimaryKey` for its `GetProject` gives too.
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
