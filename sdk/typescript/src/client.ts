/**
 * Harness client: handshake, request/reply correlation, and event streaming.
 */

import net from "node:net";
import { EventEmitter } from "node:events";
import { NdjsonDecoder, encodeFrame } from "./framing.js";
import { apiSocketPath, transportEndpoint, type RayuProduct } from "./sockets.js";
import { launchInstance, type LaunchOptions, type LaunchedInstance } from "./launch.js";
import { HarnessError } from "./errors.js";
import { ToolCallbacks, prepareTools, type SessionToolsOptions, type ToolResult } from "./tools.js";
import {
  assertRetryCount,
  buildStructuredCorrectionPrompt,
  buildStructuredPrompt,
  compileStructuredSchema,
  StructuredOutputError,
  validateStructuredText,
  type StructuredOutputAttempt,
  type StructuredOutputSchema,
} from "./structured.js";
import {
  API_VERSION_MAJOR,
  CAPABILITIES_CAPABILITY,
  CONFIG_CAPABILITY,
  type AppletAction,
  type AnyApiEvent,
  type ApiEvent,
  type ApiRequest,
  type CapabilitiesPayload,
  type ConfigStatePayload,
  type ContextUsage,
  type ExternalProjectInfo,
  type FileChangeActionKind,
  type FileChangeActionResponse,
  type FileChangeDiffPayload,
  type FileChangesSnapshot,
  type HistoryMessage,
  type ImageAttachment,
  type ImportExternalSessionItem,
  type ImportExternalSessionsResult,
  type ModelRouteInfo,
  type PermissionDecision,
  type PermissionMode,
  type RenderedImage,
  type RuntimeCommand,
  type RuntimeCommandOutput,
  type ServerFrame,
  type SessionInfo,
  type SessionToolDefinition,
  type TextMatch,
  type TodoEffects,
  type TodoSnapshot,
  type TurnNotice,
  type TurnStopReason,
} from "./protocol.js";

export interface RuntimeInfo {
  server: string;
  protocolVersion: number;
  capabilities: string[];
  healthy: true;
  sessionId: string;
  provider?: string;
  model?: string;
  reasoningEffort?: string;
  authMethod?: string;
  accountLabel?: string;
  providers: string[];
  routes: ModelRouteInfo[];
}

export interface FileContent {
  path: string;
  content: string;
  size: number;
  truncated: boolean;
}

export interface FileStatus {
  path: string;
  exists: boolean;
  kind: string;
  size?: number;
  modifiedMs?: number;
}

export interface FileChangeActionOptions {
  /** Target file path for single-file actions (`keep`, `undo`, `redo`). */
  path?: string;
  /** Override stale-edit conflict protection on `undo`, `undo_all`, `redo`, or `redo_all`. */
  force?: boolean;
}



/** Minimal duplex transport so tests and future WebSockets can plug in. */
export interface Transport {
  write(data: string): void;
  onData(listener: (chunk: Buffer | string) => void): void;
  onClose(listener: (error?: Error) => void): void;
  close(): void;
}

export function unixSocketTransport(socketPath: string): Promise<Transport> {
  return new Promise((resolve, reject) => {
    // On Windows the bridge listens on a named pipe derived from this path,
    // not on the path itself.
    const socket = net.createConnection(transportEndpoint(socketPath));
    socket.setNoDelay(true);
    // A bare `connect ENOENT /run/user/1000/rayu-api.sock` names the syscall
    // and hides the actual cause: the bridge is not running. The first thing
    // anyone does with this SDK is connect, so this is the error most likely
    // to be someone's first impression of it. Say what to do about it.
    const onConnectError = (cause: NodeJS.ErrnoException) =>
      reject(connectError(socketPath, cause));
    socket.once("error", onConnectError);
    socket.once("connect", () => {
      socket.removeListener("error", onConnectError);
      // Keep a listener attached for the connection's lifetime: an unhandled
      // socket "error" (an EPIPE when the harness goes away mid-write, say)
      // is a fatal throw in Node, and callers should see a rejected request
      // instead of a dead process.
      socket.on("error", () => {});
      resolve({
        write: (data) => {
          if (socket.destroyed || socket.writableEnded) {
            throw new HarnessError("disconnected", "harness connection closed");
          }
          // A peer that vanishes between the destroyed check and the syscall
          // surfaces EPIPE, sometimes synchronously. Translate it into a
          // rejected request rather than an uncaught exception; the close
          // handler already fails everything else in flight.
          try {
            socket.write(data, () => {});
          } catch (cause) {
            throw new HarnessError("disconnected", `write failed: ${String(cause)}`);
          }
        },
        onData: (listener) => socket.on("data", listener),
        onClose: (listener) => {
          socket.on("close", () => listener());
          socket.on("error", (error) => listener(error));
        },
        close: () => socket.destroy(),
      });
    });
  });
}

/** Turn a dial failure into an error that names the likely cause and fix. */
function connectError(socketPath: string, cause: NodeJS.ErrnoException): HarnessError {
  const code = cause.code ?? "unknown";
  const hint =
    code === "ENOENT"
      ? `no harness API socket at ${socketPath}. Start the bridge with ` +
        "`rayu api-bridge`, or set RAYU_API_SOCKET to its path."
      : code === "ECONNREFUSED"
        ? `nothing is listening on ${socketPath}; a stale socket file is left over ` +
          "from a bridge that exited. Restart the bridge."
        : code === "EACCES"
          ? `permission denied on ${socketPath}: the socket belongs to another user.`
          : `could not connect to ${socketPath}: ${cause.message}`;
  const error = new HarnessError("connect_failed", hint);
  error.cause = cause;
  return error;
}

export interface ConnectOptions {
  /** Defaults to the resolved harness API socket path. */
  socketPath?: string;
  /** Client identity sent in the handshake, e.g. "my-app/1.0". */
  clientName?: string;
  /** Canonical product identity declared in `hello` (`"cli"`, `"vscode"`, `"desktop"`). */
  product?: RayuProduct;
  /** Enable only when this client renders user_response tool calls inline. */
  supportsUserResponse?: boolean;
  /** Enable when this client renders interactive permission_request prompts. */
  supportsPermissions?: boolean;
  /** Enable when this client renders interactive ask_user_question prompts. */
  supportsUserQuestions?: boolean;
  /** Supply a custom transport instead of dialing a Unix socket. */
  transport?: Transport;
  /** Milliseconds before a request without a reply rejects. 0 disables. */
  requestTimeoutMs?: number;
}

export interface CreateSessionOptions {
  workingDir?: string;
  /**
   * Replace the entire assembled system prompt, not just its base text.
   * Default instructions and assembled instruction/context additions are not appended.
   * Immutable after creation and persisted by the runtime for resume.
   * Omit for normal prompt assembly. An empty string explicitly overrides with no text.
   */
  systemPrompt?: string;
  /** Configured before createSession resolves, before any model turn starts. */
  tools?: SessionToolsOptions;
}

export interface GlobalEventsOptions {
  /** Stop discovery and close every per-session child connection. */
  signal?: AbortSignal;
  /** Milliseconds between checks for newly created sessions. Defaults to 1000. */
  discoveryIntervalMs?: number;
  /** Maximum events waiting for the consumer before the iterator fails loudly. Defaults to 10000. */
  maxBufferedEvents?: number;
}

export interface RunOptions {
  images?: ImageAttachment[];
  onEvent?: (event: ApiEvent) => void;
  /**
   * Auto-answer permission prompts.
   *
   * Only meaningful when the server advertises the `permissions` capability;
   * otherwise no prompt is ever issued and this is a no-op.
   */
  autoApprove?: boolean;
}

export interface SendMessageOptions {
  /** Attach images to the persisted user message. */
  images?: ImageAttachment[];
  /** Persist the message as context without starting a model turn. */
  noReply?: boolean;
  /** Wait for message_accepted when starting a normal model turn. */
  waitForAccept?: boolean;
  /** Require acknowledgement even if waitForAccept is false. Reject on failure or timeout. */
  requireAccept?: boolean;
  /** Maximum acknowledgement wait in milliseconds. */
  acceptTimeoutMs?: number;
}

export interface RunStructuredOptions<T = unknown> extends RunOptions {
  /** JSON Schema the assistant's JSON response must satisfy. */
  schema: StructuredOutputSchema<T>;
  /** Corrective retries after the first invalid response. Defaults to 2. */
  maxRetries?: number;
}

interface Pending {
  resolve: (frame: ServerFrame) => void;
  reject: (error: Error) => void;
  timer?: NodeJS.Timeout;
  onReply?: (frame: ServerFrame) => void;
}

