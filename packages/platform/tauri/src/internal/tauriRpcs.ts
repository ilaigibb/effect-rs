// The RPCs between the window's services and the Rust plugin that hosts them: the platform's wire,
// not a contract. Apps never see them; they name Effect's `FileSystem` and `HttpClient` and this
// package's small services. A library crate can't `import!` (rsfx generates only the app's own
// imports), so its Rust twin, src/tauri_rpcs.rs, is written by hand and held to this by the
// conformance tests, as `rsfx::rpc`'s wire is to Effect's.
import { Schema } from "effect";
import { Rpc, RpcGroup } from "effect/rpc";

/** A failed native call. The TypeScript services turn it back into their own error types. */
export class PlatformFailure extends Schema.Error<PlatformFailure>("PlatformFailure")({
	_tag: Schema.tag("PlatformFailure"),
	/** A `PlatformError` `SystemError` tag, or `BadArgument`. */
	reason: Schema.Literals([
		"AlreadyExists",
		"BadResource",
		"Busy",
		"DirectoryNotEmpty",
		"InvalidData",
		"NotFound",
		"PermissionDenied",
		"TimedOut",
		"UnexpectedEof",
		"Unknown",
		"WouldBlock",
		"WriteZero",
		"BadArgument",
	]),
	module: Schema.String,
	method: Schema.String,
	description: Schema.NullOr(Schema.String),
	pathOrDescriptor: Schema.NullOr(Schema.Union([Schema.String, Schema.Number])),
}) {}

const failing = { error: PlatformFailure };

const Path = { path: Schema.String };
const FromTo = { fromPath: Schema.String, toPath: Schema.String };
const Size = Schema.NullOr(Schema.BigInt);

export const FileType = Schema.Literals([
	"File",
	"Directory",
	"SymbolicLink",
	"BlockDevice",
	"CharacterDevice",
	"FIFO",
	"Socket",
	"Unknown",
]);

/** `FileSystem.File.Info` on the wire: times in milliseconds, what the OS lacks as null. */
export const FileInfo = Schema.Struct({
	type: FileType,
	mtime: Schema.NullOr(Schema.Number),
	atime: Schema.NullOr(Schema.Number),
	birthtime: Schema.NullOr(Schema.Number),
	dev: Schema.BigInt,
	ino: Size,
	mode: Schema.Number,
	nlink: Size,
	uid: Schema.NullOr(Schema.Number),
	gid: Schema.NullOr(Schema.Number),
	rdev: Size,
	size: Schema.BigInt,
	blksize: Size,
	blocks: Size,
});

export const OpenFlag = Schema.Literals([
	"r",
	"r+",
	"w",
	"wx",
	"w+",
	"wx+",
	"a",
	"ax",
	"a+",
	"ax+",
]);

