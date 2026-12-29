// Effect's `FileSystem` in the Tauri window, done natively by the app's Rust: what
// `NodeFileSystem` is for Node, with the same errors.
import { ByteSize, Effect, FileSystem, Layer, Option, PlatformError, Stream } from "effect";
import type { RpcClientError } from "effect/rpc";
import { dieOnTransport, PlatformClient } from "./internal/platformClient.ts";
import type { FileInfo, PlatformFailure } from "./internal/tauriRpcs.ts";

const toPlatformError = (failure: PlatformFailure): PlatformError.PlatformError =>
  failure.reason === "BadArgument"
    ? PlatformError.badArgument({
        module: failure.module,
        method: failure.method,
        description: failure.description ?? undefined,
      })
    : PlatformError.systemError({
        _tag: failure.reason,
        module: failure.module,
        method: failure.method,
        description: failure.description ?? undefined,
        pathOrDescriptor: failure.pathOrDescriptor ?? undefined,
      });

/** `method` names the call the app made, where one RPC serves two. */
const native = <A, R>(
  effect: Effect.Effect<A, PlatformFailure | RpcClientError.RpcClientError, R>,
  method?: "readAlloc" | "read" | "write" | "writeAll",
) =>
  Effect.mapError(dieOnTransport(effect), (failure) =>
    toPlatformError(method === undefined ? failure : { ...failure, method }),
  );

const toInfo = (info: typeof FileInfo.Type): FileSystem.File.Info => ({
  type: info.type,
  mtime: Option.map(Option.fromNullishOr(info.mtime), (ms) => new Date(ms)),
  atime: Option.map(Option.fromNullishOr(info.atime), (ms) => new Date(ms)),
  birthtime: Option.map(Option.fromNullishOr(info.birthtime), (ms) => new Date(ms)),
  dev: info.dev,
  ino: Option.fromNullishOr(info.ino),
  mode: info.mode,
  nlink: Option.fromNullishOr(info.nlink),
  uid: Option.fromNullishOr(info.uid),
  gid: Option.fromNullishOr(info.gid),
  rdev: Option.fromNullishOr(info.rdev),
  size: ByteSize.bytes(info.size),
  blksize: Option.map(Option.fromNullishOr(info.blksize), ByteSize.bytes),
  blocks: Option.fromNullishOr(info.blocks),
});

const toMillis = (time: Date | number) => (typeof time === "number" ? time * 1000 : time.getTime());

/** A file the Rust side holds open, with the cursor kept here as `NodeFileSystem` keeps it. */
const makeFile = (
  client: PlatformClient["Service"],
  fd: number,
  append: boolean,
): FileSystem.File => {
  let position = 0n;
  const readAt = (method: "read" | "readAlloc", size: number, explicit: bigint | undefined) => {
    if (explicit !== undefined && explicit < 0n)
      return Effect.fail(
        PlatformError.badArgument({
          module: "FileSystem",
          method,
          description: "Cannot read before the start of the file",
        }),
      );
    const at = explicit ?? position;
    return native(client["FileSystem.read"]({ fd, position: at, size }), method).pipe(
      Effect.tap((bytes) =>
        Effect.sync(() => {
          if (explicit === undefined) position = at + BigInt(bytes.length);
        }),
      ),
    );
  };
  const writeOnce = (method: "write" | "writeAll", buffer: Uint8Array) =>
    Effect.suspend(() => {
      const at = append ? null : position;
      return native(client["FileSystem.write"]({ fd, position: at, data: buffer }), method).pipe(
        Effect.tap((written) =>
          Effect.sync(() => {
            if (at !== null) position = at + BigInt(written);
          }),
        ),
      );
    });
  const writeAll = (buffer: Uint8Array): Effect.Effect<void, PlatformError.PlatformError> =>
    buffer.length === 0
      ? Effect.void
      : Effect.flatMap(writeOnce("writeAll", buffer), (written) =>
          written === 0
            ? Effect.fail(
                PlatformError.systemError({
                  module: "FileSystem",
                  method: "writeAll",
                  _tag: "WriteZero",
                  pathOrDescriptor: fd,
                  description: "write returned 0 bytes written",
                }),
              )
            : writeAll(buffer.subarray(written)),
        );
  return {
    [FileSystem.FileTypeId]: FileSystem.FileTypeId,
    stat: Effect.map(native(client["FileSystem.fstat"]({ fd })), toInfo),
    sync: native(client["FileSystem.fsync"]({ fd })),
    seek: (offset, from) =>
      Effect.suspend(() => {
        const next = from === "start" ? offset : position + offset;
        if (next < 0n)
          return Effect.fail(
            PlatformError.badArgument({
              module: "FileSystem",
              method: "seek",
              description: "Cannot seek before the start of the file",
            }),
          );
        position = next;
        return Effect.succeed(next);
      }),
    read: (buffer, options) =>
      Effect.map(
        Effect.suspend(() => readAt("read", buffer.length, options?.position)),
        (bytes) => {
          buffer.set(bytes);
          return bytes.length;
        },
      ),
    readAlloc: (size, options) =>
      Effect.map(
        Effect.suspend(() => readAt("readAlloc", size, options?.position)),
        (bytes) => (bytes.length === 0 ? Option.none() : Option.some(bytes)),
      ),
    truncate: (length) =>
      Effect.map(native(client["FileSystem.ftruncate"]({ fd, length })), () => {
        const end = BigInt(length ?? 0);
        if (!append && position > end) position = end;
      }),
    write: (buffer) => writeOnce("write", buffer),
    writeAll,
  };
};

