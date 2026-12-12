// Groups merged from one engine group, as Amberite's Core and App merge the engine's RPCs into
// their own and add their own middleware. crates/engine registers each shared handler once, and
// crates/hosts includes them in both hosts' servers. Real Effect must not tell either host from
// its Effect twin, rpc/hosts.ts, and a Rust client must get each group's own middleware errors.
// `engine.presence` answers with types whose home is Rust, from two crates (crates/presence and
// crates/catalog), which the generated Rust uses as themselves.

import { type ChildProcess, execFileSync, spawn, spawnSync } from "node:child_process";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";
import { compare, runCase, type Window } from "../rpc/probe.ts";
import { runHostCalls } from "./rpc/hosts.ts";
import { LOCKED, NOBODY, SEEDED, UNKNOWN, type Line } from "./rpc/calls.ts";

const workspace = import.meta.dirname;
const exe = process.platform === "win32" ? ".exe" : "";
const hosts = join(workspace, "target", "debug", `hosts${exe}`);

// Every host started, so one still runs to be stopped when the other fails to start.
const children: Array<ChildProcess> = [];

const start = async (command: string, args: ReadonlyArray<string>) => {
  const child = spawn(command, args, { stdio: ["ignore", "pipe", "ignore"] });
  children.push(child);
  const port = await new Promise<number>((resolve, reject) => {
    child.stdout.once("data", (data) => resolve(JSON.parse(String(data).split("\n")[0]!).port));
    child.once("exit", (code) => reject(new Error(`${command} exited with ${code}`)));
  });
  return { port };
};

let effect: Awaited<ReturnType<typeof start>>;
let rust: Awaited<ReturnType<typeof start>>;

beforeAll(async () => {
  const build = spawnSync("cargo", ["build", "-p", "hosts"], {
    cwd: workspace,
    env: { ...process.env, CARGO_TERM_COLOR: "never" },
    encoding: "utf8",
  });
  if (build.status !== 0) throw new Error(build.stderr);
  [effect, rust] = await Promise.all([
    start(process.execPath, [join(workspace, "rpc", "hosts.ts")]),
    start(hosts, ["serve"]),
  ]);
}, 900_000);

afterAll(() => {
  for (const child of children) child.kill();
});

const rustCalls = (port: number): Array<Line> =>
  execFileSync(hosts, ["call", String(port)], { encoding: "utf8" })
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as Line);

describe("an engine's handlers, served once for two merged groups", () => {
  it("Effect's client gets the same from both Rust hosts", async () => {
    const expected = await runHostCalls(effect.port);
    // Each group fails an anonymous call with its own middleware's error.
    const failure = (call: string) => expected.find((line) => line.call === call)?.failure;
    expect(failure("core-install-anonymous")).toMatchObject({ _tag: "Unauthorized" });
    expect(failure("desktop-install-anonymous")).toMatchObject({ _tag: "SessionExpired" });
    expect(failure("core-install-locked")).toMatchObject({ _tag: "TodoLocked" });
    // The group's middleware runs first, then the RPC's own; neither runs where it isn't listed.
    expect(failure("core-audit-anonymous")).toMatchObject({ _tag: "Unauthorized" });
    expect(failure("core-audit-unaudited")).toMatchObject({ _tag: "AuditDenied" });
    expect(expected.find((line) => line.call === "core-audit")?.ok).toEqual({
      remote: false,
      surface: "core",
      middleware: ["acme/Audited", "acme/CoreAuth"],
    });
    expect(expected.find((line) => line.call === "core-status")?.ok).toBe("serving");
    expect(expected.find((line) => line.call === "core-presence")?.ok).toMatchObject({
      status: { user_id: "a1B2c3D4", last_update: "2026-12-11T10:00:00.000Z" },
      playing: { id: "1.21.4", stable: true },
    });
    expect(await runHostCalls(rust.port)).toEqual(expected);
  });

  it("the Rust client gets each group's failures as Effect's client does", async () => {
    const expected = await runHostCalls(effect.port);
    expect(rustCalls(effect.port)).toEqual(expected);
    expect(rustCalls(rust.port)).toEqual(expected);
  });

  const request = (id: number, tag: string, payload: unknown, headers: Array<[string, string]>) => ({
    send: { _tag: "Request", id, tag, payload, headers },
  });
  const user: Array<[string, string]> = [
    ["x-user", "ann"],
    ["x-session", "s1"],
  ];
  const steps = [
    request(1, "engine.install", { id: SEEDED }, user),
    request(2, "engine.install", { id: LOCKED }, user),
    request(3, "engine.install", { id: UNKNOWN }, []),
    request(4, "engine.progress", { id: UNKNOWN }, user),
    request(5, "engine.progress", { id: SEEDED }, []),
    request(6, "engine.presence", { user: "a1B2c3D4" }, user),
    // The Rust type's own check, which the generated payload keeps.
    request(7, "engine.presence", { user: "short" }, user),
    // A payload that is the Rust type itself, which serde alone would take.
    request(8, "engine.whois", "a1B2c3D4", user),
    request(9, "engine.whois", "x", user),
    request(10, "engine.whois", NOBODY, user),
    // Each group's copy of an RPC: its annotations and middleware keys there.
    request(11, "engine.remote", null, user),
    request(12, "engine.local", null, user),
    { await: { exits: [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12] } },
  ];
  // The value a request's successful Exit carries, among the JSON frames received.
  const success = (windows: Array<Window> | string, id: number): unknown => {
    if (typeof windows === "string") return windows;
    const messages = windows
      .flatMap((window) => window.received)
      .flatMap((frame) => {
        try {
          return [JSON.parse(frame)].flat();
        } catch {
          return [];
        }
      });
    return messages.find((message) => message?._tag === "Exit" && message.requestId === id)?.exit
      .value;
  };
  const middleware = { core: "acme/CoreAuth", desktop: "acme/DesktopSession" } as const;
  for (const path of ["core", "desktop"] as const) {
    it(`both servers send the same messages for ${path}`, async () => {
      const options = { transport: "websocket", serialization: "json", autoAck: true } as const;
      const [fromEffect, fromRust] = await Promise.all([
        runCase(steps, { ...options, port: effect.port, path: `/${path}` }),
        runCase(steps, { ...options, port: rust.port, path: `/${path}` }),
      ]);
      expect(compare(fromEffect, fromRust, "json", "").diff).toEqual([]);
      expect(JSON.stringify(fromEffect)).not.toContain("timed out");
      const view = { surface: path, middleware: [middleware[path]] };
      expect(success(fromRust, 11)).toEqual({ remote: true, ...view });
      expect(success(fromRust, 12)).toEqual({ remote: false, ...view });
    });
  }
});
