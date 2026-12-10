// Runs conformance cases against the real Effect RpcServer and the Rust one and diffs every
// message, per transport and serialization.
//
//   node conformance/rpc/diff.ts [case ...] [--transport websocket|http] [--serialization <name>] [--show]
//
// `--show` prints both servers' messages for every pair, not only for the ones that differ.
import {
  type Case,
  compare,
  implementations,
  instantiate,
  loadCases,
  runCase,
  type SerializationName,
  serializationNames,
  type Server,
  startServer,
  type Transport,
  transports,
  type Window,
} from "./probe.ts";

const args = process.argv.slice(2);
const option = (name: string) => {
  const index = args.indexOf(name);
  return index === -1 ? undefined : args.splice(index, 2)[1];
};
const onlyTransport = option("--transport");
const onlySerialization = option("--serialization");
const show = args.includes("--show");
const names = args.filter((arg) => !arg.startsWith("--"));

const cases = loadCases().filter((testCase) => names.length === 0 || names.includes(testCase.name));
if (cases.length === 0) {
  console.error(`no case matches ${names.join(", ")}`);
  process.exit(2);
}

const servers = new Map<string, Promise<Server>>();
const server = (
  implementation: string,
  serialization: SerializationName,
  serverArgs: ReadonlyArray<string>,
) => {
  const key = [implementation, serialization, ...serverArgs].join(" ");
  let started = servers.get(key);
  if (!started) {
    started = startServer(implementation as "effect" | "rust", serialization, serverArgs);
    servers.set(key, started);
  }
  return started;
};

const print = (label: string, windows: Array<Window> | string) => {
  console.log(`  ${label}:`);
  if (typeof windows === "string") return console.log(`    ${windows}`);
  windows.forEach((window, index) => {
    for (const line of window.log) console.log(`    ${index} ${line}`);
  });
};

const pairs = (testCase: Case) =>
  (testCase.transports ?? transports)
    .filter((transport) => !onlyTransport || transport === onlyTransport)
    .flatMap((transport) =>
      (testCase.serializations ?? serializationNames)
        .filter((serialization) => !onlySerialization || serialization === onlySerialization)
        // TCP keeps no message boundaries, so the raw socket needs a framed serialization.
        .filter((serialization) => transport !== "socket" || serialization.startsWith("nd"))
        .map((serialization) => ({ transport, serialization })),
    );

let run = 0;
const totals = { pass: 0, known: 0, fail: 0 };
try {
  for (const testCase of cases) {
    for (const { transport, serialization } of pairs(testCase)) {
      const steps = instantiate(
        testCase.steps,
        `${testCase.name}-${transport}-${serialization}-${run++}`,
      );
      const results = await Promise.all(
        implementations.map(async (implementation) => {
          try {
            const { port, socketPort } = await server(
              implementation,
              serialization,
              testCase.serverArgs ?? [],
            );
            return {
              windows: await runCase(steps, {
                port,
                socketPort,
                transport: transport as Transport,
                serialization,
                path: testCase.path,
                transportHeaders: testCase.transportHeaders,
                method: testCase.method,
              }),
            };
          } catch (error) {
            return { windows: `error: ${error instanceof Error ? error.message : String(error)}` };
          }
        }),
      );
      const sentText = JSON.stringify(steps);
      const comparison = compare(results[0].windows, results[1].windows, serialization, sentText);
      const status = comparison.pass ? "pass" : testCase.knownDiff ? "known" : "fail";
      totals[status]++;
      console.log(`${status.padEnd(5)} ${testCase.name} ${transport} ${serialization}`);
      if (!comparison.pass && testCase.knownDiff)
        console.log(`  known difference: ${testCase.knownDiff}`);
      if (!comparison.pass)
        for (const line of comparison.diff) console.log(`  ${line.replaceAll("\n", "\n  ")}`);
      if (show || !comparison.pass) {
        print("effect", comparison.effect);
        print("rust", comparison.rust);
      }
    }
  }
} finally {
  for (const started of servers.values())
    started.then(
      (running) => running.stop(),
      () => {},
    );
}
console.log(`\n${totals.pass} pass, ${totals.known} known differences, ${totals.fail} fail`);
process.exitCode = totals.fail > 0 ? 1 : 0;
