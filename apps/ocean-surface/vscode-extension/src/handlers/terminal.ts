import * as vscode from "vscode";
import { spawn, type ChildProcess } from "node:child_process";
import { StringDecoder } from "node:string_decoder";
import type {
  CreateTerminalRequest,
  CreateTerminalResponse,
  KillTerminalRequest,
  KillTerminalResponse,
  ReleaseTerminalRequest,
  ReleaseTerminalResponse,
  TerminalOutputRequest,
  TerminalOutputResponse,
  WaitForTerminalExitRequest,
  WaitForTerminalExitResponse,
} from "@agentclientprotocol/sdk";
import { log, logError } from "../logger";

interface ManagedTerminal {
  id: string;
  process: ChildProcess;
  output: TerminalOutputBuffer;
  exitCode: number | null;
  exitSignal: string | null;
  exited: boolean;
  exitPromise: Promise<void>;
  terminal: vscode.Terminal;
  writeEmitter: vscode.EventEmitter<string>;
  released: boolean;
}

export class TerminalHandler {
  private terminals = new Map<string, ManagedTerminal>();
  private nextId = 1;

  async createTerminal(params: CreateTerminalRequest): Promise<CreateTerminalResponse> {
    const terminalId = `term_${this.nextId++}`;
    const outputByteLimit = params.outputByteLimit ?? 1024 * 1024;
    log(
      `createTerminal: ${params.command} ${(params.args ?? []).join(" ")} (id=${terminalId})`,
    );

    const env: Record<string, string> = { ...(process.env as Record<string, string>) };
    if (params.env) {
      for (const entry of params.env) {
        env[entry.name] = entry.value;
      }
    }

    const child = spawn(params.command, params.args ?? [], {
      cwd: params.cwd || undefined,
      env,
      shell: false,
      stdio: ["pipe", "pipe", "pipe"],
    });

    const writeEmitter = new vscode.EventEmitter<string>();
    const pty: vscode.Pseudoterminal = {
      onDidWrite: writeEmitter.event,
      open() {
        writeEmitter.fire(`$ ${params.command} ${(params.args ?? []).join(" ")}\r\n`);
      },
      close() {},
    };
    const terminal = vscode.window.createTerminal({ name: `Ocean: ${params.command}`, pty });

    let resolveExit: () => void;
    const exitPromise = new Promise<void>((resolve) => {
      resolveExit = resolve;
    });

    const managed: ManagedTerminal = {
      id: terminalId,
      process: child,
      output: new TerminalOutputBuffer(outputByteLimit),
      exitCode: null,
      exitSignal: null,
      exited: false,
      exitPromise,
      terminal,
      writeEmitter,
      released: false,
    };
    this.terminals.set(terminalId, managed);

    // The closure below captures the emitter; assign output plumbing after
    // the managed record exists so post-release writes skip the disposed one.
    const appendOutput = (text: string) => {
      if (!managed.released) {
        writeEmitter.fire(text.replace(/\n/g, "\r\n"));
      }
      managed.output.append(text);
    };

    for (const stream of [child.stdout, child.stderr]) {
      const decoder = new StringDecoder("utf8");
      stream?.on("data", (data: Buffer) => appendOutput(decoder.write(data)));
      stream?.on("end", () => appendOutput(decoder.end()));
    }

    child.on("close", (code, signal) => {
      managed.exitCode = code;
      managed.exitSignal = signal;
      managed.exited = true;
      resolveExit();
    });
    child.on("error", (error) => {
      appendOutput(`${error.message}\n`);
      managed.exited = true;
      resolveExit();
    });

    return { terminalId };
  }

  snapshot(terminalId: string): TerminalOutputResponse | null {
    const managed = this.terminals.get(terminalId);
    if (!managed) {
      return null;
    }
    const response: TerminalOutputResponse = {
      output: managed.output.snapshot(),
      truncated: managed.output.truncated,
    };
    if (managed.exited) {
      response.exitStatus = {
        exitCode: managed.exitCode,
        signal: managed.exitSignal,
      };
    }
    return response;
  }

