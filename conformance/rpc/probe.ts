// Drives an RPC server frame by frame and records every message it sends back.
//
// A case (cases/*.json) is a list of steps: `send` a message (written in Effect's RpcMessage
// form and encoded with Effect's own RpcSerialization), `sendRaw` a frame as-is, or `await`
// replies. The messages received between two awaits form a window. Within a window the order
// of replies to different requests is not part of the contract, so windows are compared per
// request; across windows the order is compared exactly.
import { RpcSerialization } from "effect/rpc";
import { type ChildProcess, execFileSync, spawn } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { connect } from "node:net";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

export const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
export const casesDir = join(dirname(fileURLToPath(import.meta.url)), "cases");

export const serializationNames = ["json", "ndjson", "jsonRpc", "ndJsonRpc"] as const;
export type SerializationName = (typeof serializationNames)[number];
export const transports = ["websocket", "socket", "http"] as const;
export type Transport = (typeof transports)[number];
export const implementations = ["effect", "rust"] as const;
export type Implementation = (typeof implementations)[number];

const serializations: Record<SerializationName, RpcSerialization.RpcSerialization["Service"]> = {
  json: RpcSerialization.json,
  ndjson: RpcSerialization.ndjson,
  jsonRpc: RpcSerialization.jsonRpc(),
  ndJsonRpc: RpcSerialization.ndJsonRpc(),
};

type Step =
  | { readonly send: Record<string, unknown> }
  | { readonly sendRaw: string; readonly repeat?: number }
  | { readonly await: Await };

/**
 * Waits until every listed Exit arrived (or a Defect), at least `messages` frames arrived, a
 * `Ping` sent now is answered (so everything the server did before it is visible), or the server
 * closed the socket.
 */
interface Await {
  readonly exits?: ReadonlyArray<string | number>;
  readonly messages?: number;
  readonly pong?: true;
  readonly close?: true;
}

export interface Case {
  readonly name: string;
  readonly description: string;
  readonly transports?: ReadonlyArray<Transport>;
  readonly serializations?: ReadonlyArray<SerializationName>;
  readonly serverArgs?: ReadonlyArray<string>;
  /** The request path, instead of `/rpc` for websockets and `/http` for HTTP. */
  readonly path?: string;
  /** The HTTP method, instead of `POST`. A `GET` sends no body. */
  readonly method?: string;
  /** Headers on the websocket upgrade or the HTTP POST. */
  readonly transportHeaders?: Record<string, string>;
  /** Why the two servers are known to differ on this case. It is reported, never hidden. */
  readonly knownDiff?: string;
  readonly steps: ReadonlyArray<Step>;
}

export const loadCases = (): Array<Case> =>
  readdirSync(casesDir)
    .filter((file) => file.endsWith(".json"))
    .sort()
    .map((file) => ({
      name: file.replace(/\.json$/, ""),
      ...JSON.parse(readFileSync(join(casesDir, file), "utf8")),
    }));

// --- servers -------------------------------------------------------------------------------

/** A built conformance example: `rpc_conformance_server` or `rpc_conformance_client`. */
export const rustExample = (name: string) =>
  join(root, "target", "debug", "examples", process.platform === "win32" ? `${name}.exe` : name);
const rustBinary = rustExample("rpc_conformance_server");

let built = false;
/** Builds the Rust conformance examples once per process, so a run never uses a stale binary. */
export const buildRust = () => {
  if (built) return;
  built = true;
  const examples = ["rpc_conformance_server", "rpc_conformance_client"].flatMap((name) => [
    "--example",
    name,
  ]);
  execFileSync(
    "cargo",
    ["build", "-q", "-p", "rsfx-core", "--features", "rpc,websocket", ...examples],
    {
      cwd: root,
      stdio: "inherit",
    },
  );
};

export interface Server {
  readonly port: number;
  readonly socketPort: number;
  readonly stop: () => void;
}

export const startServer = async (
  implementation: Implementation,
  serialization: SerializationName,
  args: ReadonlyArray<string> = [],
): Promise<Server> => {
  if (implementation === "rust") buildRust();
  const child: ChildProcess =
    implementation === "effect"
      ? spawn(
          process.execPath,
          [join(root, "conformance", "rpc", "server.ts"), serialization, ...args],
          {
            stdio: ["ignore", "pipe", "pipe"],
          },
        )
      : spawn(rustBinary, [serialization, ...args], { stdio: ["ignore", "pipe", "pipe"] });
  const ports = await new Promise<{ port: number; socketPort: number }>((resolve, reject) => {
    let out = "";
    child.stdout!.on("data", (data) => {
      out += String(data);
      const line = out.split("\n")[0];
      if (out.includes("\n")) resolve(JSON.parse(line));
    });
    child.once("exit", (code) => reject(new Error(`${implementation} server exited with ${code}`)));
  });
  // Handlers that crash on purpose log to stderr; keep it out of the report.
  child.stderr!.resume();
  return { ...ports, stop: () => child.kill() };
};

