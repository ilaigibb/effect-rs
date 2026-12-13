//! The Rust twin of src/internal/tauriRpcs.ts: the RPCs between the window's
//! services and this plugin. Its tests hold the two together. It is rsfx's own wire between its
//! two halves, released as one, so it is written twice like `rsfx::rpc`'s messages rather than
//! imported: a crate that users depend on cannot `import!`.

use rsfx::rpc::{rpc, rpc_group};
use rsfx::schema::{BigInt, Uint8Array};
use serde::{Deserialize, Serialize};

/// A `PlatformError` reason: a `SystemError` tag, or `BadArgument`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    AlreadyExists,
    BadResource,
    Busy,
    DirectoryNotEmpty,
    InvalidData,
    NotFound,
    PermissionDenied,
    TimedOut,
    UnexpectedEof,
    Unknown,
    WouldBlock,
    WriteZero,
    BadArgument,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag", rename_all = "camelCase")]
pub struct PlatformFailure {
    pub reason: Reason,
    pub module: String,
    pub method: String,
    pub description: Option<String>,
    pub path_or_descriptor: Option<PathOrDescriptor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathOrDescriptor {
    Path(String),
    Descriptor(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileType {
    File,
    Directory,
    SymbolicLink,
    BlockDevice,
    CharacterDevice,
    #[serde(rename = "FIFO")]
    Fifo,
    Socket,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    #[serde(rename = "type")]
    pub kind: FileType,
    pub mtime: Option<f64>,
    pub atime: Option<f64>,
    pub birthtime: Option<f64>,
    pub dev: BigInt,
    pub ino: Option<BigInt>,
    pub mode: u32,
    pub nlink: Option<BigInt>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub rdev: Option<BigInt>,
    pub size: BigInt,
    pub blksize: Option<BigInt>,
    pub blocks: Option<BigInt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpenFlag {
    #[serde(rename = "r")]
    Read,
    #[serde(rename = "r+")]
    ReadWrite,
    #[serde(rename = "w")]
    Write,
    #[serde(rename = "wx")]
    WriteNew,
    #[serde(rename = "w+")]
    WriteRead,
    #[serde(rename = "wx+")]
    WriteReadNew,
    #[serde(rename = "a")]
    Append,
    #[serde(rename = "ax")]
    AppendNew,
    #[serde(rename = "a+")]
    AppendRead,
    #[serde(rename = "ax+")]
    AppendReadNew,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectoryEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: FileType,
}

macro_rules! fs_rpcs {
    ($(
        $(#[$meta:meta])*
        $name:ident $tag:literal $(-> $success:ty)? { $($field:ident : $ty:ty),* $(,)? }
    )*) => {$(
        $(#[$meta])*
        #[rpc(tag = $tag, error = PlatformFailure $(, success = $success)?)]
        #[derive(Debug, Clone, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $name {
            $(pub $field: $ty),*
        }
    )*};
}

fs_rpcs! {
    Access "FileSystem.access" { path: String, readable: Option<bool>, writable: Option<bool> }
    CopyPath "FileSystem.copy" {
        from_path: String, to_path: String, overwrite: Option<bool>, preserve_timestamps: Option<bool>,
    }
    CopyFile "FileSystem.copyFile" { from_path: String, to_path: String }
    Chmod "FileSystem.chmod" { path: String, mode: u32 }
    Chown "FileSystem.chown" { path: String, uid: u32, gid: u32 }
    Link "FileSystem.link" { from_path: String, to_path: String }
    Stat "FileSystem.stat" -> FileInfo { path: String }
    Lstat "FileSystem.lstat" -> FileInfo { path: String }
    MakeDirectory "FileSystem.makeDirectory" { path: String, recursive: Option<bool>, mode: Option<u32> }
    MakeTempDirectory "FileSystem.makeTempDirectory" -> String {
        directory: Option<String>, prefix: Option<String>,
    }
    MakeTempFile "FileSystem.makeTempFile" -> String {
        directory: Option<String>, prefix: Option<String>, suffix: Option<String>,
    }
    ReadDirectory "FileSystem.readDirectory" -> Vec<String> { path: String, recursive: Option<bool> }
    ReadDirectoryEntries "FileSystem.readDirectoryEntries" -> Vec<DirectoryEntry> { path: String }
    ReadFile "FileSystem.readFile" -> Uint8Array { path: String }
    ReadLink "FileSystem.readLink" -> String { path: String }
    RealPath "FileSystem.realPath" -> String { path: String }
    Remove "FileSystem.remove" { path: String, recursive: Option<bool>, force: Option<bool> }
    Rename "FileSystem.rename" { from_path: String, to_path: String }
    Symlink "FileSystem.symlink" { from_path: String, to_path: String }
    Truncate "FileSystem.truncate" { path: String, length: Option<u64> }
    Utimes "FileSystem.utimes" { path: String, atime: f64, mtime: f64 }
    WriteFile "FileSystem.writeFile" {
        path: String, data: Uint8Array, flag: Option<OpenFlag>, mode: Option<u32>,
    }
    Open "FileSystem.open" -> u64 { path: String, flag: Option<OpenFlag>, mode: Option<u32> }
    Close "FileSystem.close" { fd: u64 }
    Fstat "FileSystem.fstat" -> FileInfo { fd: u64 }
    Fsync "FileSystem.fsync" { fd: u64 }
    Ftruncate "FileSystem.ftruncate" { fd: u64, length: Option<u64> }
    Read "FileSystem.read" -> Uint8Array { fd: u64, position: Option<BigInt>, size: u64 }
    Write "FileSystem.write" -> u64 { fd: u64, position: Option<BigInt>, data: Uint8Array }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HttpFailureReason {
    Transport,
    InvalidUrl,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub struct HttpFailure {
    pub reason: HttpFailureReason,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum HttpResponsePart {
    Head {
        status: u16,
        headers: Vec<(String, String)>,
    },
    Body {
        chunk: Uint8Array,
    },
}

#[rpc(tag = "HttpClient.execute", stream, success = HttpResponsePart, error = HttpFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpExecute {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Uint8Array>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DialogFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

#[rpc(tag = "Dialog.open", success = Option<Vec<String>>)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogOpen {
    pub title: Option<String>,
    pub default_path: Option<String>,
    pub directory: bool,
    pub multiple: bool,
    pub filters: Vec<DialogFilter>,
}

#[rpc(tag = "Dialog.save", success = Option<String>)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogSave {
    pub title: Option<String>,
    pub default_path: Option<String>,
    pub filters: Vec<DialogFilter>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MessageKind {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MessageButtons {
    Ok,
    OkCancel,
    YesNo,
}

#[rpc(tag = "Dialog.message", success = bool)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DialogMessage {
    pub title: Option<String>,
    pub message: String,
    pub kind: MessageKind,
    pub buttons: MessageButtons,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub struct OpenerFailure {
    pub description: String,
}

#[rpc(tag = "Opener.openUrl", error = OpenerFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenUrl {
    pub url: String,
}

#[rpc(tag = "Opener.openPath", error = OpenerFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenPath {
    pub path: String,
}

#[rpc(tag = "Opener.revealItemInDir", error = OpenerFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevealItemInDir {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub struct WindowFailure {
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub label: String,
    pub maximized: bool,
    pub minimized: bool,
    pub fullscreen: bool,
    pub focused: bool,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum WindowEvent {
    Focused { focused: bool },
    Resized {},
    CloseRequested {},
}

macro_rules! window_rpcs {
    ($($name:ident $tag:literal { $($field:ident : $ty:ty),* })*) => {$(
        #[rpc(tag = $tag, error = WindowFailure)]
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            $(pub $field: $ty),*
        }
    )*};
}

window_rpcs! {
    WindowMinimize "Window.minimize" {}
    WindowToggleMaximize "Window.toggleMaximize" {}
    WindowClose "Window.close" {}
    WindowShow "Window.show" {}
    WindowSetFocus "Window.setFocus" {}
    WindowSetTitle "Window.setTitle" { title: String }
    WindowSetDecorations "Window.setDecorations" { decorations: bool }
}

#[rpc(tag = "Window.state", success = WindowState, error = WindowFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowGetState;

#[rpc(tag = "Window.events", stream, success = WindowEvent, error = WindowFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowEvents;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum AppEvent {
    DeepLink { url: String },
    OpenedAgain { args: Vec<String>, cwd: String },
}

#[rpc(tag = "App.events", stream, success = AppEvent)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppEvents;

#[rpc(tag = "App.fileUrlBase", success = String)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileUrlBase;

/// One entry the page sets: `expires` in milliseconds on the page's clock, `None` for never.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistenceEntry {
    pub key: String,
    pub value: serde_json::Value,
    pub expires: Option<f64>,
}

/// The values of `keys` in a store, as of `now` on the page's clock; a missing one is `None`.
#[rpc(tag = "Persistence.getMany", success = Vec<Option<serde_json::Value>>)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceGetMany {
    pub store_id: String,
    pub keys: Vec<String>,
    pub now: f64,
}

#[rpc(tag = "Persistence.setMany")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceSetMany {
    pub store_id: String,
    pub entries: Vec<PersistenceEntry>,
}

#[rpc(tag = "Persistence.remove")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceRemove {
    pub store_id: String,
    pub key: String,
}

