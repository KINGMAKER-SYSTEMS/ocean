import { spawn, type ChildProcess } from "node:child_process";
import { Readable, Writable } from "node:stream";
import {
  ClientSideConnection,
  ndJsonStream,
  PROTOCOL_VERSION,
  type InitializeResponse,
  type ListSessionsResponse,
  type LoadSessionResponse,
  type NewSessionResponse,
  type PromptResponse,
  type SessionModeState,
  type Stream,
  type TerminalOutputResponse,
} from "@agentclientprotocol/sdk";
import * as vscode from "vscode";
import { OceanAcpClient, type SessionUpdateListener } from "./acpClient";
import {
  FileSystemHandler,
  type AppliedFileEditListener,
} from "./handlers/filesystem";
import { TerminalHandler } from "./handlers/terminal";
import { PermissionHandler } from "./handlers/permissions";
import { log, logError, logTraffic } from "./logger";
import { workspaceRoot } from "./editorContext";
import { version as extensionVersion } from "../package.json";
import { resolveOceanAcpPath } from "./acpPath";

export type ConnectionStateListener = (connected: boolean) => void;

export interface OceanModelOption {
  id: string;
  name: string;
  description?: string | null;
  ready?: boolean;
  effortLevels?: string[];
}

export interface OceanSettingsSnapshot {
  daemonUrl: string;
  acpPath: string;
  resolvedAcpPath: string;
  autoApprovePermissions: string;
  injectEditorContext: boolean;
  logTraffic: boolean;
  thinkingLevel: string;
}

export class OceanConnection {
  private process: ChildProcess | null = null;
  private connection: ClientSideConnection | null = null;
  private client: OceanAcpClient | null = null;
  private initResponse: InitializeResponse | null = null;
  private sessionId: string | null = null;
  private currentModeId: string | null = null;
  private availableModes: OceanModelOption[] = [];
  private readonly fsHandler: FileSystemHandler;
  private readonly terminalHandler = new TerminalHandler();
  private readonly permissionHandler = new PermissionHandler();

  constructor(
    private readonly onSessionUpdate: SessionUpdateListener,
    private readonly onConnectionStateChange?: ConnectionStateListener,
    onAppliedFileEdit?: AppliedFileEditListener,
  ) {
    this.fsHandler = new FileSystemHandler(onAppliedFileEdit);
  }

  get connected(): boolean {
    return this.connection !== null;
  }

  get currentSessionId(): string | null {
    return this.sessionId;
  }

  get agentInfo(): InitializeResponse["agentInfo"] | undefined {
    return this.initResponse?.agentInfo;
  }

  get currentModelId(): string | null {
    return this.currentModeId;
  }

  get modelOptions(): OceanModelOption[] {
    return this.availableModes;
  }

  get supportsLoadSession(): boolean {
    return Boolean(this.initResponse?.agentCapabilities?.loadSession);
  }

  get supportsListSessions(): boolean {
    return Boolean(this.initResponse?.agentCapabilities?.sessionCapabilities?.list);
  }

  get settings(): OceanSettingsSnapshot {
    const config = vscode.workspace.getConfiguration("ocean");
    return {
      daemonUrl: config.get<string>("daemon.url", "http://127.0.0.1:4780"),
      acpPath: config.get<string>("acp.path", ""),
      resolvedAcpPath: safeResolveOceanAcpPath(),
      autoApprovePermissions: config.get<string>("autoApprovePermissions", "ask"),
      injectEditorContext: config.get<boolean>("injectEditorContext", true),
      logTraffic: config.get<boolean>("logTraffic", false),
      thinkingLevel: config.get<string>("thinkingLevel", ""),
    };
  }