/**
 * Connected harness client.
 *
 * Replies are correlated by the `reply_to` id the server echoes; anything
 * without one is a stream event and is emitted on `event` plus a per-kind
 * channel (`client.on("text_delta", ...)`).
 */
export class RayucodeClient extends EventEmitter {
  private readonly transport: Transport;
  private readonly decoder = new NdjsonDecoder();
  private readonly pending = new Map<number, Pending>();
  private readonly requestTimeoutMs: number;
  private readonly socketPath?: string;
  private readonly clientName: string;
  private nextId = 1;
  private closed = false;
  private closeError?: Error;
  private readonly configuringTools = new Set<string>();
  private readonly toolCallbacks = new ToolCallbacks(
    (sessionId, callId, result) => this.submitToolResult(sessionId, callId, result),
    (error) => this.emitSafe("error", error),
  );

  /** Server identity from the handshake, e.g. "rayu-harness-api-bridge/0.1.0". */
  server = "";
  protocolMajor?: number;
  protocolMinor?: number;
  /** Capability strings advertised by the server. */
  capabilities: string[] = [];

  /**
   * Whether the server advertises a capability.
   *
   * Capabilities are how a client learns what this particular server can do
   * before depending on it. `permissions`, for instance, is absent from the
   * current bridge: it never issues permission prompts, so a client that waits
   * for one waits forever. Check rather than assume.
   */
  supports(capability: string): boolean {
    return this.capabilities.includes(capability);
  }

  /**
   * Whether the server advertised `cap` in `hello_ok.capabilities`.
   */
  hasCapability(cap: string): boolean {
    return this.supports(cap);
  }

  private constructor(
    transport: Transport,
    requestTimeoutMs: number,
    socketPath: string | undefined,
    clientName: string,
  ) {
    super();
    this.setMaxListeners(0);
    this.transport = transport;
    this.requestTimeoutMs = requestTimeoutMs;
    this.socketPath = socketPath;
    this.clientName = clientName;
    transport.onData((chunk) => this.ingest(chunk));
    transport.onClose((error) => this.handleClose(error));
  }

  /** Set when this client owns a private instance, so `close()` stops it. */
  private instance?: LaunchedInstance;
  /** Shared shutdown promise so repeated/concurrent `close()` calls all await completion. */
  private closePromise?: Promise<void>;

  /** State directory of the instance this client launched, if any. */
  get instanceHome(): string | undefined {
    return this.instance?.rayuHome;
  }

  /**
   * Start a private rayu instance and connect to it.
   *
   * This is the entry point for embedding rayu as an agent engine. The
   * instance has its own state directory, its own sessions, and its own
   * sockets, so it cannot see or disturb the rayu the user runs
   * interactively. `close()` shuts it down.
   *
   * Provider logins are inherited from the user by default, because an
   * instance without credentials cannot reach a model at all. Pass
   * `inheritLogins: false` to start empty.
   */
  static async launch(options: LaunchOptions & ConnectOptions = {}): Promise<RayucodeClient> {
    const instance = await launchInstance(options);
    try {
      const client = await RayucodeClient.connect({
        ...options,
        socketPath: instance.socketPath,
      });
      client.instance = instance;
      return client;
    } catch (error) {
      // A launched instance whose client never connected is a stray daemon
      // holding a temp directory open, so tear it down before rethrowing.
      await instance.shutdown();
      throw error;
    }
  }

  /**
   * Connect to the rayu already running on this machine.
   *
   * Use this to automate the user's own rayu: an editor plugin, a status
   * dashboard, a hotkey tool. It shares the user's live sessions, so anything
   * done here is visible in their terminal. To embed rayu as an engine
   * instead, use {@link RayucodeClient.launch}.
   */
  static async connect(options: ConnectOptions = {}): Promise<RayucodeClient> {
    const socketPath = options.transport ? undefined : (options.socketPath ?? apiSocketPath());
    const transport = options.transport ?? (await unixSocketTransport(socketPath!));
    const clientName = options.clientName ?? "rayu-sdk-ts";
    const client = new RayucodeClient(
      transport,
      options.requestTimeoutMs ?? 30_000,
      socketPath,
      clientName,
    );
    try {
      const frame = await client.request({
        req: "hello",
        min_version: API_VERSION_MAJOR,
        max_version: API_VERSION_MAJOR,
        client: clientName,
        ...(options.product ? { product: options.product } : {}),
        supports_user_response: options.supportsUserResponse ?? false,
        ...(options.supportsPermissions ? { supports_permissions: true } : {}),
        ...(options.supportsUserQuestions ? { supports_user_questions: true } : {}),
      });
      if (frame.ev !== "hello_ok") {
        throw new HarnessError("handshake_failed", `unexpected reply: ${frame.ev}`);
      }
      client.server = String(frame.server ?? "");
      if (typeof frame.version === "number") client.protocolMajor = frame.version;
      if (typeof frame.minor_version === "number") client.protocolMinor = frame.minor_version;
      client.capabilities = (frame.capabilities as string[] | undefined) ?? [];
      return client;
    } catch (error) {
      await client.close();
      throw error;
    }
  }

  private ingest(chunk: Buffer | string): void {
    let frames: unknown[];
    try {
      frames = this.decoder.push(chunk);
    } catch (error) {
      this.emitSafe("error", error);
      return;
    }
    for (const raw of frames) {
      const frame = raw as ServerFrame;
      const replyTo = frame.reply_to;
      if (typeof replyTo === "number" && this.pending.has(replyTo)) {
        const waiter = this.pending.get(replyTo)!;
        this.pending.delete(replyTo);
        if (waiter.timer) clearTimeout(waiter.timer);
        if (frame.ev === "attached" || frame.ev === "session_forked") {
          // One attachment per connection. Old-session callbacks must not survive a switch.
          this.toolCallbacks.close();
        }
        waiter.onReply?.(frame);
        waiter.resolve(frame);
        continue;
      }
      if (frame.ev === "tool_call" && typeof frame.session_id === "string"
        && typeof frame.call_id === "string" && typeof frame.name === "string") {
        this.toolCallbacks.dispatch(frame.session_id, frame.call_id, frame.name, frame.input);
      } else if (frame.ev === "turn_done" && typeof frame.session_id === "string") {
        this.toolCallbacks.abort(frame.session_id);
      }
      this.emit("event", frame);
      // Unknown kinds still land on `event` so a client can log them, but
      // per-kind listeners only ever see the tags they asked for.
      //
      // `error` is remapped: Node's EventEmitter treats a bare "error" event
      // with no listener as a fatal throw, so an unsolicited harness error
      // frame would crash the host process instead of being reported. Protocol
      // errors are delivered on "harness_error"; the plain "error" channel is
      // reserved for transport faults and is emitted defensively.
      this.emitSafe(frame.ev === "error" ? "harness_error" : frame.ev, frame);
    }
  }

  /** Emit without Node's fatal-throw behaviour for unlistened "error". */
  private emitSafe(event: string, payload: unknown): void {
    if (event === "error" && this.listenerCount("error") === 0) return;
    this.emit(event, payload);
  }

  private handleClose(error?: Error): void {
    this.closed = true;
    this.toolCallbacks.close();
    this.closeError = error ?? new Error("harness connection closed");
    for (const [, waiter] of this.pending) {
      if (waiter.timer) clearTimeout(waiter.timer);
      waiter.reject(this.closeError);
    }
    this.pending.clear();
    this.emit("close", error);
  }

  /** Send a raw request and await its reply frame. */
  request(request: ApiRequest): Promise<ServerFrame> {
    return this.requestFrame(request);
  }

  private requestFrame(request: ApiRequest, onReply?: (frame: ServerFrame) => void): Promise<ServerFrame> {
    if (this.closed) return Promise.reject(this.closeError ?? new Error("client closed"));
    const id = this.nextId++;
    return new Promise<ServerFrame>((resolve, reject) => {
      const entry: Pending = { resolve, reject, onReply };
      if (this.requestTimeoutMs > 0) {
        entry.timer = setTimeout(() => {
          this.pending.delete(id);
          reject(new HarnessError("timeout", `no reply to ${request.req} within ${this.requestTimeoutMs}ms`));
        }, this.requestTimeoutMs);
        entry.timer.unref?.();
      }
      this.pending.set(id, entry);
      try {
        this.transport.write(encodeFrame({ v: API_VERSION_MAJOR, id, ...request }));
      } catch (error) {
        this.pending.delete(id);
        if (entry.timer) clearTimeout(entry.timer);
        reject(error as Error);
      }
    });
  }

