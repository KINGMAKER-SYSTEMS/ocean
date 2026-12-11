import assert from "node:assert/strict";
import test from "node:test";
import { spawnSync } from "node:child_process";
import { run } from "./index.ts";

test("missing key skips before loading SDK", async () => {
  let loaded = false;
  const result = await run("work", undefined, "/checkout", async () => { loaded = true; throw Error(); });
  assert.equal(result.outcome, "unavailable");
  assert.equal(loaded, false);
});

test("local agent is sandboxed, settings disabled, and receives the requested work", async () => {
  let options: unknown;
  let prompt: unknown;
  const result = await run("work", "secret", "/checkout", async () => ({ Agent: { async create(value) {
    options = value;
    return { async send(value) { prompt = value; return { async wait() { return { status: "finished", result: "done" }; } }; } };
  } } }));
  assert.deepEqual(options, { apiKey: "secret", local: { cwd: "/checkout", settingSources: [], sandboxOptions: { enabled: true }, enableAgentRetries: false } });
  assert.equal(prompt, "work");
  assert.deepEqual(result, { outcome: "done", summary: "done" });
});

test("post-send exceptions stay uncertain; terminal errors fail", async () => {
  const throwing = async () => ({ Agent: { async create() { return { async send() { throw Error("secret"); } }; } } });
  assert.deepEqual(await run("work", "key", "/checkout", throwing), { outcome: "uncertain", summary: "Cursor run outcome could not be confirmed" });
  const failed = async () => ({ Agent: { async create() { return { async send() { return { async wait() { return { status: "error" }; } }; } }; } } });
  assert.equal((await run("work", "key", "/checkout", failed)).outcome, "failed");
});

test("standalone missing-key path emits one clean result", () => {
  const result = spawnSync(process.execPath, ["--experimental-strip-types", new URL("./index.ts", import.meta.url).pathname], { env: { PATH: process.env.PATH }, encoding: "utf8" });
  assert.equal(result.status, 0);
  assert.equal(JSON.parse(result.stdout).outcome, "unavailable");
});
