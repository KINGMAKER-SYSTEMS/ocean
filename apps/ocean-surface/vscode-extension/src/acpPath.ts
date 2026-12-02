import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { delimiter, join, resolve } from "node:path";
import * as vscode from "vscode";

export function resolveOceanAcpPath(): string {
  const config = vscode.workspace.getConfiguration("ocean");
  const configured = config.get<string>("acp.path", "").trim();
  if (configured && existsSync(configured)) {
    return configured;
  }

  const binary = process.platform === "win32" ? "ocean-acp.exe" : "ocean-acp";
  // __dirname is apps/ocean-surface/vscode-extension/dist in the bundle.
  const runtime = resolve(__dirname, "..", "..", "..", "..", "platform", "ocean-os");
  const candidates = [
    join(runtime, "target", "release", binary),
    join(runtime, "target", "debug", binary),
    ...(process.env.PATH ?? "")
      .split(delimiter)
      .filter(Boolean)
      .map((dir) => join(dir, binary)),
    join(homedir(), ".cargo", "bin", binary),
  ];

  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }

  throw new Error(
    "ocean-acp binary not found. Build it: `cargo build -p ocean-acp --release` in platform/ocean-os, " +
      "then set ocean.acp.path in settings.",
  );
}