  /** Send a request, rejecting when the server replies with an error frame. */
  private async requestOk(request: ApiRequest): Promise<ServerFrame> {
    const frame = await this.request(request);
    if (frame.ev === "error") {
      throw new HarnessError(String(frame.code), String(frame.message), {
        detailCode: typeof frame.detail_code === "string" ? frame.detail_code : undefined,
        modelCode: typeof frame.model_code === "string" ? frame.model_code : undefined,
        requestUrl: typeof frame.request_url === "string" ? frame.request_url : undefined,
        retryAfterSecs: typeof frame.retry_after_secs === "number" ? frame.retry_after_secs : undefined,
        notice: frame.notice && typeof frame.notice === "object" ? (frame.notice as TurnNotice) : undefined,
      });
    }
    return frame;
  }


  /**
   * Send a request and assert the reply's event kind, narrowing its type.
   *
   * Without this the typed accessors below would need casts at every call
   * site, which is exactly where a wrong field name slips through.
   */
  private async expectReply<K extends ApiEvent["ev"]>(
    request: ApiRequest,
    kind: K,
  ): Promise<Extract<ApiEvent, { ev: K }>> {
    const frame = await this.requestOk(request);
    if (frame.ev !== kind) {
      throw new HarnessError("unexpected_reply", `expected ${kind}, got ${frame.ev}`);
    }
    return frame as unknown as Extract<ApiEvent, { ev: K }>;
  }

  // --- Curated surface -----------------------------------------------------

  async listSessions(
    options: {
      includeArchived?: boolean;
      /** Newest chats. Swarm agents (`parent_session_id`) come on top, up to the same number. */
      limit?: number;
      includeExternal?: boolean;
      sources?: string[];
      forceRefresh?: boolean;
    } = {},
  ): Promise<SessionInfo[]> {
    const frame = await this.expectReply(
      {
        req: "list_sessions",
        include_archived: options.includeArchived,
        limit: options.limit,
        include_external: options.includeExternal,
        sources: options.sources,
        ...(options.forceRefresh ? { force_refresh: true } : {}),
      },
      "sessions",
    );
    return frame.sessions ?? [];
  }

  async listExternalProjects(
    options: { source?: string } = {},
  ): Promise<ExternalProjectInfo[]> {
    const frame = await this.expectReply(
      {
        req: "list_external_projects",
        source: options.source,
      },
      "external_projects",
    );
    return frame.projects ?? [];
  }

  async importExternalSessions(
    items: ImportExternalSessionItem[],
    options: { forceResync?: boolean; forkOnConflict?: boolean } = {},
  ): Promise<ImportExternalSessionsResult> {
    const frame = await this.expectReply(
      {
        req: "import_external_sessions",
        items,
        force_resync: options.forceResync,
        fork_on_conflict: options.forkOnConflict,
      },
      "external_sessions_imported",
    );
    return {
      sessions: frame.sessions ?? [],
      skipped: frame.skipped ?? [],
    };
  }

  async listSessionsLimited(limit: number): Promise<SessionInfo[]> {
    return this.listSessions({ limit });
  }

  /** Reversibly hide a session from the default list. No transcript is deleted. */
  async archiveSession(sessionId: string): Promise<void> {
    await this.requestOk({ req: "archive_session", session_id: sessionId });
  }

  async restoreSession(sessionId: string): Promise<void> {
    await this.requestOk({ req: "restore_session", session_id: sessionId });
  }

  /** Auto-archive inactive sessions after this many days; omit to disable. */
  async setRetentionPolicy(archiveAfterDays?: number): Promise<void> {
    await this.requestOk({ req: "set_retention_policy", archive_after_days: archiveAfterDays });
  }

  async createSession(options?: string | CreateSessionOptions): Promise<SessionInfo> {
    const { workingDir, systemPrompt, tools } = typeof options === "string" ? { workingDir: options } : (options ?? {});
    if (tools) {
      this.requireSessionTools();
      prepareTools(tools);
    }
    const frame = await this.expectReply(
      { req: "create_session", working_dir: workingDir, system_prompt: systemPrompt },
      "attached",
    );
    if (tools) await this.configureTools(frame.session.session_id, tools);
    return frame.session;
  }

  private requireSessionTools(): void {
    if (!this.supports("session_tools")) {
      throw new HarnessError("unsupported", "This harness does not support session_tools. Update the rayu runtime and API bridge.");
    }
  }

  /** Replace the session tool policy while idle. Await before sending another message. */
  async configureTools(sessionId: string, options: SessionToolsOptions): Promise<void> {
    this.requireSessionTools();
    if (this.configuringTools.has(sessionId)) {
      throw new HarnessError("busy", "A tool configuration request is already in flight for this session");
    }
    const prepared = prepareTools(options);
    this.configuringTools.add(sessionId);
    try {
      const frame = await this.requestFrame(
        { req: "configure_tools", session_id: sessionId, tools: prepared.wire },
        (reply) => {
          // Synchronous with ingest: a callback in the same network chunk sees the new table.
          // Until this ack, an existing turn must continue using the old table.
          if (reply.ev === "ok") this.toolCallbacks.sessions.set(sessionId, prepared.handlers);
        },
      );
      if (frame.ev === "error") throw new HarnessError(String(frame.code), String(frame.message));
      if (frame.ev !== "ok") throw new HarnessError("unexpected_reply", `expected ok, got ${frame.ev}`);
    } catch (error) {
      // An ambiguous outcome must not pair new remote definitions with old callbacks.
      if (error instanceof HarnessError && (error.code === "timeout" || error.code === "unexpected_reply")) {
        void this.close();
      }
      throw error;
    } finally {
      this.configuringTools.delete(sessionId);
    }
  }

  /** Inspect the effective model-visible tool definitions. */
  async listTools(sessionId: string): Promise<SessionToolDefinition[]> {
    this.requireSessionTools();
    return (await this.expectReply({ req: "list_tools", session_id: sessionId }, "tools")).tools;
  }

  /** Low-level response API for applications handling tool_call events themselves. */
  async submitToolResult(sessionId: string, callId: string, result: string | ToolResult): Promise<void> {
    const value = typeof result === "string" ? { output: result } : result;
    await this.expectReply({ req: "tool_result", session_id: sessionId, call_id: callId,
      output: value.output, error: value.error }, "ok");
  }

  async attachSession(sessionId: string): Promise<SessionInfo> {
    const frame = await this.expectReply(
      { req: "attach_session", session_id: sessionId },
      "attached",
    );
    return frame.session;
  }

  /** Clone a session's persisted context (optionally up to an exact message boundary) into a new idle session. */
  async forkSession(
    sessionId: string,
    options: { upToMessageIndex?: number; upToMessageId?: string } = {},
  ): Promise<SessionInfo> {
    const frame = await this.expectReply(
      {
        req: "fork_session",
        session_id: sessionId,
        ...(options.upToMessageIndex !== undefined
          ? { up_to_message_index: options.upToMessageIndex }
          : {}),
        ...(options.upToMessageId !== undefined
          ? { up_to_message_id: options.upToMessageId }
          : {}),
      },
      "session_forked",
    );
    return frame.session;
  }

  async detachSession(sessionId: string): Promise<void> {
    await this.requestOk({ req: "detach_session", session_id: sessionId });
    this.toolCallbacks.abort(sessionId);
    this.toolCallbacks.sessions.delete(sessionId);
  }

  /**
   * Send a user message.
   *
   * The harness does not reply to `send_message` at the request level: it
   * acknowledges by emitting `message_accepted` once the agent has the
   * message. Awaiting a reply here would always time out, so the frame is
   * written and, by default, the acknowledgement event is awaited instead.
   * By default the acknowledgement wait is advisory. Use `requireAccept: true`
   * to reject on a missing acknowledgement, or `waitForAccept: false` to skip the wait.
   */
  async sendMessage(
    sessionId: string,
    content: string,
    options?: SendMessageOptions,
  ): Promise<void>;
  async sendMessage(
    sessionId: string,
    content: string,
    images?: ImageAttachment[],
    options?: Omit<SendMessageOptions, "images">,
  ): Promise<void>;
  async sendMessage(
    sessionId: string,
    content: string,
    imagesOrOptions: ImageAttachment[] | SendMessageOptions = [],
    legacyOptions: Omit<SendMessageOptions, "images"> = {},
  ): Promise<void> {
    const options: SendMessageOptions = Array.isArray(imagesOrOptions)
      ? { ...legacyOptions, images: imagesOrOptions }
      : imagesOrOptions;
    const images = options.images ?? [];
    if (options.noReply) {
      await this.requestOk({
        req: "send_message",
        session_id: sessionId,
        content,
        images,
        no_reply: true,
      });
      return;
    }
    await this.sendTurn({ req: "send_message", session_id: sessionId, content, images }, options);
  }