const FileSystemRpcs = RpcGroup.make(
	Rpc.make("FileSystem.access", {
		payload: {
			...Path,
			readable: Schema.optional(Schema.Boolean),
			writable: Schema.optional(Schema.Boolean),
		},
		...failing,
	}),
	Rpc.make("FileSystem.copy", {
		payload: {
			...FromTo,
			overwrite: Schema.optional(Schema.Boolean),
			preserveTimestamps: Schema.optional(Schema.Boolean),
		},
		...failing,
	}),
	Rpc.make("FileSystem.copyFile", { payload: FromTo, ...failing }),
	Rpc.make("FileSystem.chmod", { payload: { ...Path, mode: Schema.Number }, ...failing }),
	Rpc.make("FileSystem.chown", {
		payload: { ...Path, uid: Schema.Number, gid: Schema.Number },
		...failing,
	}),
	Rpc.make("FileSystem.link", { payload: FromTo, ...failing }),
	Rpc.make("FileSystem.stat", { payload: Path, success: FileInfo, ...failing }),
	Rpc.make("FileSystem.lstat", { payload: Path, success: FileInfo, ...failing }),
	Rpc.make("FileSystem.makeDirectory", {
		payload: {
			...Path,
			recursive: Schema.optional(Schema.Boolean),
			mode: Schema.optional(Schema.Number),
		},
		...failing,
	}),
	Rpc.make("FileSystem.makeTempDirectory", {
		payload: { directory: Schema.optional(Schema.String), prefix: Schema.optional(Schema.String) },
		success: Schema.String,
		...failing,
	}),
	Rpc.make("FileSystem.makeTempFile", {
		payload: {
			directory: Schema.optional(Schema.String),
			prefix: Schema.optional(Schema.String),
			suffix: Schema.optional(Schema.String),
		},
		success: Schema.String,
		...failing,
	}),
	Rpc.make("FileSystem.readDirectory", {
		payload: { ...Path, recursive: Schema.optional(Schema.Boolean) },
		success: Schema.Array(Schema.String),
		...failing,
	}),
	Rpc.make("FileSystem.readDirectoryEntries", {
		payload: Path,
		success: Schema.Array(Schema.Struct({ name: Schema.String, type: FileType })),
		...failing,
	}),
	Rpc.make("FileSystem.readFile", { payload: Path, success: Schema.Uint8Array, ...failing }),
	Rpc.make("FileSystem.readLink", { payload: Path, success: Schema.String, ...failing }),
	Rpc.make("FileSystem.realPath", { payload: Path, success: Schema.String, ...failing }),
	Rpc.make("FileSystem.remove", {
		payload: {
			...Path,
			recursive: Schema.optional(Schema.Boolean),
			force: Schema.optional(Schema.Boolean),
		},
		...failing,
	}),
	Rpc.make("FileSystem.rename", { payload: FromTo, ...failing }),
	Rpc.make("FileSystem.symlink", { payload: FromTo, ...failing }),
	Rpc.make("FileSystem.truncate", {
		payload: { ...Path, length: Schema.optional(Schema.Number) },
		...failing,
	}),
	Rpc.make("FileSystem.utimes", {
		payload: { ...Path, atime: Schema.Number, mtime: Schema.Number },
		...failing,
	}),
	Rpc.make("FileSystem.writeFile", {
		payload: {
			...Path,
			data: Schema.Uint8Array,
			flag: Schema.optional(OpenFlag),
			mode: Schema.optional(Schema.Number),
		},
		...failing,
	}),
	// A handle lives until `close`, or until its connection ends.
	Rpc.make("FileSystem.open", {
		payload: { ...Path, flag: Schema.optional(OpenFlag), mode: Schema.optional(Schema.Number) },
		success: Schema.Number,
		...failing,
	}),
	Rpc.make("FileSystem.close", { payload: { fd: Schema.Number }, ...failing }),
	Rpc.make("FileSystem.fstat", { payload: { fd: Schema.Number }, success: FileInfo, ...failing }),
	Rpc.make("FileSystem.fsync", { payload: { fd: Schema.Number }, ...failing }),
	Rpc.make("FileSystem.ftruncate", {
		payload: { fd: Schema.Number, length: Schema.optional(Schema.Number) },
		...failing,
	}),
	// `position` null reads or writes at the OS cursor. An empty read is the end of the file.
	Rpc.make("FileSystem.read", {
		payload: { fd: Schema.Number, position: Schema.NullOr(Schema.BigInt), size: Schema.Number },
		success: Schema.Uint8Array,
		...failing,
	}),
	Rpc.make("FileSystem.write", {
		payload: { fd: Schema.Number, position: Schema.NullOr(Schema.BigInt), data: Schema.Uint8Array },
		success: Schema.Number,
		...failing,
	}),
);

export class HttpFailure extends Schema.Error<HttpFailure>("HttpFailure")({
	_tag: Schema.tag("HttpFailure"),
	reason: Schema.Literals(["Transport", "InvalidUrl"]),
	description: Schema.String,
}) {}

const Header = Schema.Tuple([Schema.String, Schema.String]);

/** A response: its head, then its body in chunks. */
export const HttpResponsePart = Schema.Union([
	Schema.TaggedStruct("Head", { status: Schema.Number, headers: Schema.Array(Header) }),
	Schema.TaggedStruct("Body", { chunk: Schema.Uint8Array }),
]);

const HttpClientRpcs = RpcGroup.make(
	Rpc.make("HttpClient.execute", {
		payload: {
			method: Schema.String,
			url: Schema.String,
			headers: Schema.Array(Header),
			body: Schema.NullOr(Schema.Uint8Array),
		},
		success: HttpResponsePart,
		error: HttpFailure,
		stream: true,
	}),
);

export const DialogFilter = Schema.Struct({
	name: Schema.String,
	extensions: Schema.Array(Schema.String),
});

const DialogRpcs = RpcGroup.make(
	Rpc.make("Dialog.open", {
		payload: {
			title: Schema.optional(Schema.String),
			defaultPath: Schema.optional(Schema.String),
			directory: Schema.Boolean,
			multiple: Schema.Boolean,
			filters: Schema.Array(DialogFilter),
		},
		success: Schema.NullOr(Schema.Array(Schema.String)),
	}),
	Rpc.make("Dialog.save", {
		payload: {
			title: Schema.optional(Schema.String),
			defaultPath: Schema.optional(Schema.String),
			filters: Schema.Array(DialogFilter),
		},
		success: Schema.NullOr(Schema.String),
	}),
	Rpc.make("Dialog.message", {
		payload: {
			title: Schema.optional(Schema.String),
			message: Schema.String,
			kind: Schema.Literals(["info", "warning", "error"]),
			buttons: Schema.Literals(["ok", "okCancel", "yesNo"]),
		},
		success: Schema.Boolean,
	}),
);

export class OpenerFailure extends Schema.Error<OpenerFailure>("OpenerFailure")({
	_tag: Schema.tag("OpenerFailure"),
	description: Schema.String,
}) {}