#[rpc(tag = "Persistence.clear")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistenceClear {
    pub store_id: String,
}

/// Why the app's `KeyValueStore` could not do `method`: Effect's `KeyValueStoreError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub struct KeyValueStoreFailure {
    pub message: String,
    pub method: String,
    pub key: Option<String>,
}

macro_rules! key_value_store_rpcs {
    ($(
        $(#[$meta:meta])*
        $name:ident $tag:literal $(-> $success:ty)? { $($field:ident : $ty:ty),* $(,)? }
    )*) => {$(
        $(#[$meta])*
        #[rpc(tag = $tag, error = KeyValueStoreFailure $(, success = $success)?)]
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            $(pub $field: $ty),*
        }
    )*};
}

// A string and bytes are both strings in JSON, so each has its own `set`.
key_value_store_rpcs! {
    KeyValueStoreGet "KeyValueStore.get" -> Option<String> { key: String }
    KeyValueStoreGetUint8Array "KeyValueStore.getUint8Array" -> Option<Uint8Array> { key: String }
    KeyValueStoreSet "KeyValueStore.set" { key: String, value: String }
    KeyValueStoreSetUint8Array "KeyValueStore.setUint8Array" { key: String, value: Uint8Array }
    KeyValueStoreRemove "KeyValueStore.remove" { key: String }
    KeyValueStoreClearPrefix "KeyValueStore.clearPrefix" { prefix: String }
}

// No payload arrives as null, which only a unit struct reads.
#[rpc(tag = "KeyValueStore.clear", error = KeyValueStoreFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyValueStoreClear;

#[rpc(tag = "KeyValueStore.size", success = u64, error = KeyValueStoreFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyValueStoreSize;

#[rpc(tag = "KeyValueStore.keys", success = Vec<String>, error = KeyValueStoreFailure)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyValueStoreKeys;

rpc_group!(pub struct TauriRpcs {
    Access, CopyPath, CopyFile, Chmod, Chown, Link, Stat, Lstat, MakeDirectory, MakeTempDirectory,
    MakeTempFile, ReadDirectory, ReadDirectoryEntries, ReadFile, ReadLink, RealPath, Remove, Rename,
    Symlink, Truncate, Utimes, WriteFile, Open, Close, Fstat, Fsync, Ftruncate, Read, Write,
    HttpExecute,
    DialogOpen, DialogSave, DialogMessage,
    OpenUrl, OpenPath, RevealItemInDir,
    WindowMinimize, WindowToggleMaximize, WindowClose, WindowShow, WindowSetFocus, WindowSetTitle,
    WindowSetDecorations, WindowGetState, WindowEvents,
    AppEvents, FileUrlBase,
    PersistenceGetMany, PersistenceSetMany, PersistenceRemove, PersistenceClear,
    KeyValueStoreGet, KeyValueStoreGetUint8Array, KeyValueStoreSet, KeyValueStoreSetUint8Array,
    KeyValueStoreRemove, KeyValueStoreClear, KeyValueStoreClearPrefix, KeyValueStoreSize,
    KeyValueStoreKeys,
});