  /** Submit a hidden recovery continuation without awaiting message acceptance. */
  async sendSystemReminder(sessionId: string, reminder: string): Promise<void> {
    this.notify({ req: "send_message", session_id: sessionId, content: "", system_reminder: reminder });
  }

  /**
   * Send a user message with a hidden system reminder for this turn only,
   * such as a collection's instructions. The reminder guides the model
   * without appearing in the visible transcript.
   */
  async sendMessageWithReminder(
    sessionId: string,
    content: string,
    images: ImageAttachment[] = [],
    systemReminder?: string,
    options: Pick<SendMessageOptions, "waitForAccept" | "acceptTimeoutMs" | "requireAccept"> = {},
  ): Promise<void> {
    const reminder = systemReminder?.trim();
    await this.sendTurn({
      req: "send_message",
      session_id: sessionId,
      content,
      images,
      ...(reminder ? { system_reminder: reminder } : {}),
    }, options);
  }

  /** Write a request without expecting a request-level reply. */
  notify(request: ApiRequest): void {
    if (this.closed) throw this.closeError ?? new Error("client closed");
    const id = this.nextId++;
    this.transport.write(encodeFrame({ v: API_VERSION_MAJOR, id, ...request }));
  }

  private async sendTurn(
    request: Extract<ApiRequest, { req: "send_message" }>,
    options: Pick<SendMessageOptions, "waitForAccept" | "acceptTimeoutMs" | "requireAccept">,
  ): Promise<void> {
    const strict = options.requireAccept === true;
    if (!strict && options.waitForAccept === false) {
      this.notify(request);
      return;
    }
    if (this.closed) throw this.closeError ?? new HarnessError("disconnected", "Harness connection closed");
    const id = this.nextId++;
    await new Promise<void>((resolve, reject) => {
      const finish = (error?: unknown) => {
        clearTimeout(timer);
        this.off("event", onEvent);
        this.off("close", onClose);
        if (error !== undefined) reject(error);
        else resolve();
      };
      const onEvent = (frame: ServerFrame) => {
        const sameSession =
          frame.session_id === request.session_id || frame.session_id === undefined;
        if (
          sameSession &&
          (frame.ev === "message_accepted" ||
            frame.ev === "turn_start" ||
            frame.ev === "text_delta" ||
            frame.ev === "reasoning_delta" ||
            frame.ev === "thinking_delta" ||
            frame.ev === "tool_start" ||
            frame.ev === "tool_call" ||
            (frame.ev === "session_status" &&
              (frame.status === "running" ||
                frame.status === "generating" ||
                frame.status === "tool_running")))
        ) {
          finish();
        } else if (frame.ev === "error" && (frame.reply_to === undefined || frame.reply_to === id)) {
          finish(
            new HarnessError(String(frame.code ?? "internal"), String(frame.message ?? "Prompt failed"), {
              detailCode: typeof frame.detail_code === "string" ? frame.detail_code : undefined,
              modelCode: typeof frame.model_code === "string" ? frame.model_code : undefined,
              requestUrl: typeof frame.request_url === "string" ? frame.request_url : undefined,
              retryAfterSecs:
                typeof frame.retry_after_secs === "number" ? frame.retry_after_secs : undefined,
              notice: frame.notice && typeof frame.notice === "object" ? (frame.notice as TurnNotice) : undefined,
            }),
          );
        } else if (
          sameSession &&
          frame.ev === "turn_stopped" &&
          (frame.reason === "failure" || frame.reason === "limit_reached")
        ) {
          finish(
            new HarnessError(
              frame.reason === "limit_reached" ? "limit_reached" : "internal",
              String(frame.message ?? "Turn stopped before acceptance"),
              {
                notice: frame.notice && typeof frame.notice === "object" ? (frame.notice as TurnNotice) : undefined,
              },
            ),
          );
        }
      };
      const onClose = () => finish(strict
        ? new HarnessError("disconnected", "The connection closed before Rayu confirmed the prompt. Check session history before retrying.")
        : undefined);
      const timer = setTimeout(() => finish(strict
        ? new HarnessError("timeout", "Rayu did not confirm the prompt. Check session history before retrying.")
        : undefined), options.acceptTimeoutMs ?? 30_000);
      timer.unref?.();
      this.on("event", onEvent);
      this.once("close", onClose);
      try {
        this.transport.write(encodeFrame({ v: API_VERSION_MAJOR, id, ...request }));
      } catch (error) {
        finish(error instanceof Error ? error : new Error(String(error)));
      }
    });
  }

  async cancel(sessionId: string): Promise<void> {
    await this.requestOk({ req: "cancel", session_id: sessionId });
    this.toolCallbacks.abort(sessionId);
  }

  async softInterrupt(sessionId: string, content: string, urgent = false): Promise<void> {
    await this.softInterruptWithImages(sessionId, content, [], urgent);
  }

  async softInterruptWithImages(
    sessionId: string,
    content: string,
    images: ImageAttachment[],
    urgent = false,
  ): Promise<void> {
    await this.softInterruptWithId(sessionId, content, { images, urgent });
  }

  /**
   * Queue a message for the running turn, tagged with an opaque `clientId`.
   *
   * The id comes back in a `soft_interrupt_injected` event once the model has
   * the message, and {@link cancelSoftInterrupt} can take it back before then.
   * Needs the `soft_interrupt_ids` capability; an older server accepts the
   * message but drops the id.
   */
  async softInterruptWithId(
    sessionId: string,
    content: string,
    options: { clientId?: string; images?: ImageAttachment[]; urgent?: boolean } = {},
  ): Promise<void> {
    const images = options.images ?? [];
    await this.requestOk({
      req: "soft_interrupt",
      session_id: sessionId,
      content,
      images: images.length > 0 ? images : undefined,
      urgent: options.urgent ?? false,
      client_id: options.clientId,
    });
  }

  async getHistory(sessionId: string): Promise<HistoryMessage[]> {
    const { messages } = await this.getHistoryWithImages(sessionId);
    return messages;
  }

  async getHistoryWithImages(
    sessionId: string,
  ): Promise<{ messages: HistoryMessage[]; images: RenderedImage[] }> {
    const page = await this.getHistoryPage(sessionId);
    return { messages: page.messages, images: page.images };
  }

  /**
   * Fetch conversation history, optionally bounded to a tail-first or older page
   * (`limit`, `beforeIndex`) when the bridge advertises `history_pagination`.
   */
  async getHistoryPage(
    sessionId: string,
    options: { limit?: number; beforeIndex?: number } = {},
  ): Promise<{
    messages: HistoryMessage[];
    images: RenderedImage[];
    hasMore: boolean;
    nextBeforeIndex?: number;
    totalMessages?: number;
  }> {
    const frame = await this.expectReply(
      {
        req: "get_history",
        session_id: sessionId,
        ...(options.limit !== undefined ? { limit: options.limit } : {}),
        ...(options.beforeIndex !== undefined ? { before_index: options.beforeIndex } : {}),
      },
      "history",
    );
    return {
      messages: frame.messages ?? [],
      images: frame.images ?? [],
      hasMore: Boolean(frame.has_more),
      nextBeforeIndex: frame.next_before_index,
      totalMessages: frame.total_messages,
    };
  }

  async peekSession(sessionId: string, limit?: number): Promise<HistoryMessage[]> {
    const frame = await this.expectReply(
      { req: "peek_session", session_id: sessionId, limit },
      "history",
    );
    return frame.messages ?? [];
  }

  async clear(sessionId: string): Promise<void> {
    await this.requestOk({ req: "clear", session_id: sessionId });
  }

  async rewind(sessionId: string, messageIndex: number): Promise<void> {
    await this.requestOk({ req: "rewind", session_id: sessionId, message_index: messageIndex });
  }

  /** Answer a clarifying question raised by the attached session. */
  async respondToQuestion(
    sessionId: string,
    requestId: string,
    response: Record<string, unknown>,
  ): Promise<void> {
    await this.requestOk({
      req: "question_response",
      session_id: sessionId,
      request_id: requestId,
      response,
    });
  }