  async connect(): Promise<void> {
    if (this.connection) {
      return;
    }

    await this.ensureDaemonHealthy();

    const binary = resolveOceanAcpPath();
    const config = vscode.workspace.getConfiguration("ocean");
    const daemonUrl = config.get<string>("daemon.url", "http://127.0.0.1:4780");

    log(`Spawning ocean-acp: ${binary}`);
    this.process = spawn(binary, ["--daemon-url", daemonUrl], {
      stdio: ["pipe", "pipe", "pipe"],
      env: {
        ...process.env,
        OCEAN_ACP_CLIENT_TYPE: "acp-vscode",
        OCEAN_ACP_LOG: process.env.OCEAN_ACP_LOG ?? "info",
      },
    });

    // Node emits `error` (e.g. ENOENT) on the child when the binary cannot be
    // spawned; without a listener this surfaces as an uncaught exception in the
    // extension host and `this.process` stays set. Drop the dead process, fail
    // the in-flight connect attempt, and surface the build/settings hint.
    const child = this.process;
    let failConnect: ((error: Error) => void) | undefined;
    const spawnFailure = new Promise<never>((_, reject) => {
      failConnect = reject;
    });
    child.on("error", (error: NodeJS.ErrnoException) => {
      const rejectConnect = failConnect;
      failConnect = undefined;
      if (this.process === child) {
        this.process = null;
        this.teardownConnection();
      }
      logError("ocean-acp process error", error);
      if (!rejectConnect) {
        return;
      }
      const message =
        "Failed to start ocean-acp. Build it: `cargo build -p ocean-acp --release` in platform/ocean-os, " +
        "then set ocean.acp.path in settings.";
      void vscode.window.showErrorMessage(message, "Copy command").then((pick) => {
        if (pick === "Copy command") {
          void vscode.env.clipboard.writeText("cargo build -p ocean-acp --release");
        }
      });
      rejectConnect(
        error.code === "ENOENT"
          ? new Error(`${message} (${String(error)})`)
          : error,
      );
    });

    this.process.stderr?.on("data", (chunk: Buffer) => {
      log(`[ocean-acp stderr] ${chunk.toString().trim()}`);
    });

    child.on("exit", (code, signal) => {
      log(`ocean-acp exited (code=${code}, signal=${signal ?? "none"})`);
      if (this.process === child) {
        this.process = null;
        this.teardownConnection();
      }
    });

    if (!this.process.stdout || !this.process.stdin) {
      throw new Error("ocean-acp missing stdio streams");
    }

    const readable = Readable.toWeb(this.process.stdout) as ReadableStream;
    const writable = Writable.toWeb(this.process.stdin) as WritableStream;
    const stream = this.tapStream(ndJsonStream(writable, readable));

    this.client = new OceanAcpClient(
      this.fsHandler,
      this.terminalHandler,
      this.permissionHandler,
      this.onSessionUpdate,
    );

    this.connection = new ClientSideConnection((agent) => {
      this.client?.setAgent(agent);
      return this.client!;
    }, stream);

    const initialize = this.connection.initialize({
      protocolVersion: PROTOCOL_VERSION,
      clientInfo: {
        name: "ocean-vscode",
        version: extensionVersion,
      },
      clientCapabilities: {
        fs: { readTextFile: true, writeTextFile: true },
        terminal: true,
      },
    });

    // If the process never starts (ENOENT) the initialize handshake can never
    // complete; fail fast with the spawn error instead of hanging until the
    // protocol timeout. Clear the failover in `finally` so a later process
    // error (e.g. EADDRINUSE after a restart) is logged, not swallowed by an
    // unhandled rejection in the race.
    try {
      this.initResponse = await Promise.race([initialize, spawnFailure]);
    } finally {
      failConnect = undefined;
    }

    log(
      `Connected to ${this.initResponse.agentInfo?.name ?? "Ocean"} ` +
        `v${this.initResponse.agentInfo?.version ?? "?"}`,
    );
    await vscode.commands.executeCommand("setContext", "ocean.connected", true);
    this.onConnectionStateChange?.(true);
  }

  async newSession(): Promise<NewSessionResponse> {
    if (!this.connection) {
      throw new Error("Not connected");
    }
    const cwd = workspaceRoot();
    const response = await this.connection.newSession({ cwd, mcpServers: [] });
    this.sessionId = response.sessionId;
    this.captureModeState(response.modes);
    log(`New session: ${this.sessionId} (cwd=${cwd})`);
    return response;
  }

  async loadSession(sessionId: string): Promise<LoadSessionResponse> {
    if (!this.connection) {
      throw new Error("Not connected");
    }
    const trimmed = sessionId.trim();
    if (!trimmed) {
      throw new Error("Missing session id");
    }
    const cwd = workspaceRoot();
    this.sessionId = trimmed;
    const response = await this.connection.loadSession({
      sessionId: trimmed,
      cwd,
      mcpServers: [],
    });
    this.captureModeState(response.modes);
    log(`Loaded session: ${this.sessionId} (cwd=${cwd})`);
    this.onConnectionStateChange?.(this.connected);
    return response;
  }

  async listSessions(cursor?: string | null): Promise<ListSessionsResponse> {
    if (!this.connection) {
      throw new Error("Not connected");
    }
    return this.connection.listSessions({
      cwd: workspaceRoot(),
      cursor: cursor ?? null,
    });
  }

  async setModel(modelId: string): Promise<void> {
    const trimmed = modelId.trim();
    if (!this.connection || !this.sessionId || !trimmed) {
      throw new Error("No active session");
    }
    await this.connection.setSessionMode({
      sessionId: this.sessionId,
      modeId: trimmed,
    });
    this.currentModeId = trimmed;
    this.onConnectionStateChange?.(this.connected);
  }