// --- running a case --------------------------------------------------------------------------

export interface Window {
  readonly sent: Array<string>;
  readonly received: Array<string>;
  /** Both directions in the order they happened, as `-> frame` and `<- frame`. */
  readonly log: Array<string>;
}

const newWindow = (): Window => ({ sent: [], received: [], log: [] });
const receive = (window: Window, frame: string) => {
  window.received.push(frame);
  window.log.push(`<- ${frame.trimEnd()}`);
};

const AWAIT_TIMEOUT_MS = 5000;

class Timeout extends Error {
  readonly what: string;
  constructor(what: string) {
    super(`timed out waiting for ${what}`);
    this.what = what;
  }
}

const requestKey = (decoded: any): string =>
  decoded?.requestId !== undefined
    ? `id:${JSON.stringify(decoded.requestId)}`
    : `tag:${decoded?._tag}`;

/** Runs `steps` and returns the frames sent and received per window. */
export interface RunOptions {
  readonly port: number;
  /** The raw socket protocol's port, for the `socket` transport. */
  readonly socketPort?: number;
  readonly transport: Transport;
  readonly serialization: SerializationName;
  readonly path?: string;
  readonly method?: string;
  readonly transportHeaders?: Record<string, string>;
  /** Ack every chunk as it arrives, as Effect's client does. */
  readonly autoAck?: boolean;
}

export const runCase = async (
  steps: ReadonlyArray<Step>,
  options: RunOptions,
): Promise<Array<Window>> =>
  options.transport === "http" ? runHttp(steps, options) : runSocket(steps, options);

const awaitDone = (step: Await, decoded: Array<any>, count: number) => {
  if (step.close && !decoded.some((message) => message?._tag === "<close>")) return false;
  if (step.pong && !decoded.some((message) => message?._tag === "Pong")) return false;
  if (step.messages !== undefined && count < step.messages) return false;
  for (const id of step.exits ?? []) {
    const done = decoded.some(
      (message) =>
        message?._tag === "Defect" ||
        (message?._tag === "Exit" && String(message.requestId) === String(id)),
    );
    if (!done) return false;
  }
  return true;
};

/** A connection that carries frames. */
interface Link {
  readonly send: (frame: string) => void;
  readonly close: () => void;
}

const openWebsocket = async (
  port: number,
  path: string,
  headers: Record<string, string> | undefined,
  onFrame: (frame: string) => void,
  onClose: (event: string) => void,
): Promise<Link> => {
  // Node's WebSocket (undici) takes upgrade headers, which a browser's cannot.
  const socket = new WebSocket(`ws://127.0.0.1:${port}${path}`, { headers } as any);
  socket.addEventListener("message", (event) =>
    onFrame(typeof event.data === "string" ? event.data : Buffer.from(event.data).toString()),
  );
  socket.addEventListener("close", (event) =>
    onClose(event.reason ? `<close ${event.code} ${event.reason}>` : `<close ${event.code}>`),
  );
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve);
    socket.addEventListener("error", reject);
  });
  return { send: (frame) => socket.send(frame), close: () => socket.close() };
};

/**
 * A raw TCP socket. TCP keeps no message boundaries, so replies are split into the lines the
 * framed serializations write, one frame per line.
 */
const openSocket = async (
  port: number,
  onFrame: (frame: string) => void,
  onClose: (event: string) => void,
): Promise<Link> => {
  const socket = connect({ port, host: "127.0.0.1" });
  let buffer = "";
  socket.setEncoding("utf8");
  socket.on("data", (data: string) => {
    buffer += data;
    let newline = buffer.indexOf("\n");
    while (newline !== -1) {
      onFrame(buffer.slice(0, newline + 1));
      buffer = buffer.slice(newline + 1);
      newline = buffer.indexOf("\n");
    }
  });
  socket.on("close", () => onClose("<close>"));
  await new Promise((resolve, reject) => {
    socket.once("connect", resolve);
    socket.once("error", reject);
  });
  return { send: (frame) => socket.write(frame), close: () => socket.destroy() };
};