  /** Reply to an interactive tool permission prompt on the attached session. */
  async respondToPermission(
    sessionId: string,
    requestId: string,
    decision: PermissionDecision,
  ): Promise<void> {
    await this.requestOk({
      req: "permission_response",
      session_id: sessionId,
      request_id: requestId,
      decision,
    });
  }

  /** Change the active local permission mode for the attached session. */
  async setPermissionMode(
    sessionId: string,
    mode: PermissionMode,
  ): Promise<void> {
    await this.requestOk({
      req: "set_permission_mode",
      session_id: sessionId,
      mode,
    });
  }

  /**
   * Models this session can switch to, and which one is serving it.
   *
   * Answered from the catalog the daemon pushes on attach, so opening a model
   * picker does not cost a round trip.
   */
  async listModels(sessionId: string): Promise<{ models: string[]; current?: string }> {
    const frame = await this.expectReply({ req: "list_models", session_id: sessionId }, "models");
    return { models: frame.models ?? [], current: frame.current };
  }

  /** Runtime identity, route catalog, protocol metadata, and a live health check. */
  async runtimeCommand(sessionId: string, command: RuntimeCommand, args: string[] = []): Promise<RuntimeCommandOutput> {
    // Hello capabilities are a snapshot. Let the bridge recheck a missing
    // capability without disturbing the session, and send the request once.
    const frame = await this.expectReply(
      { req: "runtime_command", session_id: sessionId, command, args }, "runtime_command_result",
    );
    return { session_id: frame.session_id, command: frame.command, data: frame.data, message: frame.message };
  }

  /** Execute a session-less global runtime command without attaching or creating a session. */
  async globalRuntimeCommand(command: RuntimeCommand, args: string[] = []): Promise<RuntimeCommandOutput> {
    const frame = await this.expectReply(
      { req: "global_runtime_command", command, args },
      "runtime_command_result",
    );
    return { session_id: frame.session_id, command: frame.command, data: frame.data, message: frame.message };
  }

  async transferSession(sessionId: string): Promise<SessionInfo> {
    const frame = await this.expectReply({ req: "transfer_session", session_id: sessionId }, "session_forked");
    return frame.session;
  }

  async getRuntimeInfo(sessionId: string): Promise<RuntimeInfo> {
    await this.ping();
    const frame = await this.expectReply(
      { req: "get_runtime_info", session_id: sessionId },
      "runtime_info",
    );
    const routes = frame.routes ?? [];
    return {
      server: this.server,
      protocolVersion: API_VERSION_MAJOR,
      capabilities: [...this.capabilities],
      healthy: true,
      sessionId: frame.session_id,
      provider: frame.provider,
      model: frame.model,
      reasoningEffort: frame.reasoning_effort,
      authMethod: frame.auth_method,
      accountLabel: frame.account_label,
      providers: [
        ...new Set(
          [frame.provider, ...routes.map((route) => route.provider)].filter(
            (provider): provider is string => provider !== undefined,
          ),
        ),
      ],
      routes,
    };
  }

  /** Persist an API key in rayu's owner-only provider store and hot-reload it. */
  async setApiKey(provider: string, apiKey: string): Promise<void> {
    await this.expectReply({ req: "set_api_key", provider, api_key: apiKey }, "credential_updated");
  }

  async clearApiKey(provider: string): Promise<void> {
    await this.expectReply({ req: "clear_api_key", provider }, "credential_updated");
  }

  /** Reload credentials saved by an out-of-band OAuth login. No secrets or chat messages. */
  async notifyAuthChanged(provider: string): Promise<void> {
    await this.expectReply({ req: "notify_auth_changed", provider }, "ok");
  }

  /**
   * Tell the daemon a banked usage reset was redeemed for one subscription
   * login (`claude` or `openai`) so it refetches quota. Carries no credentials.
   */
  async invalidateUsage(provider: string, accountLabel?: string): Promise<void> {
    await this.expectReply(
      accountLabel === undefined
        ? { req: "invalidate_usage", provider }
        : { req: "invalidate_usage", provider, account_label: accountLabel },
      "ok",
    );
  }

  async readFile(sessionId: string, path: string, maxBytes?: number): Promise<FileContent> {
    const frame = await this.expectReply(
      { req: "read_file", session_id: sessionId, path, max_bytes: maxBytes },
      "file_content",
    );
    return { path: frame.path, content: frame.content, size: frame.size, truncated: frame.truncated };
  }

  async findFiles(sessionId: string, query: string, limit?: number): Promise<string[]> {
    const frame = await this.expectReply(
      { req: "find_files", session_id: sessionId, query, limit },
      "files",
    );
    return frame.paths;
  }

  async searchText(
    sessionId: string,
    query: string,
    options: { path?: string; limit?: number } = {},
  ): Promise<TextMatch[]> {
    const frame = await this.expectReply(
      { req: "search_text", session_id: sessionId, query, ...options },
      "text_matches",
    );
    return frame.matches;
  }

  /** Persisted todo state for client-side auto-poke and quality gates.
   * Requires the `todo_state` capability. */
  async todoState(sessionId: string): Promise<TodoSnapshot> {
    const frame = await this.expectReply(
      { req: "get_todo_state", session_id: sessionId },
      "todo_state",
    );
    return frame.state;
  }

  /** Apply a follow-up decision's persistent effects. */
  async ackTodoFollowUp(sessionId: string, effects: TodoEffects): Promise<void> {
    if (!effects.clear_gate_observations && !effects.mark_long_session_review_delivered) {
      return;
    }
    await this.expectReply(
      { req: "ack_todo_follow_up", session_id: sessionId, effects },
      "ok",
    );
  }

  async fileStatus(sessionId: string, path: string): Promise<FileStatus> {
    const frame = await this.expectReply(
      { req: "file_status", session_id: sessionId, path },
      "file_status",
    );
    return {
      path: frame.path,
      exists: frame.exists,
      kind: frame.kind,
      size: frame.size,
      modifiedMs: frame.modified_ms,
    };
  }

  /**
   * Fetch the session's tracked file-change review snapshot.
   * Requires the `file_changes` capability.
   */
  async getFileChanges(sessionId: string): Promise<FileChangesSnapshot> {
    const frame = await this.expectReply(
      { req: "get_file_changes", session_id: sessionId },
      "file_changes_state",
    );
    return frame.snapshot;
  }

  /**
   * Fetch the full uncapped diff payload for one tracked file change in the session.
   * Requires the `file_changes` capability.
   */
  async getFileChangeDiff(sessionId: string, path: string): Promise<FileChangeDiffPayload> {
    const frame = await this.expectReply(
      { req: "get_file_change_diff", session_id: sessionId, path },
      "file_change_diff",
    );
    return frame.diff;
  }

  /**
   * Apply a review action (`keep`, `undo`, `redo`, `keep_all`, `undo_all`, `redo_all`)
   * to one or all tracked file changes in the session.
   * Requires the `file_changes` capability.
   */
  async fileChangeAction(
    sessionId: string,
    action: FileChangeActionKind,
    opts?: FileChangeActionOptions,
  ): Promise<FileChangeActionResponse> {
    const frame = await this.expectReply(
      {
        req: "file_change_action",
        session_id: sessionId,
        action,
        ...(opts?.path !== undefined ? { path: opts.path } : {}),
        ...(opts?.force !== undefined ? { force: opts.force } : {}),
      },
      "file_change_action_result",
    );
    return frame.response;
  }

  /** Accept one tracked file change (`keep`), or all pending changes when `path` is omitted (`keep_all`). */
  async keepFileChange(sessionId: string, path?: string): Promise<FileChangeActionResponse> {
    if (path !== undefined) {
      return this.fileChangeAction(sessionId, "keep", { path });
    }
    return this.fileChangeAction(sessionId, "keep_all");
  }

  /** Safely restore one tracked file (`undo`), or all tracked files when `path` is omitted (`undo_all`). */
  async undoFileChange(
    sessionId: string,
    path?: string,
    opts?: Pick<FileChangeActionOptions, "force">,
  ): Promise<FileChangeActionResponse> {
    if (path !== undefined) {
      return this.fileChangeAction(sessionId, "undo", {
        path,
        ...(opts?.force !== undefined ? { force: opts.force } : {}),
      });
    }
    return this.fileChangeAction(
      sessionId,
      "undo_all",
      opts?.force !== undefined ? { force: opts.force } : undefined,
    );
  }