  setCurrentMode(modeId: string): void {
    this.currentModeId = modeId;
    this.onConnectionStateChange?.(this.connected);
  }

  async prompt(text: string): Promise<PromptResponse> {
    if (!this.connection || !this.sessionId) {
      throw new Error("No active session");
    }
    await vscode.commands.executeCommand("setContext", "ocean.turnInProgress", true);
    try {
      const thinkingLevel = this.settings.thinkingLevel.trim();
      return await this.connection.prompt({
        sessionId: this.sessionId,
        _meta: thinkingLevel
          ? { ocean: { thinking_level: thinkingLevel } }
          : undefined,
        prompt: [{ type: "text", text }],
      });
    } finally {
      await vscode.commands.executeCommand("setContext", "ocean.turnInProgress", false);
    }
  }

  async cancelTurn(): Promise<void> {
    if (!this.connection || !this.sessionId) {
      return;
    }
    await this.connection.cancel({ sessionId: this.sessionId });
  }

  terminalSnapshot(terminalId: string): TerminalOutputResponse | null {
    return this.terminalHandler.snapshot(terminalId);
  }

  disconnect(): void {
    this.connection = null;
    this.sessionId = null;
    this.initResponse = null;
    this.currentModeId = null;
    this.availableModes = [];
    this.terminalHandler.dispose();
    if (this.process) {
      this.process.kill();
      this.process = null;
    }
    void vscode.commands.executeCommand("setContext", "ocean.connected", false);
    void vscode.commands.executeCommand("setContext", "ocean.turnInProgress", false);
    this.onConnectionStateChange?.(false);
  }

  private tapStream(stream: Stream): Stream {
    const config = vscode.workspace.getConfiguration("ocean");
    if (!config.get<boolean>("logTraffic", false)) {
      return stream;
    }

    const sendTap = new TransformStream({
      transform(chunk, controller) {
        logTraffic("send", chunk);
        controller.enqueue(chunk);
      },
    });
    const recvTap = new TransformStream({
      transform(chunk, controller) {
        logTraffic("recv", chunk);
        controller.enqueue(chunk);
      },
    });

    void sendTap.readable
      .pipeTo(stream.writable)
      .catch((error) => logError("ACP send tap error", error));
    void stream.readable
      .pipeTo(recvTap.writable)
      .catch((error) => logError("ACP recv tap error", error));

    return { writable: sendTap.writable, readable: recvTap.readable };
  }

  private captureModeState(modes: SessionModeState | null | undefined): void {
    if (!modes) {
      this.currentModeId = null;
      this.availableModes = [];
      return;
    }
    this.currentModeId = modes.currentModeId;
    this.availableModes = modes.availableModes.map((mode) => {
      const ocean = mode._meta?.ocean;
      const metadata: Record<string, unknown> =
        ocean && typeof ocean === "object" && !Array.isArray(ocean)
          ? ocean as Record<string, unknown>
          : {};
      return {
        id: mode.id,
        name: mode.name,
        description: mode.description,
        ready: typeof metadata.ready === "boolean" ? metadata.ready : undefined,
        effortLevels: Array.isArray(metadata.effort_levels)
          ? metadata.effort_levels.filter((level: unknown): level is string => typeof level === "string")
          : undefined,
      };
    });
  }

  private async ensureDaemonHealthy(): Promise<void> {
    const config = vscode.workspace.getConfiguration("ocean");
    const daemonUrl = config.get<string>("daemon.url", "http://127.0.0.1:4780");
    const healthUrl = `${daemonUrl.replace(/\/$/, "")}/health`;

    try {
      const response = await fetch(healthUrl, { signal: AbortSignal.timeout(3000) });
      if (!response.ok) {
        throw new Error(`HTTP ${response.status}`);
      }
    } catch (error) {
      const message =
        "Ocean daemon is not reachable. Start it from ocean-os: `./target/release/ocean-daemon`";
      const pick = await vscode.window.showErrorMessage(message, "Copy command");
      if (pick === "Copy command") {
        await vscode.env.clipboard.writeText("cargo run -p ocean-daemon --release");
      }
      throw new Error(`${message} (${String(error)})`);
    }
  }

  private teardownConnection(): void {
    this.connection = null;
    this.sessionId = null;
    void vscode.commands.executeCommand("setContext", "ocean.connected", false);
    this.onConnectionStateChange?.(false);
  }
}

function safeResolveOceanAcpPath(): string {
  try {
    return resolveOceanAcpPath();
  } catch {
    return "not found";
  }
}