const runSocket = async (
  steps: ReadonlyArray<Step>,
  options: RunOptions,
): Promise<Array<Window>> => {
  const parser = serializations[options.serialization].makeUnsafe();
  const decoder = serializations[options.serialization].makeUnsafe();
  const windows: Array<Window> = [newWindow()];
  let decoded: Array<any> = [];
  let notify = () => {};
  let closed = false;
  const onFrame = (frame: string) => {
    if (closed) return;
    receive(windows[windows.length - 1], frame);
    try {
      const messages = decoder.decode(frame) as Array<any>;
      decoded.push(...messages);
      for (const message of messages) {
        if (options.autoAck && message?._tag === "Chunk")
          send(parser.encode({ _tag: "Ack", requestId: message.requestId }) as string);
      }
    } catch {
      decoded.push({ _tag: "Undecodable" });
    }
    notify();
  };
  const onClose = (event: string) => {
    if (closed) return;
    closed = true;
    receive(windows[windows.length - 1], event);
    decoded.push({ _tag: "<close>" });
    notify();
  };
  const link = await (options.transport === "socket"
    ? openSocket(options.socketPort ?? options.port, onFrame, onClose)
    : openWebsocket(
        options.port,
        options.path ?? "/rpc",
        options.transportHeaders,
        onFrame,
        onClose,
      ));
  const send = (frame: string) => {
    windows[windows.length - 1].sent.push(frame);
    windows[windows.length - 1].log.push(`-> ${logged(frame)}`);
    link.send(frame);
  };
  const waitFor = (done: () => boolean, what: string) =>
    new Promise<void>((resolve, reject) => {
      if (done()) return resolve();
      const timer = setTimeout(() => reject(new Timeout(what)), AWAIT_TIMEOUT_MS);
      notify = () => {
        if (!done()) return;
        clearTimeout(timer);
        notify = () => {};
        resolve();
      };
    });
  try {
    for (const step of steps) {
      if ("send" in step) {
        const frame = parser.encode(step.send);
        if (typeof frame !== "string")
          throw new Error(`${options.serialization} cannot encode ${JSON.stringify(step.send)}`);
        send(frame);
      } else if ("sendRaw" in step) send(rawFrame(step));
      else {
        if (step.await.pong) send(parser.encode({ _tag: "Ping" }) as string);
        const window = decoded;
        const count = () => windows[windows.length - 1].received.length;
        await waitFor(() => awaitDone(step.await, window, count()), JSON.stringify(step.await));
        windows.push(newWindow());
        decoded = [];
      }
    }
    // A Ping is answered in order, so its Pong marks the end of what the case caused.
    if (!closed) {
      send(parser.encode({ _tag: "Ping" }) as string);
      const window = decoded;
      await waitFor(() => window.some((message) => message?._tag === "Pong"), "the closing Pong");
    }
  } catch (error) {
    // A server that never answers is behavior worth comparing too, so keep what it did send.
    if (!(error instanceof Timeout)) throw error;
    receive(windows[windows.length - 1], `<timed out waiting for ${error.what}>`);
  } finally {
    closed = true;
    link.close();
  }
  return windows.filter((window) => window.sent.length > 0 || window.received.length > 0);
};

const logged = (frame: string) =>
  frame.length > 1000 ? `<${frame.length} chars: ${frame.slice(0, 40)}...>` : frame.trimEnd();

/** A `sendRaw` frame; `repeat` builds frames too large to keep in a case file. */
const rawFrame = (step: { readonly sendRaw: string; readonly repeat?: number }) =>
  step.sendRaw.repeat(step.repeat ?? 1);

const runHttp = async (steps: ReadonlyArray<Step>, options: RunOptions): Promise<Array<Window>> => {
  const serialization = serializations[options.serialization];
  const windows: Array<Window> = [];
  let batch: Array<unknown> = [];
  let raw: Array<string> = [];
  const flush = async () => {
    if (batch.length === 0 && raw.length === 0) return;
    const body =
      raw.length > 0
        ? raw.join("")
        : (serialization.makeUnsafe().encode(batch.length === 1 ? batch[0] : batch) as string);
    batch = [];
    raw = [];
    const method = options.method ?? "POST";
    const response = await fetch(`http://127.0.0.1:${options.port}${options.path ?? "/http"}`, {
      method,
      body: method === "GET" ? undefined : body,
      headers: { ...options.transportHeaders, "content-type": serialization.contentType },
      signal: AbortSignal.timeout(AWAIT_TIMEOUT_MS),
    });
    const text = await response.text();
    const window = newWindow();
    window.sent.push(body);
    window.log.push(`-> ${logged(body)}`);
    receive(window, `HTTP ${response.status} ${response.headers.get("content-type")}`);
    const frames = serialization.includesFraming
      ? text.split("\n").filter((line) => line.length > 0)
      : splitArray(text);
    for (const frame of frames) receive(window, frame);
    windows.push(window);
  };
  for (const step of steps) {
    if ("send" in step) batch.push(step.send);
    else if ("sendRaw" in step) raw.push(rawFrame(step));
    else await flush();
  }
  await flush();
  return windows;
};

