// Makes one RPC call by hand and prints every message that crosses the wire.
//
//   node conformance/rpc/call.ts <effect|rust|PORT> <Tag> [payload-json]
//     [--serialization json|ndjson|jsonRpc|ndJsonRpc] [--transport websocket|socket|http] [--header name=value ...]
//
// `effect` and `rust` start that conformance server; a number calls a server already listening
// on 127.0.0.1 at that port (/rpc for websockets, /http for HTTP, the port itself for a raw socket).
// Stream chunks are acked.
import {
  implementations,
  runCase,
  type SerializationName,
  serializationNames,
  type Server,
  startServer,
  type Transport,
  transports,
} from "./probe.ts";

const args = process.argv.slice(2);
const headers: Array<[string, string]> = [];
const option = <A extends string>(name: string, choices: ReadonlyArray<A>, fallback: A): A => {
  const index = args.indexOf(name);
  if (index === -1) return fallback;
  const value = args.splice(index, 2)[1];
  const choice = choices.find((choice) => choice === value);
  if (choice === undefined) usage(`${name} must be one of ${choices.join(", ")}`);
  return choice;
};
function usage(message: string): never {
  console.error(
    `${message}\nusage: node conformance/rpc/call.ts <effect|rust|PORT> <Tag> [payload-json] [--serialization <name>] [--transport websocket|socket|http] [--header name=value]`,
  );
  process.exit(2);
}

for (let index = args.indexOf("--header"); index !== -1; index = args.indexOf("--header")) {
  const [name, ...value] = (args.splice(index, 2)[1] ?? "").split("=");
  headers.push([name, value.join("=")]);
}
const serialization: SerializationName = option("--serialization", serializationNames, "ndjson");
const transport: Transport = option("--transport", transports, "websocket");
const [target, tag, payload] = args;
if (!target || !tag) usage("missing server or tag");

const implementation = implementations.find((name) => name === target);
if (!implementation && !/^\d+$/.test(target)) usage(`unknown server ${target}`);
const server: Server = implementation
  ? await startServer(implementation, serialization)
  : { port: Number(target), socketPort: Number(target), stop: () => {} };

try {
  const request = {
    _tag: "Request",
    id: 1,
    tag,
    payload: payload === undefined ? null : JSON.parse(payload),
    headers,
  };
  const windows = await runCase([{ send: request }, { await: { exits: [1] } }], {
    port: server.port,
    socketPort: server.socketPort,
    transport,
    serialization,
    autoAck: true,
  });
  for (const window of windows) for (const line of window.log) console.log(line);
} finally {
  server.stop();
}