  async terminalOutput(params: TerminalOutputRequest): Promise<TerminalOutputResponse> {
    const response = this.snapshot(params.terminalId);
    if (!response) {
      throw new Error(`Terminal not found: ${params.terminalId}`);
    }
    return response;
  }

  async waitForTerminalExit(
    params: WaitForTerminalExitRequest,
  ): Promise<WaitForTerminalExitResponse> {
    const managed = this.terminals.get(params.terminalId);
    if (!managed) {
      throw new Error(`Terminal not found: ${params.terminalId}`);
    }
    await managed.exitPromise;
    return { exitCode: managed.exitCode, signal: managed.exitSignal };
  }

  async killTerminal(params: KillTerminalRequest): Promise<KillTerminalResponse> {
    const managed = this.terminals.get(params.terminalId);
    if (!managed) {
      throw new Error(`Terminal not found: ${params.terminalId}`);
    }
    try {
      managed.process.kill("SIGTERM");
    } catch (error) {
      logError(`Failed to kill terminal ${params.terminalId}`, error);
    }
    return {};
  }

  private disposeTerminal(managed: ManagedTerminal): void {
    managed.released = true;
    try {
      managed.terminal.dispose();
    } catch (error) {
      logError(`Failed to dispose terminal ${managed.id}`, error);
    }
    try {
      managed.writeEmitter.dispose();
    } catch (error) {
      logError(`Failed to dispose terminal emitter ${managed.id}`, error);
    }
  }

  async releaseTerminal(params: ReleaseTerminalRequest): Promise<ReleaseTerminalResponse> {
    const managed = this.terminals.get(params.terminalId);
    if (!managed) {
      throw new Error(`Terminal not found: ${params.terminalId}`);
    }
    if (!managed.exited) {
      try {
        managed.process.kill("SIGTERM");
      } catch {
        // ignore
      }
    }
    this.disposeTerminal(managed);
    this.terminals.delete(params.terminalId);
    return {};
  }

  dispose(): void {
    for (const managed of this.terminals.values()) {
      try {
        if (!managed.exited) {
          managed.process.kill("SIGKILL");
        }
      } catch {
        // ignore
      }
      this.disposeTerminal(managed);
    }
    this.terminals.clear();
  }
}

interface OutputChunk {
  data: Buffer;
  next?: OutputChunk;
}

// A linked queue avoids shifting or rescanning the retained capture on each event.
class TerminalOutputBuffer {
  private head?: OutputChunk;
  private tail?: OutputChunk;
  private bytes = 0;
  truncated = false;

  constructor(private readonly byteLimit: number) {}

  append(text: string): void {
    if (!text) return;
    const chunk: OutputChunk = { data: Buffer.from(text, "utf8") };
    if (this.tail) this.tail.next = chunk;
    else this.head = chunk;
    this.tail = chunk;
    this.bytes += chunk.data.length;

    while (this.head && this.bytes > this.byteLimit) {
      this.truncated = true;
      const data = this.head.data;
      const excess = this.bytes - this.byteLimit;
      if (data.length <= excess) {
        this.bytes -= data.length;
        this.head = this.head.next;
        if (!this.head) this.tail = undefined;
      } else {
        // Discard a partial leading code point too: capture must remain valid UTF-8.
        let offset = Math.ceil(excess);
        while (offset < data.length && (data[offset] & 0xc0) === 0x80) offset++;
        this.head.data = data.subarray(offset);
        this.bytes -= offset;
      }
    }
  }

  snapshot(): string {
    const chunks: string[] = [];
    for (let chunk = this.head; chunk; chunk = chunk.next) {
      chunks.push(chunk.data.toString("utf8"));
    }
    return chunks.join("");
  }
}
