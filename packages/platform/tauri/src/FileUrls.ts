// URLs for files on this computer, for an `<img>`, `<video>` or CSS. In the window they point at
// the plugin's custom protocol, which serves ranges so video can seek; in a dev browser tab, at
// its dev server.
import { Context, Effect, Layer } from "effect";
import { dieOnTransport, PlatformClient } from "./internal/platformClient.ts";

export class FileUrls extends Context.Service<
  FileUrls,
  {
    /** The URL of the file at `path`. */
    readonly url: (path: string) => string;
  }
>()("@rsfx/platform-tauri/FileUrls") {}

export const make = Effect.gen(function* () {
  const client = yield* PlatformClient;
  const base = yield* client["App.fileUrlBase"]().pipe(dieOnTransport);
  return FileUrls.of({ url: (path) => `${base}${encodeURIComponent(path)}` });
});

export const layer: Layer.Layer<FileUrls, never, PlatformClient> = Layer.effect(FileUrls)(make);
