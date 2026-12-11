/** One local Cursor run. The caller supplies an already-confined cwd and a
 * clean environment. This file does not establish OS-level read isolation. */
import { pathToFileURL } from "node:url";

export type Reply = { outcome: "done" | "failed" | "unavailable" | "uncertain"; summary: string };
type CursorRun = { wait(): Promise<{ status: string; result?: string }> };
type CursorAgent = { send(prompt: string): Promise<CursorRun> };
type CursorModule = { Agent: { create(options: {
  apiKey: string; local: { cwd: string; settingSources: []; sandboxOptions: { enabled: true }; enableAgentRetries: false };
}): Promise<CursorAgent> } };

/** Injectable SDK loader permits offline contract tests without a paid turn. */
export async function run(
  prompt: unknown,
  apiKey: string | undefined,
  cwd: string,
  load: () => Promise<CursorModule> = () => import("@cursor/sdk") as Promise<CursorModule>,
): Promise<Reply> {
  if (!apiKey?.trim()) return { outcome: "unavailable", summary: "Cursor API key is absent" };
  if (typeof prompt !== "string" || !prompt.trim() || Buffer.byteLength(prompt) > 65_536) {
    return { outcome: "unavailable", summary: "invalid prompt" };
  }
  let agent: CursorAgent;
  try {
    const sdk = await load();
    agent = await sdk.Agent.create({
      apiKey,
      local: { cwd, settingSources: [], sandboxOptions: { enabled: true }, enableAgentRetries: false },
    });
  } catch {
    return { outcome: "unavailable", summary: "Cursor SDK could not start" };
  }
  // Once send is attempted, a transport error cannot prove that execution
  // did not start; callers must retain the claim rather than retry it.
  try {
    const run = await agent.send(prompt);
    const result = await run.wait();
    if (result.status !== "finished") return { outcome: "failed", summary: "Cursor run did not finish successfully" };
    if (typeof result.result !== "string" || !result.result.trim()) return { outcome: "failed", summary: "Cursor returned no result" };
    return { outcome: "done", summary: result.result.slice(0, 4000) };
  } catch {
    return { outcome: "uncertain", summary: "Cursor run outcome could not be confirmed" };
  }
}

async function main(): Promise<void> {
  if (!process.env.CURSOR_API_KEY?.trim()) {
    process.stdout.write(JSON.stringify({ outcome: "unavailable", summary: "Cursor API key is absent" }));
    return;
  }
  let prompt: unknown;
  try {
    const chunks: Buffer[] = [];
    let size = 0;
    for await (const chunk of process.stdin) {
      const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      size += bytes.length;
      if (size > 66_000) throw new Error("too large");
      chunks.push(bytes);
    }
    const data: unknown = JSON.parse(Buffer.concat(chunks).toString("utf8"));
    if (!data || typeof data !== "object" || Array.isArray(data) || Object.keys(data).join() !== "prompt") throw new Error("invalid");
    prompt = (data as { prompt: unknown }).prompt;
  } catch {
    process.stdout.write(JSON.stringify({ outcome: "unavailable", summary: "invalid input" }));
    return;
  }
  process.stdout.write(JSON.stringify(await run(prompt, process.env.CURSOR_API_KEY, process.cwd())));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await main();