  /** Safely re-apply one undone file (`redo`), or all undone files when `path` is omitted (`redo_all`). */
  async redoFileChange(
    sessionId: string,
    path?: string,
    opts?: Pick<FileChangeActionOptions, "force">,
  ): Promise<FileChangeActionResponse> {
    if (path !== undefined) {
      return this.fileChangeAction(sessionId, "redo", {
        path,
        ...(opts?.force !== undefined ? { force: opts.force } : {}),
      });
    }
    return this.fileChangeAction(
      sessionId,
      "redo_all",
      opts?.force !== undefined ? { force: opts.force } : undefined,
    );
  }

  /**
   * Switch the session to a different model.
   *
   * `model` is an id from `listModels`. Rejects with `invalid_request` when
   * the model is unknown or the provider refuses it, rather than silently
   * leaving the session on the old one.
   */
  async setModel(sessionId: string, model: string): Promise<void> {
    await this.requestOk({ req: "set_model", session_id: sessionId, model });
  }

  /** Override a session context budget. Null or zero restores its default. */
  async setContextCap(sessionId: string, maxContextTokens: number | null): Promise<number> {
    if (maxContextTokens !== null && (!Number.isSafeInteger(maxContextTokens) || maxContextTokens < 0)) {
      throw new RangeError("maxContextTokens must be a non-negative safe integer or null");
    }
    const frame = await this.expectReply({ req: "set_context_cap", session_id: sessionId, max_context_tokens: maxContextTokens }, "context_cap_changed");
    return frame.effective_budget;
  }

  /**
   * Set how much the model deliberates before answering.
   *
   * Typically "minimal" | "low" | "medium" | "high" | "xhigh" | "max", but the
   * accepted set is per-provider, so this takes a string and reports what the
   * provider says rather than guessing at a union that would go stale.
   */
  async setReasoningEffort(sessionId: string, effort: string): Promise<void> {
    await this.requestOk({ req: "set_reasoning_effort", session_id: sessionId, effort });
  }

  /**
   * Schedule compaction of the transcript so far, freeing context.
   *
   * Not synchronous: the daemon summarizes at the next safe point rather than
   * interrupting a turn, so this resolving means the request was accepted. Read
   * the history afterwards to see the result. A refusal (nothing to compact, a
   * turn in flight) rejects with `invalid_request` and the reason.
   *
   * `instructions` say what the summary has to keep. Engines without
   * `CONTEXT_USAGE_CAPABILITY` ignore them.
   */
  async compact(sessionId: string, instructions?: string): Promise<string> {
    const frame = await this.expectReply(
      { req: "compact", session_id: sessionId, ...(instructions ? { instructions } : {}) },
      "compacted",
    );
    return frame.message;
  }

  /** What fills the context of a chat. Needs `CONTEXT_USAGE_CAPABILITY`. */
  async contextUsage(sessionId: string): Promise<ContextUsage> {
    const { data } = await this.runtimeCommand(sessionId, "context", ["usage"]);
    return (data as { context_usage: ContextUsage }).context_usage;
  }

  /**
   * The size at which chats on the current model are compacted by themselves.
   * With `size`, choose another one first: tokens, or `"auto"`.
   */
  async autoCompact(sessionId: string, size?: number | "auto"): Promise<ContextUsage> {
    const args = size === undefined ? [] : [String(size)];
    const { data } = await this.runtimeCommand(sessionId, "autocompact", args);
    return (data as { context_usage: ContextUsage }).context_usage;
  }

  /** Set a session's title. Omit `title` to restore the generated one. */
  async renameSession(sessionId: string, title?: string): Promise<void> {
    await this.requestOk({ req: "rename_session", session_id: sessionId, title });
  }

  /** Replace the session's process-local environment overlay. Empty clears it. */
  async setSessionEnv(sessionId: string, env: Record<string, string>): Promise<void> {
    await this.requestOk({ req: "set_session_env", session_id: sessionId, env });
  }

  /** Bookmark or unbookmark a session. A label also becomes its title. */
  async setSessionSaved(sessionId: string, saved: boolean, label?: string): Promise<void> {
    await this.requestOk({ req: "set_session_saved", session_id: sessionId, saved, label });
  }

  /** Report a user action in an agent applet instance. */
  async appletAction(
    sessionId: string,
    instance: string,
    action: AppletAction,
    state: Record<string, unknown> = {},
    sourceKey?: string,
  ): Promise<void> {
    await this.requestOk({
      req: "applet_action",
      session_id: sessionId,
      instance,
      action,
      state,
      source_key: sourceKey,
    });
  }

  /** Close an agent applet instance. The agent is not woken. */
  async closeApplet(sessionId: string, instance: string): Promise<void> {
    await this.requestOk({ req: "close_applet", session_id: sessionId, instance });
  }

  /** Restore the history the last `rewind` removed. */
  async rewindUndo(sessionId: string): Promise<void> {
    await this.requestOk({ req: "rewind_undo", session_id: sessionId });
  }

  /** Drop soft interrupts that are queued but not yet delivered. */
  async cancelSoftInterrupts(sessionId: string): Promise<void> {
    await this.requestOk({ req: "cancel_soft_interrupts", session_id: sessionId });
  }

  /**
   * Take back specific queued soft interrupts by `client_id`.
   *
   * Decided atomically against delivery: an id in `cancelled` never reached
   * the model, and one in `notQueued` already did (or was never queued).
   * Needs the `soft_interrupt_ids` capability.
   */
  async cancelSoftInterruptsById(
    sessionId: string,
    clientIds: string[],
  ): Promise<{ cancelled: string[]; notQueued: string[] }> {
    const frame = await this.expectReply(
      { req: "cancel_soft_interrupts", session_id: sessionId, client_ids: clientIds },
      "soft_interrupts_cancelled",
    );
    return { cancelled: frame.cancelled ?? [], notQueued: frame.not_queued ?? [] };
  }

  /**
   * Take back one queued soft interrupt. Resolves `true` when it was removed
   * before the model saw it, `false` when it was already delivered.
   */
  async cancelSoftInterrupt(sessionId: string, clientId: string): Promise<boolean> {
    const { cancelled } = await this.cancelSoftInterruptsById(sessionId, [clientId]);
    return cancelled.includes(clientId);
  }

  /** Move the running tool call to the background (the TUI's Alt+B). */
  async backgroundTool(sessionId: string): Promise<void> {
    await this.backgroundToolResult(sessionId);
  }

  /**
   * Move the running tool call to the background and report what moved.
   * A server without the `background_tool_result` capability only answers
   * `ok`, reported as `{ moved: false }` even if a tool was moved.
   */
  async backgroundToolResult(
    sessionId: string,
  ): Promise<{ moved: boolean; toolCallId?: string; toolName?: string }> {
    const frame = await this.requestOk({ req: "background_tool", session_id: sessionId });
    if (frame.ev !== "background_tool_result") return { moved: false };
    const result: { moved: boolean; toolCallId?: string; toolName?: string } = {
      moved: frame.moved === true,
    };
    if (typeof frame.tool_call_id === "string") result.toolCallId = frame.tool_call_id;
    if (typeof frame.tool_name === "string") result.toolName = frame.tool_name;
    return result;
  }

  /**
   * Discover curated engine slash commands, permission modes, and feature flags.
   *
   * Gracefully returns `null` when connected to a `v1.15` or older daemon that
   * does not advertise `capabilities_v1`.
   */
  async getCapabilities(sessionId?: string): Promise<CapabilitiesPayload | null> {
    if (!this.hasCapability(CAPABILITIES_CAPABILITY)) {
      return null;
    }
    try {
      const frame = await this.expectReply(
        sessionId === undefined
          ? { req: "get_capabilities" }
          : { req: "get_capabilities", session_id: sessionId },
        "capabilities",
      );
      return {
        commands: frame.commands ?? [],
        permission_modes: frame.permission_modes ?? [],
        features: frame.features ?? [],
      };
    } catch (error) {
      if (
        error instanceof HarnessError &&
        (error.code === "unknown_request" || error.code === "unsupported")
      ) {
        return null;
      }
      throw error;
    }
  }

  /**
   * Read the curated, secret-redacted view of `~/.rayu/config.toml` and its field schema.
   *
   * Gracefully returns `null` when connected to a `v1.15` or older daemon that
   * does not advertise `config_v1`.
   */
  async getConfig(sections?: string[]): Promise<ConfigStatePayload | null> {
    if (!this.hasCapability(CONFIG_CAPABILITY)) {
      return null;
    }
    try {
      const frame = await this.expectReply(
        sections === undefined
          ? { req: "get_config" }
          : { req: "get_config", sections },
        "config_state",
      );
      return {
        path: frame.path,
        sections: frame.sections ?? [],
        values: frame.values ?? {},
        schema: frame.schema ?? [],
      };
    } catch (error) {
      if (
        error instanceof HarnessError &&
        (error.code === "unknown_request" || error.code === "unsupported")
      ) {
        return null;
      }
      throw error;
    }
  }