const notSupported = (method: string) =>
  PlatformError.badArgument({
    module: "FileSystem",
    method,
    description: "not supported by @rsfx/platform-tauri yet",
  });

/** Builds the `FileSystem` over the plugin. */
export const make = Effect.gen(function* () {
  const client = yield* PlatformClient;
  const makeTempDirectory: FileSystem.FileSystem["makeTempDirectory"] = (options) =>
    native(client["FileSystem.makeTempDirectory"]({ ...options }));
  const makeTempFile: FileSystem.FileSystem["makeTempFile"] = (options) =>
    native(client["FileSystem.makeTempFile"]({ ...options }));
  const remove: FileSystem.FileSystem["remove"] = (path, options) =>
    native(client["FileSystem.remove"]({ path, ...options }));
  const removeAfter = (path: string) =>
    Effect.orDie(remove(path, { recursive: true, force: true }));
  return FileSystem.make({
    access: (path, options) =>
      native(
        client["FileSystem.access"]({
          path,
          readable: options?.readable,
          writable: options?.writable,
        }),
      ),
    copy: (fromPath, toPath, options) =>
      native(client["FileSystem.copy"]({ fromPath, toPath, ...options })),
    copyFile: (fromPath, toPath) => native(client["FileSystem.copyFile"]({ fromPath, toPath })),
    chmod: (path, mode) => native(client["FileSystem.chmod"]({ path, mode })),
    chown: (path, uid, gid) => native(client["FileSystem.chown"]({ path, uid, gid })),
    link: (fromPath, toPath) => native(client["FileSystem.link"]({ fromPath, toPath })),
    lstat: (path) => Effect.map(native(client["FileSystem.lstat"]({ path })), toInfo),
    stat: (path) => Effect.map(native(client["FileSystem.stat"]({ path })), toInfo),
    makeDirectory: (path, options) =>
      native(client["FileSystem.makeDirectory"]({ path, ...options })),
    makeTempDirectory,
    makeTempDirectoryScoped: (options) =>
      Effect.acquireRelease(makeTempDirectory(options), removeAfter),
    makeTempFile,
    makeTempFileScoped: (options) =>
      Effect.acquireRelease(makeTempFile(options), (file) =>
        // `makeTempFile` puts the file in a directory of its own, as `NodeFileSystem` does.
        removeAfter(file.slice(0, Math.max(file.lastIndexOf("/"), file.lastIndexOf("\\")))),
      ),
    open: (path, options) => {
      if (options?.noFollow === true) return Effect.fail(notSupported("open"));
      const flag = options?.flag ?? "r";
      return Effect.map(
        Effect.acquireRelease(
          native(client["FileSystem.open"]({ path, flag, mode: options?.mode })),
          (fd) => Effect.orDie(native(client["FileSystem.close"]({ fd }))),
        ),
        (fd) => makeFile(client, fd, flag.startsWith("a")),
      );
    },
    readDirectory: (path, options) =>
      Effect.map(native(client["FileSystem.readDirectory"]({ path, ...options })), (names) => [
        ...names,
      ]),
    readDirectoryEntries: (path) => native(client["FileSystem.readDirectoryEntries"]({ path })),
    readFile: (path) => native(client["FileSystem.readFile"]({ path })),
    readLink: (path) => native(client["FileSystem.readLink"]({ path })),
    realPath: (path) => native(client["FileSystem.realPath"]({ path })),
    remove,
    rename: (fromPath, toPath) => native(client["FileSystem.rename"]({ fromPath, toPath })),
    symlink: (fromPath, toPath) => native(client["FileSystem.symlink"]({ fromPath, toPath })),
    truncate: (path, length) => native(client["FileSystem.truncate"]({ path, length })),
    utimes: (path, atime, mtime) =>
      native(client["FileSystem.utimes"]({ path, atime: toMillis(atime), mtime: toMillis(mtime) })),
    watch: () => Stream.fail(notSupported("watch")),
    writeFile: (path, data, options) =>
      native(client["FileSystem.writeFile"]({ path, data, ...options })),
  });
});

/** Provides `FileSystem` over the plugin, given its client. `TauriServices.layer` brings both. */
export const layer: Layer.Layer<FileSystem.FileSystem, never, PlatformClient> = Layer.effect(
  FileSystem.FileSystem,
)(make);