const OpenerRpcs = RpcGroup.make(
	Rpc.make("Opener.openUrl", { payload: { url: Schema.String }, error: OpenerFailure }),
	Rpc.make("Opener.openPath", { payload: Path, error: OpenerFailure }),
	Rpc.make("Opener.revealItemInDir", { payload: Path, error: OpenerFailure }),
);

/** A window call that failed, or came from a browser tab, which has no window. */
export class WindowFailure extends Schema.Error<WindowFailure>("WindowFailure")({
	_tag: Schema.tag("WindowFailure"),
	description: Schema.String,
}) {}

export const WindowState = Schema.Struct({
	label: Schema.String,
	maximized: Schema.Boolean,
	minimized: Schema.Boolean,
	fullscreen: Schema.Boolean,
	focused: Schema.Boolean,
	visible: Schema.Boolean,
});

export const WindowEvent = Schema.Union([
	Schema.TaggedStruct("Focused", { focused: Schema.Boolean }),
	Schema.TaggedStruct("Resized", {}),
	Schema.TaggedStruct("CloseRequested", {}),
]);

// Each acts on the window that calls it.
const window = <const Tag extends string, Payload extends Schema.Struct.Fields = {}>(
	tag: Tag,
	payload?: Payload,
) => Rpc.make(`Window.${tag}`, { payload: payload ?? ({} as Payload), error: WindowFailure });

const WindowRpcs = RpcGroup.make(
	window("minimize"),
	window("toggleMaximize"),
	window("close"),
	window("show"),
	window("setFocus"),
	window("setTitle", { title: Schema.String }),
	window("setDecorations", { decorations: Schema.Boolean }),
	Rpc.make("Window.state", { success: WindowState, error: WindowFailure }),
	Rpc.make("Window.events", { success: WindowEvent, error: WindowFailure, stream: true }),
);

export const AppEvent = Schema.Union([
	Schema.TaggedStruct("DeepLink", { url: Schema.String }),
	Schema.TaggedStruct("OpenedAgain", { args: Schema.Array(Schema.String), cwd: Schema.String }),
]);

const AppRpcs = RpcGroup.make(
	// Deep links the app was started with come first.
	Rpc.make("App.events", { success: AppEvent, stream: true }),
	// Where `FileUrls` points: the custom protocol in a window, the dev server in a browser tab.
	Rpc.make("App.fileUrlBase", { success: Schema.String }),
);

export const PersistenceFailure = Schema.TaggedStruct("PersistenceFailure", {
	message: Schema.String,
});

const Store = { storeId: Schema.String };

// Times are milliseconds on the page's `Clock`, which decides expiry, as Effect's stores do.
const PersistenceRpcs = RpcGroup.make(
	Rpc.make("Persistence.getMany", {
		payload: { ...Store, keys: Schema.Array(Schema.String), now: Schema.Number },
		success: Schema.Array(Schema.Unknown),
		error: PersistenceFailure,
	}),
	Rpc.make("Persistence.setMany", {
		payload: {
			...Store,
			entries: Schema.Array(
				Schema.Struct({
					key: Schema.String,
					value: Schema.Unknown,
					expires: Schema.NullOr(Schema.Number),
				}),
			),
		},
		error: PersistenceFailure,
	}),
	Rpc.make("Persistence.remove", {
		payload: { ...Store, key: Schema.String },
		error: PersistenceFailure,
	}),
	Rpc.make("Persistence.clear", { payload: Store, error: PersistenceFailure }),
);

export const KeyValueStoreFailure = Schema.TaggedStruct("KeyValueStoreFailure", {
	message: Schema.String,
	method: Schema.String,
	key: Schema.NullOr(Schema.String),
});

const Key = { key: Schema.String };
const kv = { error: KeyValueStoreFailure };

// A string and bytes are both strings in JSON, so each has its own `set`.
const KeyValueStoreRpcs = RpcGroup.make(
	Rpc.make("KeyValueStore.get", { payload: Key, success: Schema.NullOr(Schema.String), ...kv }),
	Rpc.make("KeyValueStore.getUint8Array", {
		payload: Key,
		success: Schema.NullOr(Schema.Uint8Array),
		...kv,
	}),
	Rpc.make("KeyValueStore.set", { payload: { ...Key, value: Schema.String }, ...kv }),
	Rpc.make("KeyValueStore.setUint8Array", { payload: { ...Key, value: Schema.Uint8Array }, ...kv }),
	Rpc.make("KeyValueStore.remove", { payload: Key, ...kv }),
	Rpc.make("KeyValueStore.clear", kv),
	Rpc.make("KeyValueStore.clearPrefix", { payload: { prefix: Schema.String }, ...kv }),
	Rpc.make("KeyValueStore.size", { success: Schema.Number, ...kv }),
	Rpc.make("KeyValueStore.keys", { success: Schema.Array(Schema.String), ...kv }),
);

export const TauriRpcs = FileSystemRpcs.merge(
	HttpClientRpcs,
	DialogRpcs,
	OpenerRpcs,
	WindowRpcs,
	AppRpcs,
	PersistenceRpcs,
	KeyValueStoreRpcs,
);