  /**
   * Validate and atomically patch curated fields in `~/.rayu/config.toml`.
   *
   * Rejects with `HarnessError("unsupported", ...)` on older `v1.15` daemons
   * without `config_v1`, or `HarnessError("invalid_request", ...)` when
   * validation fails.
   */
  async patchConfig(patch: Record<string, unknown>): Promise<ConfigStatePayload> {
    if (!this.hasCapability(CONFIG_CAPABILITY)) {
      throw new HarnessError(
        "unsupported",
        "This harness does not support config_v1. Update the rayu runtime and API bridge.",
      );
    }
    const frame = await this.expectReply(
      { req: "patch_config", patch },
      "config_state",
    );
    return {
      path: frame.path,
      sections: frame.sections ?? [],
      values: frame.values ?? {},
      schema: frame.schema ?? [],
    };
  }

  async ping(): Promise<void> {
    await this.requestOk({ req: "ping" });
  }

  /**
   * Async iterator over stream events, optionally filtered to one session.
   *
   * Buffers frames that arrive between `next()` calls, so a consumer that
   * awaits slow work in the loop body does not silently drop deltas.
   */
  /**
   * Typed as the known event union so `switch (event.ev)` narrows each case.
   *
   * Unknown kinds can still arrive at runtime (the harness may add events
   * within protocol v1), so always keep a `default` branch. Use
   * `isKnownEvent` if you need to prove the distinction.
   */
  events(sessionId?: string): AsyncIterableIterator<ApiEvent> {
    const queue: ApiEvent[] = [];
    let resolveNext: ((result: IteratorResult<ApiEvent>) => void) | undefined;
    let done = false;

    const onEvent = (frame: ServerFrame) => {
      if (sessionId && "session_id" in frame && frame.session_id !== sessionId) return;
      if (resolveNext) {
        const resolve = resolveNext;
        resolveNext = undefined;
        resolve({ value: frame as ApiEvent, done: false });
      } else {
        queue.push(frame as ApiEvent);
      }
    };
    const onClose = () => {
      void stop();
    };

    const stop = (): Promise<IteratorResult<ApiEvent>> => {
      done = true;
      queue.length = 0;
      this.off("event", onEvent);
      this.off("close", onClose);
      if (resolveNext) {
        const resolve = resolveNext;
        resolveNext = undefined;
        resolve({ value: undefined as never, done: true });
      }
      return Promise.resolve({ value: undefined as never, done: true });
    };

    this.on("event", onEvent);
    this.once("close", onClose);

    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      next: () => {
        if (queue.length > 0) {
          return Promise.resolve({ value: queue.shift()!, done: false });
        }
        if (done) return stop();
        return new Promise<IteratorResult<ApiEvent>>((resolve) => {
          resolveNext = resolve;
        });
      },
      return: stop,
      throw: stop,
    };
  }

  /**
   * Stream events from every session through per-session child connections.
   *
   * The bridge has one attachment per connection, so a server-wide stream is
   * implemented by discovering persisted sessions, attaching one child client
   * to each, and fanning their events into this iterator. Discovery repeats so
   * sessions created after subscription are included.
   *
   * Delivery is at-least-from-attach, not historical replay: events emitted
   * before a child finishes attaching, or during an unexpected disconnect and
   * reattach, cannot be recovered by protocol v1. Ordering is preserved within
   * each session; no total ordering across sessions is claimed.
   *
   * Calling `return()`, aborting `signal`, or closing this client closes every
   * child connection. Custom transports are rejected because the SDK cannot
   * safely clone an arbitrary transport into independent session connections.
   */
  globalEvents(options: GlobalEventsOptions = {}): AsyncIterableIterator<ApiEvent> {
    if (!this.socketPath) {
      throw new HarnessError(
        "unsupported_transport",
        "globalEvents requires a native socket connection; custom transports cannot be cloned into per-session child connections",
      );
    }
    if (this.closed) {
      throw this.closeError ?? new HarnessError("disconnected", "harness connection closed");
    }

    const discoveryIntervalMs = options.discoveryIntervalMs ?? 1_000;
    const maxBufferedEvents = options.maxBufferedEvents ?? 10_000;
    if (!Number.isFinite(discoveryIntervalMs) || discoveryIntervalMs < 0) {
      throw new HarnessError("invalid_option", "discoveryIntervalMs must be a finite number >= 0");
    }
    if (!Number.isInteger(maxBufferedEvents) || maxBufferedEvents < 1) {
      throw new HarnessError("invalid_option", "maxBufferedEvents must be a positive integer");
    }

    type Waiter = {
      resolve: (result: IteratorResult<ApiEvent>) => void;
      reject: (error: Error) => void;
    };
    type Child = {
      client: RayucodeClient;
      stream: AsyncIterableIterator<ApiEvent>;
      pump?: Promise<void>;
    };

    const queue: ApiEvent[] = [];
    const children = new Map<string, Child>();
    const starting = new Set<string>();
    const startTasks = new Set<Promise<void>>();
    let waiter: Waiter | undefined;
    let stopped = false;
    let terminalError: Error | undefined;
    let discoveryTimer: NodeJS.Timeout | undefined;
    let cleanupPromise: Promise<void> | undefined;

    const settleWaiter = () => {
      if (!waiter) return;
      const pending = waiter;
      waiter = undefined;
      if (terminalError) pending.reject(terminalError);
      else pending.resolve({ value: undefined as never, done: true });
    };

    const onParentClose = (error?: Error) => {
      void finish(error);
    };
    const onAbort = () => {
      void finish();
    };

    const finish = (error?: Error): Promise<void> => {
      if (cleanupPromise) return cleanupPromise;
      stopped = true;
      terminalError = error;
      queue.length = 0;
      if (discoveryTimer) clearTimeout(discoveryTimer);
      this.off("close", onParentClose);
      options.signal?.removeEventListener("abort", onAbort);
      settleWaiter();

      const closing: Promise<unknown>[] = [];
      for (const { client, stream, pump } of children.values()) {
        closing.push(Promise.resolve(stream.return?.(undefined as never)));
        closing.push(client.close());
        if (pump) closing.push(pump);
      }
      children.clear();
      closing.push(...startTasks);
      cleanupPromise = Promise.allSettled(closing).then(() => undefined);
      return cleanupPromise;
    };

    const enqueue = (event: ApiEvent) => {
      if (stopped) return;
      if (waiter) {
        const pending = waiter;
        waiter = undefined;
        pending.resolve({ value: event, done: false });
        return;
      }
      if (queue.length >= maxBufferedEvents) {
        void finish(
          new HarnessError(
            "event_buffer_overflow",
            `globalEvents consumer fell behind ${maxBufferedEvents} buffered events`,
          ),
        );
        return;
      }
      queue.push(event);
    };

    const startChild = async (sessionId: string): Promise<void> => {
      if (stopped || children.has(sessionId) || starting.has(sessionId)) return;
      starting.add(sessionId);
      let child: RayucodeClient | undefined;
      try {
        child = await RayucodeClient.connect({
          socketPath: this.socketPath,
          clientName: `${this.clientName}/global-events`,
          requestTimeoutMs: this.requestTimeoutMs,
        });
        if (stopped) {
          await child.close();
          return;
        }
        const stream = child.events(sessionId);
        const childState: Child = { client: child, stream };
        children.set(sessionId, childState);
        await child.attachSession(sessionId);
        if (stopped) return;

        const pump = (async () => {
          try {
            for await (const event of stream) enqueue(event);
          } finally {
            if (children.get(sessionId) === childState) children.delete(sessionId);
            await childState.client.close();
          }
        })();
        childState.pump = pump;
        void pump;
      } catch (error) {
        if (child && children.get(sessionId)?.client === child) children.delete(sessionId);
        await child?.close();
        if (
          !stopped &&
          !(error instanceof HarnessError && error.code === "unknown_session")
        ) {
          void finish(error instanceof Error ? error : new Error(String(error)));
        }
      } finally {
        starting.delete(sessionId);
      }
    };

    const scan = async (): Promise<void> => {
      if (stopped) return;
      try {
        const sessions = await this.listSessions({ includeArchived: true });
        if (stopped) return;
        const tasks = sessions.map((session) => {
          const task = startChild(session.session_id);
          startTasks.add(task);
          void task.finally(() => startTasks.delete(task));
          return task;
        });
        await Promise.allSettled(tasks);
      } catch (error) {
        if (!stopped) void finish(error instanceof Error ? error : new Error(String(error)));
      }
      if (!stopped && discoveryIntervalMs > 0) {
        discoveryTimer = setTimeout(() => void scan(), discoveryIntervalMs);
        discoveryTimer.unref?.();
      }
    };

    this.once("close", onParentClose);
    if (options.signal?.aborted) void finish();
    else {
      options.signal?.addEventListener("abort", onAbort, { once: true });
      void scan();
    }

    return {
      [Symbol.asyncIterator]() {
        return this;
      },
      next: () => {
        if (queue.length > 0) {
          return Promise.resolve({ value: queue.shift()!, done: false });
        }
        if (terminalError) return Promise.reject(terminalError);
        if (stopped) {
          return Promise.resolve({ value: undefined as never, done: true });
        }
        if (waiter) {
          return Promise.reject(
            new HarnessError("concurrent_next", "globalEvents does not support concurrent next() calls"),
          );
        }
        return new Promise<IteratorResult<ApiEvent>>((resolve, reject) => {
          waiter = { resolve, reject };
        });
      },
      return: async () => {
        await finish();
        return { value: undefined as never, done: true };
      },
      throw: async (error?: unknown) => {
        await finish();
        throw error;
      },
    };
  }

  /**
   * Send a message and collect the assistant reply until the turn ends.
   *
   * The convenience path for scripts: one call in, the text and tool calls of
   * one turn out. `text` includes all narration in the turn. Use `finalText`
   * for the last framed assistant message. Streaming consumers should use
   * `events()` instead.
   */
  async run(
    sessionId: string,
    content: string,
    options: RunOptions = {},
  ): Promise<TurnResult> {
    const stream = this.events(sessionId);
    await this.sendMessage(sessionId, content, options.images ?? []);
    const result: TurnResult = {
      text: "", finalText: "", messages: [], reasoning: "", toolCalls: [], usage: undefined,
    };
    const parts: AssistantTextMessage[] = [];
    const messagesById = new Map<string, AssistantTextMessage>();
    const completed = new Set<AssistantTextMessage>();
    const messageFor = (id?: string): AssistantTextMessage => {
      const key = id ?? "";
      let message = messagesById.get(key);
      if (!message) {
        message = { text: "", ...(id === undefined ? {} : { messageId: id }) };
        messagesById.set(key, message);
        parts.push(message);
      }
      return message;
    };
    const finish = (): TurnResult => {
      result.messages = parts.filter((message) => completed.has(message) && message.text.length > 0);
      // Older bridges have no text_done. Do not guess boundaries from
      // reasoning or tools: retain the historical whole-turn result.
      result.finalText = result.messages.at(-1)?.text ?? result.text;
      return result;
    };
    for await (const event of stream) {
      options.onEvent?.(event);
      switch (event.ev) {
        // No casts here: the event union narrows on `ev`. That is the point
        // of keeping the unknown-kind catch-all out of `ApiEvent`, and it is
        // also what stops a renamed wire field from compiling.
        case "text_delta":
          result.text += event.text;
          messageFor(event.message_id).text += event.text;
          break;
        case "text_replace":
          messageFor(event.message_id).text = event.text;
          result.text = parts.map((message) => message.text).join("");
          break;
        case "text_done": {
          const key = event.message_id ?? "";
          const message = messagesById.get(key);
          if (message) {
            completed.add(message);
            if (event.stop_reason !== undefined) {
              message.stopReason = event.stop_reason;
            }
          }
          // Id-less framing still separates sequential messages. Keep keyed
          // messages addressable for authoritative corrections after completion.
          if (event.message_id === undefined) messagesById.delete(key);
          break;
        }
        case "reasoning_delta":
          result.reasoning += event.text;
          break;
        case "tool_done":
          result.toolCalls.push({
            callId: event.call_id,
            name: event.name,
            output: event.output,
            error: event.error,
            ...(event.duration_ms !== undefined ? { durationMs: event.duration_ms } : {}),
          });
          break;
        case "token_usage":
          result.usage = {
            input: event.input,
            output: event.output,
            cacheReadInput: event.cache_read_input,
            effectiveBudget: event.effective_budget,
          };
          break;
        case "rayu_credits":
          result.rayuCredits = event.turn_credits;
          break;
        case "permission_request":
          if (options.autoApprove) {
            await this.respondToPermission(sessionId, event.request_id, "allow");
          }
          break;
        case "turn_stopped":
          result.stopReason = event.reason;
          result.stopMessage = event.message;
          break;
        case "turn_done":
          await stream.return?.(undefined as never);
          return finish();
        case "error":
          await stream.return?.(undefined as never);
          throw new HarnessError(event.code ?? "internal", event.message ?? "harness error");
      }
    }
    return finish();
  }

  /**
   * Send a message and parse the assistant's answer as JSON validated by schema.
   *
   * This is an SDK-level contract: it does not require a special bridge or model
   * feature. The initial prompt asks for JSON only; if the response is not JSON
   * or fails Ajv validation, the client sends a bounded number of corrective
   * prompts that include the normalized validation errors and the prior text.
   */
  async runStructured<T = unknown>(
    sessionId: string,
    content: string,
    options: RunStructuredOptions<T>,
  ): Promise<StructuredTurnResult<T>> {
    const { schema, maxRetries = 2, ...runOptions } = options;
    assertRetryCount(maxRetries);
    const validate = compileStructuredSchema(schema);
    const attempts: StructuredOutputAttempt[] = [];
    let prompt = buildStructuredPrompt(content, schema);

    for (let attemptNumber = 1; attemptNumber <= maxRetries + 1; attemptNumber += 1) {
      const turn = await this.run(sessionId, prompt, runOptions);
      const validation = validateStructuredText(turn.finalText, validate);
      const attempt: StructuredOutputAttempt = {
        attempt: attemptNumber,
        text: turn.finalText,
        errors: validation.errors,
      };
      attempts.push(attempt);
      if (validation.ok) return { ...turn, data: validation.data, attempts };
      prompt = buildStructuredCorrectionPrompt(schema, attempt);
    }

    throw new StructuredOutputError(attempts);
  }

  /**
   * Request an idle-only safe upgrade of the shared local daemon and bridge to
   * a verified binary inside the shared builds store (`upgrade_runtime_v1`).
   */
  async upgradeRuntime(
    candidate: string,
  ): Promise<{ status: string; message: string; version?: string }> {
    const frame = await this.expectReply(
      { req: "upgrade_runtime", candidate },
      "upgrade_runtime_result",
    );
    return {
      status: frame.status,
      message: frame.message,
      ...(frame.version !== undefined ? { version: frame.version } : {}),
    };
  }

  /**
   * Disconnect, and stop the instance if this client launched one.
   *
   * Returns a promise so a launched instance can be awaited to a stop; for a
   * plain `connect()` client it resolves immediately and can be ignored.
   */
  close(): Promise<void> {
    if (this.closePromise) {
      return this.closePromise;
    }
    this.toolCallbacks.close();
    this.transport.close();
    const instance = this.instance;
    this.instance = undefined;
    this.closePromise = instance ? instance.shutdown() : Promise.resolve();
    return this.closePromise;
  }
}

export interface TurnResult {
  /** Absent for natural completion. Failures still throw after onEvent. */
  stopReason?: TurnStopReason;
  stopMessage?: string;
  /** All assistant text deltas in the turn, including process narration. */
  text: string;
  /** Last completed assistant message, or whole-turn text on older bridges. */
  finalText: string;
  /** Completed text messages. Empty when the bridge does not support framing. */
  messages: AssistantTextMessage[];
  reasoning: string;
  toolCalls: Array<{
    callId: string;
    name: string;
    output: string;
    error?: string;
    durationMs?: number;
  }>;
  usage?: { input: number; output: number; cacheReadInput?: number; effectiveBudget?: number };
  /** Total Rayu gateway credits charged across all requests in this turn. */
  rayuCredits?: number;
}

export interface AssistantTextMessage {
  /** Stream-local correlation id, not a persisted history message id. */
  messageId?: string;
  text: string;
  /** Provider stop reason reported on `text_done`, when available. */
  stopReason?: string;
}

export interface StructuredTurnResult<T> extends TurnResult {
  /** Parsed JSON value validated against the caller's schema. */
  data: T;
  /** All attempts, including invalid retries and the final successful response. */
  attempts: StructuredOutputAttempt[];
}

export { HarnessError };
