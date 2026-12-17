/**
 * @title An HttpApi contract
 *
 * An `HttpApi` crosses like an RPC group: export it from the contracts package and `import!` it.
 * Rust serves it and calls it on Effect's wire: path params, query and headers as Effect's string
 * tree, JSON or URL-encoded payloads, byte streams, and each declared error at its status.
 */
import { Schema } from "effect";
import { HttpApi, HttpApiEndpoint, HttpApiGroup, HttpApiSchema } from "effect/http-api";

export class Package extends Schema.Class<Package>("Package")({
  name: Schema.String,
  downloads: Schema.Int,
}) {}

export class PackageNotFound extends Schema.TaggedError<PackageNotFound>()(
  "PackageNotFound",
  {},
) {}

const Packages = HttpApiGroup.make("packages")
  .add(
    HttpApiEndpoint.get("getPackage", "/packages/:name", {
      params: { name: Schema.String },
      success: Package,
      // An empty 404: Rust's server sends it, and Rust's client decodes it, as Effect's do.
      error: PackageNotFound.pipe(
        HttpApiSchema.status(404),
        HttpApiSchema.asNoContent({ decode: () => new PackageNotFound() }),
      ),
    }),
  )
  .add(
    // A big file: sent as it is read, never held whole. As a payload, `maxBytes` caps it.
    HttpApiEndpoint.get("downloadArchive", "/packages/:name/archive", {
      params: { name: Schema.String },
      success: HttpApiSchema.StreamUint8Array(),
    }),
  )
  .add(
    HttpApiEndpoint.get("search", "/search", {
      query: { q: Schema.String, limit: Schema.optionalKey(Schema.Int) },
      success: Schema.Array(Package),
    }),
  );

export class CatalogApi extends HttpApi.make("catalog").add(Packages) {}