/**
 * An unframed HTTP response or a JSON-RPC batch reply holds several replies in one array, in the
 * order the requests finished, which is not part of the contract. Splitting it keeps each
 * element's exact text while letting the comparison group replies per request.
 */
const splitArray = (text: string): Array<string> => {
  if (!text.startsWith("[") || !text.endsWith("]") || text === "[]") return [text];
  const items: Array<string> = [];
  let depth = 0;
  let inString = false;
  let start = 1;
  for (let i = 1; i < text.length - 1; i++) {
    const char = text[i];
    if (inString) {
      if (char === "\\") i++;
      else if (char === '"') inString = false;
    } else if (char === '"') inString = true;
    else if (char === "[" || char === "{") depth++;
    else if (char === "]" || char === "}") depth--;
    else if (char === "," && depth === 0) {
      items.push(text.slice(start, i));
      start = i + 1;
    }
  }
  items.push(text.slice(start, text.length - 1));
  return ["<array>", ...items];
};

// --- comparing ---------------------------------------------------------------------------------

/**
 * Hides values that differ between any two runs: fiber ids, and trace and span ids the server
 * made up itself. Everything else must match byte for byte.
 */
export const normalize = (frame: string, sentText: string): string =>
  frame
    .replace(/(\\*"fiberId\\*":)\d+/g, "$1<fiber-id>")
    .replace(
      /(\\*"(?:traceId|spanId|parentSpanId)\\*":\\*")([0-9a-f]{16,32})/g,
      (match, prefix, id) => (sentText.includes(id) ? match : `${prefix}<generated-id>`),
    );

const decodeKey = (frame: string, serialization: SerializationName): string => {
  if (frame.startsWith("<")) return `~${frame}`;
  try {
    const decoded = serializations[serialization]
      .makeUnsafe()
      .decode(frame.endsWith("\n") ? frame : `${frame}\n`);
    return decoded.length > 0 ? requestKey(decoded[0]) : "~";
  } catch {
    return "~";
  }
};

/** One frame can carry several replies: lines when framed, or an array, which is one line. */
const splitFrame = (frame: string, serialization: SerializationName): Array<string> => {
  if (frame.startsWith("<")) return [frame];
  if (!serializations[serialization].includesFraming) return splitArray(frame);
  const lines = frame.split("\n").filter((line) => line.length > 0);
  if (lines.length > 1) return ["<lines>", ...lines];
  return lines[0]?.startsWith("[") ? ["<batch>", ...splitArray(lines[0])] : [frame];
};

/** A window in comparable form: replies grouped per request, each request's replies in order. */
export const canonicalWindow = (
  window: Window,
  serialization: SerializationName,
  sentText: string,
) => {
  const received = window.received
    .flatMap((frame) => splitFrame(frame, serialization))
    .map((frame) => normalize(frame, sentText));
  const keyed = received.map((frame, index) => ({
    key: decodeKey(frame, serialization),
    index,
    frame,
  }));
  keyed.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : a.index - b.index));
  return keyed.map(({ frame }) => frame);
};

export interface Comparison {
  readonly pass: boolean;
  readonly effect: Array<Window> | string;
  readonly rust: Array<Window> | string;
  readonly diff: Array<string>;
}

export const compare = (
  effect: Array<Window> | string,
  rust: Array<Window> | string,
  serialization: SerializationName,
  sentText: string,
): Comparison => {
  if (typeof effect === "string" || typeof rust === "string") {
    const diff = [
      typeof effect === "string" ? `effect: ${effect}` : "",
      typeof rust === "string" ? `rust: ${rust}` : "",
    ];
    return { pass: false, effect, rust, diff: diff.filter(Boolean) };
  }
  const diff: Array<string> = [];
  const windows = Math.max(effect.length, rust.length);
  for (let i = 0; i < windows; i++) {
    const a = effect[i] ? canonicalWindow(effect[i], serialization, sentText) : [];
    const b = rust[i] ? canonicalWindow(rust[i], serialization, sentText) : [];
    for (let j = 0; j < Math.max(a.length, b.length); j++) {
      if (a[j] !== b[j])
        diff.push(
          `window ${i} message ${j}\n  effect: ${a[j] ?? "<none>"}\n  rust:   ${b[j] ?? "<none>"}`,
        );
    }
  }
  return { pass: diff.length === 0, effect, rust, diff };
};

/** Replaces `$RUN` so gate and log keys are fresh for every run against a long-lived server. */
export const instantiate = (steps: ReadonlyArray<Step>, run: string): ReadonlyArray<Step> =>
  JSON.parse(JSON.stringify(steps).replaceAll("$RUN", run));
