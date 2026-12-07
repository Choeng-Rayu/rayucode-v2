/**
 * Canonical client-side state model, parsers, and normalizers for RayuCode
 * Agent Swarms (`swarm`/`communicate`) and in-process Subagents
 * (`subagent`/`task`/`review`/`judge`).
 *
 * Grounded 1:1 in `rayucode-v2`:
 * - `crates/rayucode-app-core/src/tool/communicate.rs` (`"swarm"` tool)
 * - `crates/rayucode-app-core/src/server/swarm.rs` & `client_lifecycle.rs`
 * - `crates/rayucode-app-core/src/server/subagent_registry.rs`
 * - `crates/rayucode-tui-messages/src/swarm_collapse.rs`
 *
 * Shared cleanly across RayuCode Desktop and RayuCode for VS Code.
 */

export type SwarmAgentLifecycleStatus =
  | "spawned"
  | "ready"
  | "running"
  | "streaming"
  | "thinking"
  | "waiting"
  | "blocked"
  | "completed"
  | "failed"
  | "stopped"
  | "crashed";

export type SwarmAgentKind =
  | "coordinator"
  | "worker"
  | "subagent"
  | "review"
  | "judge";

export interface SwarmAgentLiveStatus {
  phase: string;
  elapsedMs?: number;
  toolName?: string;
  toolIntent?: string;
  statusDetail?: string;
  inputTokens?: number;
  outputTokens?: number;
  outputTps?: number;
  batchProgress?: [number, number];
}

export interface SwarmAgentToolIntent {
  toolName: string;
  intent: string;
  done: boolean;
}

export interface SwarmAgentTodoItem {
  id?: string;
  content: string;
  status: "pending" | "in_progress" | "completed";
  toolIntents?: SwarmAgentToolIntent[];
}

export interface SwarmAgentNode {
  id: string;
  sessionId: string;
  name: string;
  kind: SwarmAgentKind;
  role: string;
  swarmId?: string;
  parentSessionId?: string;
  status: SwarmAgentLifecycleStatus;
  taskLabel?: string;
  prompt?: string;
  detail?: string;
  model?: string;
  effort?: string;
  workingDir?: string;
  isHeadless?: boolean;
  elapsedSecs?: number;
  liveStatus?: SwarmAgentLiveStatus;
  todoItems: SwarmAgentTodoItem[];
  todoCompleted: number;
  todoTotal: number;
  filesTouched: string[];
  outputTail?: string;
  completionReport?: string;
  waitReason?: string;
  isCurrentSession?: boolean;
}

export type SwarmDialogueKind =
  | "spawn"
  | "dm"
  | "broadcast"
  | "channel"
  | "report"
  | "subagent"
  | "lifecycle";

export interface SwarmDialogueMessage {
  id: string;
  seq?: number;
  kind: SwarmDialogueKind;
  fromId: string;
  fromName: string;
  toId?: string;
  toName: string;
  channel?: string;
  tldr?: string;
  body: string;
  timestampMs?: number;
  status?: "pending" | "delivered" | "completed" | "error";
}

export interface SwarmPlanItemSummary {
  id: string;
  title: string;
  status: string;
  owner?: string;
  detail?: string;
}

export interface SwarmActivityModel {
  swarmId?: string;
  label?: string;
  rootSessionId?: string;
  planVersion?: number;
  agents: SwarmAgentNode[];
  messages: SwarmDialogueMessage[];
  planItems: SwarmPlanItemSummary[];
  hasActiveWork: boolean;
  updatedAtMs: number;
}

export interface SwarmToolCallRecord {
  id: string;
  name: string;
  input?: Record<string, unknown> | null;
  output?: string;
  error?: string;
  status?: "running" | "done" | "error";
  durationMs?: number;
  timestampMs?: number;
}

export interface SwarmSyntheticNotice {
  id: string;
  content: string;
  timestampMs?: number;
}

export interface SwarmLivePushMessage {
  session_id: string;
  swarm_id?: string;
  seq?: number;
  kind: string;
  from_session: string;
  from_name?: string;
  to_session?: string;
  to_name?: string;
  channel?: string;
  tldr?: string;
  message: string;
  timestamp_ms: number;
}

export interface SwarmActivitySummary {
  totalAgents: number;
  workerCount: number;
  subagentCount: number;
  runningCount: number;
  completedCount: number;
  blockedCount: number;
  failedCount: number;
  stoppedCount: number;
  messageCount: number;
  todoCompleted: number;
  todoTotal: number;
  overallPercent: number | null;
  hasActiveWork: boolean;
  allCompleted: boolean;
  hasErrors: boolean;
  elapsedSecs: number;
  headline: string;
}

const SWARM_TOOL_NAMES = new Set(["swarm", "communicate"]);
const SUBAGENT_TOOL_NAMES = new Set([
  "subagent",
  "task",
  "task_runner",
  "review",
  "autoreview",
  "judge",
  "autojudge",
]);

const SWARM_TLDR_MARKER = "\u200b\u200b";
const SWARM_TLDR_STATES = new Set([
  "swarm-tldr:collapsed",
  "swarm-tldr:expanded",
]);
const INLINE_PREVIEW_MAX = 120;

export function isSwarmToolName(name: string | null | undefined): boolean {
  if (!name) return false;
  return SWARM_TOOL_NAMES.has(name.trim().toLowerCase());
}

export function isSubagentToolName(name: string | null | undefined): boolean {
  if (!name) return false;
  return SUBAGENT_TOOL_NAMES.has(name.trim().toLowerCase());
}

export function isSwarmOrSubagentToolName(
  name: string | null | undefined,
): boolean {
  return isSwarmToolName(name) || isSubagentToolName(name);
}

export function isSwarmAgentActiveStatus(
  status: SwarmAgentLifecycleStatus,
): boolean {
  return (
    status === "spawned" ||
    status === "running" ||
    status === "streaming" ||
    status === "thinking" ||
    status === "waiting" ||
    status === "blocked"
  );
}

export function normalizeSwarmLifecycleStatus(
  raw: unknown,
  fallback: SwarmAgentLifecycleStatus = "ready",
): SwarmAgentLifecycleStatus {
  const s = String(raw ?? "")
    .trim()
    .toLowerCase();
  if (!s) return fallback;
  if (s === "running" || s === "active" || s === "working" || s === "running_tool" || s === "sending") {
    return "running";
  }
  if (s === "streaming") return "streaming";
  if (s === "thinking" || s === "reasoning") return "thinking";
  if (s === "spawned" || s === "starting" || s === "queued") return "spawned";
  if (s === "ready" || s === "idle" || s === "coordinating") return "ready";
  if (s === "waiting" || s === "waiting_network") return "waiting";
  if (s === "blocked" || s === "stalled") return "blocked";
  if (s === "completed" || s === "done" || s === "finished" || s === "succeeded") {
    return "completed";
  }
  if (s === "failed" || s === "error") return "failed";
  if (s === "crashed") return "crashed";
  if (s === "stopped" || s === "cancelled" || s === "canceled" || s === "paused") {
    return "stopped";
  }
  return fallback;
}

/**
 * Unwraps Rust TUI `swarm-tldr` zero-width encoded content if present:
 * `\u200b\u200bswarm-tldr:(collapsed|expanded)\u200b\u200b{tldr}\n{body}`
 */
export function unwrapSwarmTldrContent(raw: string): {
  tldr?: string;
  body: string;
} {
  if (!raw) return { body: "" };
  if (raw.startsWith(SWARM_TLDR_MARKER)) {
    const afterStart = raw.slice(SWARM_TLDR_MARKER.length);
    const secondIdx = afterStart.indexOf(SWARM_TLDR_MARKER);
    if (secondIdx > 0) {
      const state = afterStart.slice(0, secondIdx);
      if (SWARM_TLDR_STATES.has(state)) {
        const rest = afterStart.slice(secondIdx + SWARM_TLDR_MARKER.length);
        const nl = rest.indexOf("\n");
        if (nl >= 0) {
          const tldr = rest.slice(0, nl).trim();
          const body = rest.slice(nl + 1).trim();
          return {
            tldr: tldr || undefined,
            body: body || tldr,
          };
        }
        const tldr = rest.trim();
        return { tldr: tldr || undefined, body: tldr };
      }
    }
  }
  return { body: raw.trim() };
}

export function previewSwarmText(
  text: string,
  maxChars: number = INLINE_PREVIEW_MAX,
): string {
  const firstLine =
    text
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line.length > 0) ?? "";
  const collapsed = firstLine.replace(/\s+/g, " ").trim();
  if (collapsed.length <= maxChars) return collapsed;
  return `${collapsed.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`;
}

export function formatSwarmElapsed(seconds: number | undefined): string {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds < 0) {
    return "";
  }
  const total = Math.floor(seconds);
  const hours = Math.floor(total / 3600);
  const mins = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  if (hours > 0) {
    return `${hours}:${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  }
  if (mins > 0) {
    return `${mins}m ${String(secs).padStart(2, "0")}s`;
  }
  return `${secs}s`;
}

export function formatSwarmLivePhase(agent: SwarmAgentNode): string {
  const live = agent.liveStatus;
  if (live) {
    if (live.toolName) {
      return live.toolIntent
        ? `${live.toolName} · ${previewSwarmText(live.toolIntent, 72)}`
        : `Running ${live.toolName}`;
    }
    if (live.statusDetail && live.statusDetail.trim()) {
      return previewSwarmText(live.statusDetail.trim(), 80);
    }
    const phaseLower = live.phase.toLowerCase();
    if (phaseLower === "streaming") {
      return typeof live.outputTps === "number" && live.outputTps > 0
        ? `Streaming · ${Math.round(live.outputTps)} tok/s`
        : "Streaming response";
    }
    if (phaseLower === "thinking") return "Reasoning";
    if (phaseLower === "sending") return "Waiting for model";
    if (phaseLower === "running_tool") return "Running tool";
  }
  if (agent.waitReason) {
    return previewSwarmText(agent.waitReason, 80);
  }
  if (agent.detail) {
    return previewSwarmText(agent.detail, 80);
  }
  const activeTodo = agent.todoItems.find((t) => t.status === "in_progress");
  if (activeTodo) {
    return previewSwarmText(activeTodo.content, 80);
  }
  switch (agent.status) {
    case "completed":
      return agent.completionReport
        ? previewSwarmText(agent.completionReport, 80)
        : "Completed";
    case "failed":
    case "crashed":
      return "Failed";
    case "stopped":
      return "Stopped";
    case "blocked":
      return "Blocked";
    case "waiting":
      return "Waiting";
    case "spawned":
      return "Starting worker…";
    case "ready":
      return agent.kind === "coordinator" ? "Coordinating swarm" : "Ready";
    default:
      return agent.taskLabel ? previewSwarmText(agent.taskLabel, 80) : "Working";
  }
}

function asRecord(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function asArray(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

function nonEmptyString(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

function canonicalSwarmAction(raw: unknown): string {
  const action = String(raw ?? "")
    .trim()
    .toLowerCase();
  switch (action) {
    case "inbox":
    case "messages":
    case "check_messages":
    case "read_messages":
    case "read_inbox":
      return "read";
    case "send":
    case "msg":
    case "send_message":
    case "dm":
    case "dm_session":
    case "direct_message":
    case "whisper":
      return "message";
    case "broadcast_all":
    case "announce":
      return "broadcast";
    case "agents":
    case "members":
    case "list_agents":
    case "list_members":
    case "roster":
      return "list";
    case "swarms":
    case "list_swarm":
    case "swarm_list":
      return "list_swarms";
    case "kill":
    case "terminate":
      return "stop";
    case "wake":
      return "resume";
    default:
      return action;
  }
}

function subagentKindFromToolName(name: string): "subagent" | "review" | "judge" {
  const lower = name.trim().toLowerCase();
  if (lower === "review" || lower === "autoreview") return "review";
  if (lower === "judge" || lower === "autojudge") return "judge";
  return "subagent";
}

function parseSpawnOutputSessionId(output: string | undefined): string | undefined {
  if (!output) return undefined;
  const patterns = [
    /session(?:_id|\s+id)?\s*[:=#]\s*`?([A-Za-z0-9_.:-]+)`?/i,
    /\((?:session\s+)?(ses_[A-Za-z0-9_-]+)\)/i,
    /\b(ses_[A-Za-z0-9_-]{2,})\b/,
    /\bsession\s+`?([A-Za-z0-9_.:-]+)`?/i,
  ];
  for (const re of patterns) {
    const m = output.match(re);
    if (m?.[1]) return m[1].trim();
  }
  return undefined;
}

function parseLiveStatus(raw: unknown): SwarmAgentLiveStatus | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const obj = raw as Record<string, unknown>;
  const phase = nonEmptyString(obj.phase) ?? "running";
  const elapsedMs =
    typeof obj.elapsed_ms === "number"
      ? obj.elapsed_ms
      : typeof obj.elapsedMs === "number"
        ? obj.elapsedMs
        : undefined;
  const tpsMilli =
    typeof obj.output_tps_milli === "number" ? obj.output_tps_milli : undefined;
  const outputTps =
    typeof tpsMilli === "number"
      ? tpsMilli / 1000
      : typeof obj.outputTps === "number"
        ? obj.outputTps
        : undefined;
  const rawBatch = obj.batch_progress ?? obj.batchProgress;
  let batchProgress: [number, number] | undefined;
  if (
    Array.isArray(rawBatch) &&
    rawBatch.length === 2 &&
    typeof rawBatch[0] === "number" &&
    typeof rawBatch[1] === "number"
  ) {
    batchProgress = [rawBatch[0], rawBatch[1]];
  }
  return {
    phase,
    elapsedMs,
    toolName: nonEmptyString(obj.tool_name ?? obj.toolName),
    toolIntent: nonEmptyString(obj.tool_intent ?? obj.toolIntent),
    statusDetail: nonEmptyString(obj.status_detail ?? obj.statusDetail),
    inputTokens:
      typeof obj.input_tokens === "number" ? obj.input_tokens : undefined,
    outputTokens:
      typeof obj.output_tokens === "number" ? obj.output_tokens : undefined,
    outputTps,
    batchProgress,
  };
}

function parseTodoItems(raw: unknown): SwarmAgentTodoItem[] {
  return asArray(raw)
    .map((item, idx): SwarmAgentTodoItem | null => {
      const obj = asRecord(item);
      const content = nonEmptyString(obj.content ?? obj.text ?? obj.title);
      if (!content) return null;
      const st = String(obj.status ?? "pending").toLowerCase();
      const status: SwarmAgentTodoItem["status"] =
        st === "completed" || st === "done"
          ? "completed"
          : st === "in_progress" || st === "now" || st === "active"
            ? "in_progress"
            : "pending";
      const toolIntents: SwarmAgentToolIntent[] = asArray(
        obj.tool_intents ?? obj.toolIntents,
      )
        .map((ti): SwarmAgentToolIntent | null => {
          const tObj = asRecord(ti);
          const toolName = nonEmptyString(tObj.tool_name ?? tObj.toolName);
          const intent = nonEmptyString(tObj.intent ?? tObj.label);
          if (!toolName && !intent) return null;
          return {
            toolName: toolName ?? "tool",
            intent: intent ?? toolName ?? "tool",
            done: Boolean(tObj.done),
          };
        })
        .filter((x): x is SwarmAgentToolIntent => x !== null);
      return {
        id: nonEmptyString(obj.id) ?? `todo_${idx + 1}`,
        content,
        status,
        ...(toolIntents.length > 0 ? { toolIntents } : {}),
      };
    })
    .filter((x): x is SwarmAgentTodoItem => x !== null);
}

function parseTodoProgressTuple(
  raw: unknown,
  items: SwarmAgentTodoItem[],
): { completed: number; total: number } {
  if (
    Array.isArray(raw) &&
    raw.length === 2 &&
    typeof raw[0] === "number" &&
    typeof raw[1] === "number"
  ) {
    return { completed: raw[0], total: raw[1] };
  }
  if (typeof raw === "string") {
    const m = raw.match(/(\d+)\s*\/\s*(\d+)/);
    if (m) {
      return { completed: Number(m[1]), total: Number(m[2]) };
    }
  }
  const completed = items.filter((item) => item.status === "completed").length;
  return { completed, total: items.length };
}

function parseSyntheticSwarmNotice(
  notice: SwarmSyntheticNotice,
  rootSessionId: string,
  rootName: string,
): { message: SwarmDialogueMessage; senderName?: string; isCompletion?: boolean } | null {
  const { tldr, body } = unwrapSwarmTldrContent(notice.content);
  const trimmed = body.trim();
  if (!trimmed) return null;

  // Cross-swarm DM: "Cross-swarm DM from <name> (swarm '<label>'): <body>"
  const crossDm = trimmed.match(
    /^Cross-swarm DM from ([^:]+):\s*([\s\S]+)$/i,
  );
  if (crossDm) {
    const fromName = crossDm[1].trim();
    const inner = unwrapSwarmTldrContent(crossDm[2].trim());
    const text = inner.body;
    return {
      senderName: fromName,
      message: {
        id: `notice-${notice.id}`,
        kind: "dm",
        fromId: `name:${fromName.toLowerCase()}`,
        fromName,
        toId: rootSessionId,
        toName: rootName,
        tldr: tldr ?? inner.tldr ?? previewSwarmText(text),
        body: text,
        timestampMs: notice.timestampMs,
        status: "delivered",
      },
    };
  }

  // Direct message: "DM from <name>: <body>"
  const dm = trimmed.match(/^DM from ([^:]+):\s*([\s\S]+)$/i);
  if (dm) {
    const fromName = dm[1].trim();
    const inner = unwrapSwarmTldrContent(dm[2].trim());
    const text = inner.body;
    return {
      senderName: fromName,
      message: {
        id: `notice-${notice.id}`,
        kind: "dm",
        fromId: `name:${fromName.toLowerCase()}`,
        fromName,
        toId: rootSessionId,
        toName: rootName,
        tldr: tldr ?? inner.tldr ?? previewSwarmText(text),
        body: text,
        timestampMs: notice.timestampMs,
        status: "delivered",
      },
    };
  }

  // Channel message: "#<channel> from <name>: <body>"
  const chan = trimmed.match(/^#([^\s:]+)\s+from\s+([^:]+):\s*([\s\S]+)$/i);
  if (chan) {
    const channel = chan[1].trim();
    const fromName = chan[2].trim();
    const inner = unwrapSwarmTldrContent(chan[3].trim());
    const text = inner.body;
    return {
      senderName: fromName,
      message: {
        id: `notice-${notice.id}`,
        kind: "channel",
        fromId: `name:${fromName.toLowerCase()}`,
        fromName,
        toName: `#${channel}`,
        channel,
        tldr: tldr ?? inner.tldr ?? previewSwarmText(text),
        body: text,
        timestampMs: notice.timestampMs,
        status: "delivered",
      },
    };
  }

  // Broadcast: "broadcast from <name>: <body>"
  const bcast = trimmed.match(/^broadcast from ([^:]+):\s*([\s\S]+)$/i);
  if (bcast) {
    const fromName = bcast[1].trim();
    const inner = unwrapSwarmTldrContent(bcast[2].trim());
    const text = inner.body;
    return {
      senderName: fromName,
      message: {
        id: `notice-${notice.id}`,
        kind: "broadcast",
        fromId: `name:${fromName.toLowerCase()}`,
        fromName,
        toName: "@all",
        tldr: tldr ?? inner.tldr ?? previewSwarmText(text),
        body: text,
        timestampMs: notice.timestampMs,
        status: "delivered",
      },
    };
  }

  // Automatic worker output / completion report:
  // "Worker <name> completed..." / "Agent <name> finished..." / "**Swarm** <name> ..."
  const workerReport = trimmed.match(
    /^(?:\u{1F41D}\s*)?(?:\*\*Swarm[^*]*\*\*\s*[-:·]?\s*)?(?:Worker|Agent)\s+`?([^\s`:]+)`?\s+(completed|finished|failed|crashed|stopped)[\s:.-]*([\s\S]*)$/iu,
  );
  if (workerReport) {
    const fromName = workerReport[1].trim();
    const outcome = workerReport[2].trim().toLowerCase();
    const rawReport = workerReport[3]?.trim() || trimmed;
    const inner = unwrapSwarmTldrContent(rawReport);
    const reportBody = inner.body || rawReport;
    const isErr = outcome === "failed" || outcome === "crashed";
    return {
      senderName: fromName,
      isCompletion: true,
      message: {
        id: `notice-${notice.id}`,
        kind: "report",
        fromId: `name:${fromName.toLowerCase()}`,
        fromName,
        toId: rootSessionId,
        toName: rootName,
        tldr: tldr ?? inner.tldr ?? previewSwarmText(reportBody),
        body: reportBody,
        timestampMs: notice.timestampMs,
        status: isErr ? "error" : "completed",
      },
    };
  }

  // Generic **Swarm ...** notification
  if (/^(?:\u{1F41D}\s*)?\*\*Swarm\b/iu.test(trimmed)) {
    const cleaned = trimmed
      .replace(/^(?:\u{1F41D}\s*)?\*\*Swarm[^*]*\*\*\s*[-:·]?\s*/iu, "")
      .trim();
    return {
      message: {
        id: `notice-${notice.id}`,
        kind: "lifecycle",
        fromId: "swarm",
        fromName: "Swarm",
        toId: rootSessionId,
        toName: rootName,
        tldr: tldr ?? previewSwarmText(cleaned || trimmed),
        body: cleaned || trimmed,
        timestampMs: notice.timestampMs,
        status: "delivered",
      },
    };
  }

  return null;
}

/**
 * Extracts structured Swarm & Subagent nodes and Main Agent <-> Agent dialogue
 * directly from a chat turn's tool calls and synthetic swarm notifications.
 * Works identically for live streaming turns and persisted session history.
 */
export function extractSwarmActivityFromToolCalls(options: {
  toolCalls: readonly SwarmToolCallRecord[];
  syntheticNotices?: readonly SwarmSyntheticNotice[];
  rootSessionId?: string | null;
  rootName?: string;
  rootModel?: string;
  isTurnLive?: boolean;
}): SwarmActivityModel | null {
  const {
    toolCalls,
    syntheticNotices = [],
    rootSessionId,
    rootName = "Main Agent",
    rootModel,
    isTurnLive = false,
  } = options;

  const relevantCalls = toolCalls.filter((c) => isSwarmOrSubagentToolName(c.name));
  const rootId = nonEmptyString(rootSessionId) ?? "coordinator";

  const parsedNotices = syntheticNotices
    .map((n) => parseSyntheticSwarmNotice(n, rootId, rootName))
    .filter(
      (
        item,
      ): item is {
        message: SwarmDialogueMessage;
        senderName?: string;
        isCompletion?: boolean;
      } => item !== null,
    );

  if (relevantCalls.length === 0 && parsedNotices.length === 0) {
    return null;
  }

  const agentsByKey = new Map<string, SwarmAgentNode>();
  const messages: SwarmDialogueMessage[] = [];
  let sawSwarmAction = false;

  const findOrCreateWorker = (
    nameOrId: string,
    seed?: Partial<SwarmAgentNode>,
  ): SwarmAgentNode => {
    const norm = nameOrId.trim().toLowerCase();
    for (const existing of agentsByKey.values()) {
      if (
        existing.sessionId.toLowerCase() === norm ||
        existing.name.toLowerCase() === norm ||
        existing.id.toLowerCase() === norm
      ) {
        if (seed) {
          Object.assign(existing, {
            ...seed,
            todoItems: seed.todoItems ?? existing.todoItems,
            filesTouched: seed.filesTouched ?? existing.filesTouched,
          });
        }
        return existing;
      }
    }
    const created: SwarmAgentNode = {
      id: seed?.id ?? `worker:${norm}`,
      sessionId: seed?.sessionId ?? `worker:${norm}`,
      name: seed?.name ?? nameOrId.trim(),
      kind: seed?.kind ?? "worker",
      role: seed?.role ?? "worker",
      parentSessionId: rootId,
      status: seed?.status ?? (isTurnLive ? "running" : "completed"),
      taskLabel: seed?.taskLabel,
      prompt: seed?.prompt,
      detail: seed?.detail,
      model: seed?.model,
      workingDir: seed?.workingDir,
      isHeadless: seed?.isHeadless ?? true,
      elapsedSecs: seed?.elapsedSecs,
      liveStatus: seed?.liveStatus,
      todoItems: seed?.todoItems ?? [],
      todoCompleted: seed?.todoCompleted ?? 0,
      todoTotal: seed?.todoTotal ?? 0,
      filesTouched: seed?.filesTouched ?? [],
      outputTail: seed?.outputTail,
      completionReport: seed?.completionReport,
      waitReason: seed?.waitReason,
    };
    agentsByKey.set(created.id, created);
    return created;
  };

  for (const call of relevantCalls) {
    const input = asRecord(call.input);
    const callStatus =
      call.error || call.status === "error"
        ? "error"
        : call.status === "running"
          ? "running"
          : "done";
    const elapsedSecs =
      typeof call.durationMs === "number" && call.durationMs > 0
        ? Math.max(1, Math.round(call.durationMs / 1000))
        : undefined;

    if (isSubagentToolName(call.name)) {
      const kind = subagentKindFromToolName(call.name);
      const label =
        nonEmptyString(input.description ?? input.label ?? input.title) ??
        nonEmptyString(input.subagent_type) ??
        (kind === "review"
          ? "Code Review"
          : kind === "judge"
            ? "Judge"
            : "Subagent");
      const role =
        nonEmptyString(input.subagent_type ?? input.role) ?? kind;
      const prompt = nonEmptyString(input.prompt ?? input.task ?? input.message);
      const model = nonEmptyString(input.model);
      const subSessionId = nonEmptyString(input.session_id) ?? call.id;

      const nodeStatus: SwarmAgentLifecycleStatus =
        callStatus === "error"
          ? "failed"
          : callStatus === "running"
            ? "running"
            : "completed";

      const node: SwarmAgentNode = {
        id: call.id,
        sessionId: subSessionId,
        name: label,
        kind,
        role,
        parentSessionId: rootId,
        status: nodeStatus,
        taskLabel: label,
        prompt,
        detail:
          call.error ||
          (callStatus === "running"
            ? "Working on delegated task…"
            : call.output
              ? previewSwarmText(call.output, 100)
              : "Completed"),
        model,
        isHeadless: true,
        elapsedSecs,
        liveStatus:
          callStatus === "running"
            ? { phase: "running", elapsedMs: call.durationMs }
            : undefined,
        todoItems: [],
        todoCompleted: nodeStatus === "completed" ? 1 : 0,
        todoTotal: 1,
        filesTouched: [],
        completionReport:
          callStatus === "done" && call.output ? call.output.trim() : undefined,
      };
      agentsByKey.set(node.id, node);

      // Main Agent -> Subagent dispatch message
      messages.push({
        id: `sub-req-${call.id}`,
        kind: "subagent",
        fromId: rootId,
        fromName: rootName,
        toId: node.sessionId,
        toName: label,
        tldr: label,
        body: prompt ?? label,
        timestampMs: call.timestampMs,
        status: callStatus === "running" ? "pending" : "delivered",
      });

      // Subagent -> Main Agent completion/error report
      if (callStatus !== "running" && (call.output || call.error)) {
        const replyBody = (call.error || call.output || "").trim();
        messages.push({
          id: `sub-res-${call.id}`,
          kind: "report",
          fromId: node.sessionId,
          fromName: label,
          toId: rootId,
          toName: rootName,
          tldr: previewSwarmText(replyBody),
          body: replyBody,
          timestampMs: call.timestampMs,
          status: callStatus === "error" ? "error" : "completed",
        });
      }
      continue;
    }

    // Swarm / Communicate tool
    sawSwarmAction = true;
    const action = canonicalSwarmAction(input.action);

    if (action === "spawn") {
      const parsedSid = parseSpawnOutputSessionId(call.output);
      const label =
        nonEmptyString(input.label ?? input.name) ??
        parsedSid ??
        `worker-${agentsByKey.size + 1}`;
      const prompt = nonEmptyString(
        input.initial_message ?? input.prompt ?? input.task,
      );
      const profile = nonEmptyString(input.profile);
      const model = profile
        ? `profile:${profile.replace(/^profile:/i, "")}`
        : nonEmptyString(input.model);
      const workingDir = nonEmptyString(input.working_dir);
      const workerStatus: SwarmAgentLifecycleStatus =
        callStatus === "error"
          ? "failed"
          : callStatus === "running"
            ? "spawned"
            : isTurnLive
              ? "running"
              : "completed";

      const worker = findOrCreateWorker(parsedSid ?? label, {
        id: parsedSid ?? `spawn:${call.id}`,
        sessionId: parsedSid ?? `spawn:${call.id}`,
        name: label,
        kind: "worker",
        role: nonEmptyString(input.role) ?? "worker",
        status: workerStatus,
        taskLabel: label,
        prompt,
        detail:
          call.error ??
          (prompt ? previewSwarmText(prompt, 100) : "Spawned swarm worker"),
        model,
        workingDir,
        isHeadless: input.spawn_mode !== "visible",
        elapsedSecs,
      });

      messages.push({
        id: `sw-spawn-${call.id}`,
        kind: "spawn",
        fromId: rootId,
        fromName: rootName,
        toId: worker.sessionId,
        toName: worker.name,
        tldr: label,
        body: prompt ?? call.output?.trim() ?? `Spawned ${worker.name}`,
        timestampMs: call.timestampMs,
        status:
          callStatus === "error"
            ? "error"
            : callStatus === "running"
              ? "pending"
              : "delivered",
      });
    } else if (action === "message") {
      const targetRaw = nonEmptyString(
        input.to_session ?? input.target_session ?? input.to,
      );
      const channel = nonEmptyString(input.channel);
      const toSwarm = nonEmptyString(input.to_swarm);
      const rawBody =
        nonEmptyString(input.message) ??
        nonEmptyString(call.output) ??
        "Sent swarm message";
      const { tldr: unwrappedTldr, body } = unwrapSwarmTldrContent(rawBody);
      const tldr = nonEmptyString(input.tldr) ?? unwrappedTldr;

      let toName = "@all";
      let toId: string | undefined;
      let kind: SwarmDialogueKind = "broadcast";
      if (targetRaw) {
        const worker = findOrCreateWorker(targetRaw);
        toName = toSwarm ? `${worker.name} (${toSwarm})` : worker.name;
        toId = worker.sessionId;
        kind = "dm";
      } else if (channel) {
        toName = `#${channel.replace(/^#/, "")}`;
        kind = "channel";
      } else if (toSwarm) {
        toName = `swarm:${toSwarm}`;
        kind = "dm";
      }

      messages.push({
        id: `sw-msg-${call.id}`,
        kind,
        fromId: rootId,
        fromName: rootName,
        toId,
        toName,
        channel: channel?.replace(/^#/, ""),
        tldr: tldr ?? previewSwarmText(body),
        body,
        timestampMs: call.timestampMs,
        status:
          callStatus === "error"
            ? "error"
            : callStatus === "running"
              ? "pending"
              : "delivered",
      });
    } else if (action === "broadcast") {
      const rawBody =
        nonEmptyString(input.message) ??
        nonEmptyString(call.output) ??
        "Broadcasted update to swarm";
      const { tldr: unwrappedTldr, body } = unwrapSwarmTldrContent(rawBody);
      const tldr = nonEmptyString(input.tldr) ?? unwrappedTldr;

      messages.push({
        id: `sw-bcast-${call.id}`,
        kind: "broadcast",
        fromId: rootId,
        fromName: rootName,
        toName: "@all",
        tldr: tldr ?? previewSwarmText(body),
        body,
        timestampMs: call.timestampMs,
        status:
          callStatus === "error"
            ? "error"
            : callStatus === "running"
              ? "pending"
              : "delivered",
      });
    } else if (action === "stop") {
      const targetRaw =
        nonEmptyString(input.target_session ?? input.to_session) ??
        (Array.isArray(input.session_ids) && typeof input.session_ids[0] === "string"
          ? input.session_ids[0]
          : undefined);
      if (targetRaw) {
        const worker = findOrCreateWorker(targetRaw);
        if (callStatus === "done") {
          worker.status = "stopped";
        }
        messages.push({
          id: `sw-stop-${call.id}`,
          kind: "lifecycle",
          fromId: rootId,
          fromName: rootName,
          toId: worker.sessionId,
          toName: worker.name,
          tldr: `Stopped ${worker.name}`,
          body: call.output?.trim() || `Stopped worker ${worker.name}`,
          timestampMs: call.timestampMs,
          status: callStatus === "error" ? "error" : "delivered",
        });
      }
    } else if (action === "resume" || action === "retry") {
      const targetRaw = nonEmptyString(input.target_session ?? input.to_session);
      if (targetRaw) {
        const worker = findOrCreateWorker(targetRaw);
        if (callStatus !== "error") {
          worker.status = isTurnLive ? "running" : "completed";
        }
        const note = nonEmptyString(input.message ?? input.prompt);
        messages.push({
          id: `sw-resume-${call.id}`,
          kind: note ? "dm" : "lifecycle",
          fromId: rootId,
          fromName: rootName,
          toId: worker.sessionId,
          toName: worker.name,
          tldr: note ? previewSwarmText(note) : `${action === "retry" ? "Retried" : "Resumed"} ${worker.name}`,
          body: note ?? call.output?.trim() ?? `Resumed ${worker.name}`,
          timestampMs: call.timestampMs,
          status: callStatus === "error" ? "error" : "delivered",
        });
      }
    } else if (action === "await_members") {
      const mode = nonEmptyString(input.mode) ?? "all";
      const ids = asArray(input.session_ids)
        .filter((x): x is string => typeof x === "string" && x.trim().length > 0);
      const summaryBody =
        call.output?.trim() ||
        (ids.length > 0
          ? `Awaiting ${mode} (${ids.join(", ")})`
          : `Awaiting swarm members (${mode})`);
      messages.push({
        id: `sw-await-${call.id}`,
        kind: "lifecycle",
        fromId: rootId,
        fromName: rootName,
        toName: ids.length === 1 ? ids[0] : "@swarm",
        tldr: callStatus === "running"
          ? `Waiting for ${ids.length > 0 ? ids.length : "swarm"} worker(s)…`
          : previewSwarmText(summaryBody),
        body: summaryBody,
        timestampMs: call.timestampMs,
        status:
          callStatus === "error"
            ? "error"
            : callStatus === "running"
              ? "pending"
              : "completed",
      });
    }
  }

  for (const parsed of parsedNotices) {
    messages.push(parsed.message);
    if (parsed.senderName) {
      const worker = findOrCreateWorker(parsed.senderName);
      if (parsed.isCompletion) {
        worker.status = parsed.message.status === "error" ? "failed" : "completed";
        worker.completionReport = parsed.message.body;
      }
    }
  }

  const children = Array.from(agentsByKey.values());
  if (children.length === 0 && messages.length === 0) {
    return null;
  }

  const hasActiveChild = children.some((a) => isSwarmAgentActiveStatus(a.status));
  const coordinatorNode: SwarmAgentNode = {
    id: rootId,
    sessionId: rootId,
    name: rootName,
    kind: "coordinator",
    role: "coordinator",
    status: hasActiveChild || isTurnLive ? "running" : "completed",
    taskLabel: sawSwarmAction
      ? `Orchestrating ${children.length} agent${children.length === 1 ? "" : "s"}`
      : `Delegated ${children.length} subagent${children.length === 1 ? "" : "s"}`,
    model: rootModel,
    todoItems: [],
    todoCompleted: 0,
    todoTotal: 0,
    filesTouched: [],
    isCurrentSession: true,
  };

  return {
    rootSessionId: rootId,
    agents: [coordinatorNode, ...children],
    messages,
    planItems: [],
    hasActiveWork: hasActiveChild,
    updatedAtMs: Date.now(),
  };
}

/**
 * Normalizes a raw Rust `build_live_swarm_snapshot` payload (or `swarm_status`
 * push event) into the canonical `SwarmActivityModel`.
 */
export function normalizeRawSwarmSnapshot(
  raw: unknown,
  rootSessionId?: string | null,
): SwarmActivityModel | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;

  const rawSwarms = asArray(obj.swarms).map(asRecord);
  const rawMembers = asArray(obj.members ?? obj.agents).map(asRecord);
  const rawSubagents = asArray(obj.subagents).map(asRecord);
  const rawBoard = asArray(obj.board ?? obj.messages).map(asRecord);
  const rawPlans = asArray(obj.plans).map(asRecord);

  // Determine the swarm belonging to `rootSessionId` when specified so we never
  // bleed unrelated swarms from other workspaces/tabs into this chat.
  const topLevelSwarmId = nonEmptyString(obj.swarm_id ?? obj.swarmId);
  const topLevelSessionId = nonEmptyString(obj.session_id ?? obj.sessionId);
  let targetSwarmId = topLevelSwarmId;
  const rootBelongsToTopLevelSwarm =
    Boolean(rootSessionId) &&
    (topLevelSessionId === rootSessionId ||
      rawMembers.some(
        (m) =>
          nonEmptyString(m.session_id ?? m.sessionId ?? m.id) === rootSessionId ||
          nonEmptyString(m.report_back_to_session_id) === rootSessionId,
      ));

  if (rootSessionId) {
    const memberForRoot = rawMembers.find(
      (m) =>
        nonEmptyString(m.session_id ?? m.sessionId ?? m.id) === rootSessionId ||
        nonEmptyString(m.report_back_to_session_id) === rootSessionId,
    );
    const rootSwarmId = nonEmptyString(
      memberForRoot?.swarm_id ??
        asRecord(memberForRoot?.runtime).swarm_id,
    );
    if (rootSwarmId) {
      targetSwarmId = rootSwarmId;
    } else if (rawSwarms.length > 0) {
      const matched = rawSwarms.find((sw) => {
        if (nonEmptyString(sw.coordinator_session_id) === rootSessionId) {
          return true;
        }
        return asArray(sw.members).some((m) => {
          const rec = asRecord(m);
          return (
            nonEmptyString(rec.session_id ?? rec.id) === rootSessionId ||
            nonEmptyString(rec.report_back_to_session_id) === rootSessionId
          );
        });
      });
      if (matched) {
        targetSwarmId = nonEmptyString(matched.swarm_id ?? matched.swarmId);
      }
    }
  }

  const scopedMembers = rawMembers.filter((m) => {
    const sid = nonEmptyString(m.session_id ?? m.sessionId ?? m.id);
    const parentSid = nonEmptyString(m.report_back_to_session_id);
    const mSwarm = nonEmptyString(m.swarm_id ?? asRecord(m.runtime).swarm_id);
    const effectiveMemberSwarm =
      mSwarm ?? (rootBelongsToTopLevelSwarm ? topLevelSwarmId : undefined);
    if (rootSessionId) {
      if (sid === rootSessionId || parentSid === rootSessionId) return true;
      if (targetSwarmId && effectiveMemberSwarm === targetSwarmId) return true;
      if (!mSwarm && rootBelongsToTopLevelSwarm && rawSwarms.length === 0) {
        return true;
      }
      // If rootSessionId is set but no member belongs to this session or its swarm, exclude.
      return false;
    }
    if (targetSwarmId && mSwarm && mSwarm !== targetSwarmId) return false;
    return true;
  });

  const scopedMemberIds = new Set<string>();
  if (rootSessionId) scopedMemberIds.add(rootSessionId);
  for (const m of scopedMembers) {
    const sid = nonEmptyString(m.session_id ?? m.sessionId ?? m.id);
    if (sid) scopedMemberIds.add(sid);
  }

  const scopedSubagents = rawSubagents.filter((sub) => {
    const parentSid = nonEmptyString(
      sub.parent_session_id ?? sub.parentSessionId,
    );
    if (!rootSessionId) return true;
    return !parentSid || scopedMemberIds.has(parentSid);
  });

  if (scopedMembers.length === 0 && scopedSubagents.length === 0) {
    return null;
  }

  const nameBySession = new Map<string, string>();
  const agents: SwarmAgentNode[] = [];

  for (let idx = 0; idx < scopedMembers.length; idx++) {
    const m = scopedMembers[idx];
    const runtime = asRecord(m.runtime);
    const sessionId =
      nonEmptyString(m.session_id ?? m.sessionId ?? m.id) ?? `member_${idx + 1}`;
    const name =
      nonEmptyString(m.friendly_name ?? m.friendlyName ?? m.name ?? m.label) ??
      sessionId.slice(0, 10);
    nameBySession.set(sessionId, name);

    const roleRaw = (nonEmptyString(m.role) ?? "worker").toLowerCase();
    const isCoordinator =
      roleRaw === "coordinator" ||
      (Boolean(rootSessionId) && sessionId === rootSessionId);
    const liveStatus = parseLiveStatus(m.live_status ?? runtime.live_status);
    const rawStatus =
      (liveStatus && isSwarmAgentActiveStatus(normalizeSwarmLifecycleStatus(liveStatus.phase, "ready"))
        ? liveStatus.phase
        : undefined) ??
      m.status ??
      runtime.status ??
      "ready";
    const status = normalizeSwarmLifecycleStatus(rawStatus, "ready");
    const todoItems = parseTodoItems(m.todo_items ?? m.todoItems);
    const todoCounts = parseTodoProgressTuple(
      m.todo_progress ?? m.todoProgress,
      todoItems,
    );
    const filesTouched = asArray(m.files_touched ?? runtime.files_touched)
      .filter((f): f is string => typeof f === "string" && f.trim().length > 0)
      .slice(0, 24);
    const elapsedSecs =
      typeof m.elapsed_secs === "number"
        ? m.elapsed_secs
        : typeof runtime.elapsed_secs === "number"
          ? runtime.elapsed_secs
          : typeof liveStatus?.elapsedMs === "number"
            ? Math.round(liveStatus.elapsedMs / 1000)
            : undefined;

    agents.push({
      id: sessionId,
      sessionId,
      name,
      kind: isCoordinator ? "coordinator" : "worker",
      role: isCoordinator ? "coordinator" : roleRaw || "worker",
      swarmId: nonEmptyString(m.swarm_id ?? runtime.swarm_id) ?? targetSwarmId,
      parentSessionId: nonEmptyString(m.report_back_to_session_id),
      status,
      taskLabel: nonEmptyString(m.task_label ?? m.taskLabel),
      detail: nonEmptyString(m.detail),
      model: nonEmptyString(m.model ?? runtime.model),
      effort: nonEmptyString(m.effort ?? runtime.effort),
      workingDir: nonEmptyString(m.working_dir ?? m.workingDir),
      isHeadless:
        typeof m.is_headless === "boolean" ? m.is_headless : undefined,
      elapsedSecs,
      liveStatus,
      todoItems,
      todoCompleted: todoCounts.completed,
      todoTotal: todoCounts.total,
      filesTouched,
      outputTail: nonEmptyString(m.output_tail ?? m.outputTail),
      completionReport: nonEmptyString(
        m.latest_completion_report ?? m.latestCompletionReport,
      ),
      waitReason: nonEmptyString(m.wait_reason ?? runtime.wait_reason),
      isCurrentSession: Boolean(rootSessionId && sessionId === rootSessionId),
    });
  }

  for (let idx = 0; idx < scopedSubagents.length; idx++) {
    const sub = scopedSubagents[idx];
    const subId =
      nonEmptyString(sub.subagent_id ?? sub.subagentId ?? sub.id) ??
      `sub_${idx + 1}`;
    const rawKind = (nonEmptyString(sub.kind) ?? "subagent").toLowerCase();
    const kind: SwarmAgentKind =
      rawKind === "review"
        ? "review"
        : rawKind === "judge"
          ? "judge"
          : "subagent";
    const label = nonEmptyString(sub.label) ?? subId;
    const liveStatus = parseLiveStatus(sub.live_status ?? sub.liveStatus);
    const status = normalizeSwarmLifecycleStatus(
      sub.status ?? liveStatus?.phase,
      "running",
    );
    const elapsedSecs =
      typeof liveStatus?.elapsedMs === "number"
        ? Math.max(0, Math.round(liveStatus.elapsedMs / 1000))
        : typeof sub.started_at_ms === "number" && sub.started_at_ms > 0
          ? Math.max(0, Math.round((Date.now() - sub.started_at_ms) / 1000))
          : undefined;

    agents.push({
      id: subId,
      sessionId: subId,
      name: label,
      kind,
      role: nonEmptyString(sub.role) ?? kind,
      parentSessionId: nonEmptyString(
        sub.parent_session_id ?? sub.parentSessionId,
      ),
      status,
      taskLabel: label,
      detail: liveStatus?.statusDetail ?? liveStatus?.toolIntent,
      isHeadless: true,
      elapsedSecs,
      liveStatus,
      todoItems: [],
      todoCompleted: status === "completed" ? 1 : 0,
      todoTotal: 1,
      filesTouched: [],
    });
  }

  // Sort: coordinator first, then active workers/subagents, then terminal.
  agents.sort((a, b) => {
    if (a.kind === "coordinator" && b.kind !== "coordinator") return -1;
    if (b.kind === "coordinator" && a.kind !== "coordinator") return 1;
    const aActive = isSwarmAgentActiveStatus(a.status) ? 0 : 1;
    const bActive = isSwarmAgentActiveStatus(b.status) ? 0 : 1;
    if (aActive !== bActive) return aActive - bActive;
    return a.name.localeCompare(b.name);
  });

  // Normalize board events with structured `to_session`/`to_name`/`channel`/`tldr`
  const messages: SwarmDialogueMessage[] = [];
  for (let idx = 0; idx < rawBoard.length; idx++) {
    const b = rawBoard[idx];
    const evSwarmId = nonEmptyString(b.swarm_id ?? b.swarmId);
    if (targetSwarmId && evSwarmId && evSwarmId !== targetSwarmId) continue;

    const evObj = asRecord(b.event);
    const evType = String(evObj.type ?? "").toLowerCase();
    const fromId =
      nonEmptyString(b.session_id ?? b.from_session ?? b.from) ?? "coordinator";
    const fromName =
      nonEmptyString(b.session_name ?? b.from_name ?? b.from) ??
      nameBySession.get(fromId) ??
      fromId.slice(0, 10);
    const seq =
      typeof b.seq === "number"
        ? b.seq
        : typeof b.id === "number"
          ? b.id
          : undefined;
    const timestampMs =
      typeof b.timestamp_ms === "number"
        ? b.timestamp_ms
        : typeof b.timestampMs === "number"
          ? b.timestampMs
          : undefined;

    if (evType === "notification") {
      const notifType = String(evObj.notification_type ?? "").toLowerCase();
      if (
        notifType === "channel_subscribe" ||
        notifType === "channel_unsubscribe" ||
        notifType === "swarm_label"
      ) {
        continue;
      }
      const rawMsg = nonEmptyString(evObj.message ?? evObj.text) ?? "";
      if (!rawMsg) continue;
      const { tldr: unwrapped, body } = unwrapSwarmTldrContent(rawMsg);
      const tldr = nonEmptyString(evObj.tldr) ?? unwrapped;
      const channel =
        nonEmptyString(evObj.channel) ??
        (notifType.startsWith("#") ? notifType.slice(1) : undefined);
      const toId = nonEmptyString(evObj.to_session ?? b.to);
      const toName =
        nonEmptyString(evObj.to_name) ??
        (toId ? nameBySession.get(toId) ?? toId.slice(0, 10) : undefined) ??
        (channel ? `#${channel}` : notifType === "broadcast" ? "@all" : "Main Agent");
      const kind: SwarmDialogueKind =
        notifType === "completion"
          ? "report"
          : notifType === "dm" || notifType === "cross_swarm_dm"
            ? "dm"
            : notifType === "channel" || Boolean(channel)
              ? "channel"
              : notifType === "broadcast"
                ? "broadcast"
                : "lifecycle";

      messages.push({
        id: seq !== undefined ? `board-${seq}` : `board-${idx}`,
        seq,
        kind,
        fromId,
        fromName,
        toId,
        toName,
        channel,
        tldr: tldr ?? previewSwarmText(body),
        body,
        timestampMs,
        status: kind === "report" ? "completed" : "delivered",
      });
    } else if (evType === "status_change") {
      const oldStatus = nonEmptyString(evObj.old_status);
      const newStatus = nonEmptyString(evObj.new_status) ?? "updated";
      if (newStatus === "completed" || newStatus === "failed" || newStatus === "crashed") {
        messages.push({
          id: seq !== undefined ? `board-${seq}` : `board-${idx}`,
          seq,
          kind: newStatus === "completed" ? "report" : "lifecycle",
          fromId,
          fromName,
          toName: "Main Agent",
          tldr: oldStatus
            ? `${fromName}: ${oldStatus} -> ${newStatus}`
            : `${fromName} ${newStatus}`,
          body: oldStatus
            ? `Status changed: ${oldStatus} -> ${newStatus}`
            : `Status: ${newStatus}`,
          timestampMs,
          status:
            newStatus === "failed" || newStatus === "crashed"
              ? "error"
              : "completed",
        });
      }
    } else if (typeof b.text === "string" && b.text.trim()) {
      const { tldr: unwrapped, body } = unwrapSwarmTldrContent(b.text);
      const rawKind = String(b.kind ?? "lifecycle").toLowerCase();
      const kind: SwarmDialogueKind =
        rawKind === "dm"
          ? "dm"
          : rawKind === "broadcast"
            ? "broadcast"
            : rawKind === "channel"
              ? "channel"
              : rawKind === "completion" || rawKind === "report"
                ? "report"
                : "lifecycle";
      messages.push({
        id: seq !== undefined ? `board-${seq}` : `board-${idx}`,
        seq,
        kind,
        fromId,
        fromName,
        toName: nonEmptyString(b.to) ?? (kind === "broadcast" ? "@all" : "Main Agent"),
        channel: nonEmptyString(b.channel),
        tldr: nonEmptyString(b.tldr) ?? unwrapped ?? previewSwarmText(body),
        body,
        timestampMs,
        status: "delivered",
      });
    }
  }

  // Extract plan items for the matched swarm. Never fall back to another
  // swarm's plan when `targetSwarmId` is known.
  const matchedPlan = targetSwarmId
    ? rawPlans.find((p) => nonEmptyString(p.swarm_id) === targetSwarmId)
    : rawPlans[0];
  const planVersion =
    typeof matchedPlan?.version === "number" ? matchedPlan.version : undefined;
  const planItems: SwarmPlanItemSummary[] = asArray(matchedPlan?.items)
    .map((item, idx): SwarmPlanItemSummary | null => {
      const rec = asRecord(item);
      const title = nonEmptyString(rec.title ?? rec.content ?? rec.description);
      if (!title) return null;
      return {
        id: nonEmptyString(rec.id) ?? `plan_${idx + 1}`,
        title,
        status: nonEmptyString(rec.status) ?? "pending",
        owner: nonEmptyString(rec.owner ?? rec.assigned_to),
        detail: nonEmptyString(rec.detail ?? rec.scope),
      };
    })
    .filter((x): x is SwarmPlanItemSummary => x !== null);

  const nonCoordinatorActive = agents.some(
    (a) => a.kind !== "coordinator" && isSwarmAgentActiveStatus(a.status),
  );

  const matchedSwarm = targetSwarmId
    ? rawSwarms.find((s) => nonEmptyString(s.swarm_id) === targetSwarmId)
    : rawSwarms[0];

  return {
    swarmId: targetSwarmId,
    label: nonEmptyString(matchedSwarm?.label ?? obj.label) ?? targetSwarmId,
    rootSessionId: rootSessionId ?? undefined,
    planVersion,
    agents,
    messages,
    planItems,
    hasActiveWork: nonCoordinatorActive,
    updatedAtMs: Date.now(),
  };
}

/**
 * Converts a live `ApiEvent` (`ev: "swarm_message"`) into a canonical
 * `SwarmDialogueMessage`.
 */
export function normalizeLiveSwarmPushMessage(
  msg: SwarmLivePushMessage,
  rootName: string = "Main Agent",
): SwarmDialogueMessage {
  const { tldr: unwrapped, body } = unwrapSwarmTldrContent(msg.message);
  const rawKind = msg.kind.trim().toLowerCase();
  const kind: SwarmDialogueKind =
    rawKind === "completion"
      ? "report"
      : rawKind === "dm" || rawKind === "cross_swarm_dm"
        ? "dm"
        : rawKind === "channel"
          ? "channel"
          : rawKind === "broadcast"
            ? "broadcast"
            : "lifecycle";
  const fromName =
    nonEmptyString(msg.from_name) ??
    (msg.from_session ? msg.from_session.slice(0, 10) : "Worker");
  const toName =
    nonEmptyString(msg.to_name) ??
    (msg.channel
      ? `#${msg.channel}`
      : kind === "broadcast"
        ? "@all"
        : rootName);

  return {
    id:
      typeof msg.seq === "number"
        ? `push-${msg.seq}`
        : `push-${msg.from_session}-${msg.timestamp_ms}-${previewSwarmText(body, 24)}`,
    seq: msg.seq,
    kind,
    fromId: msg.from_session || `name:${fromName.toLowerCase()}`,
    fromName,
    toId: msg.to_session,
    toName,
    channel: msg.channel,
    tldr: nonEmptyString(msg.tldr) ?? unwrapped ?? previewSwarmText(body),
    body,
    timestampMs: msg.timestamp_ms,
    status: kind === "report" ? "completed" : "delivered",
  };
}

/**
 * Deterministically merges turn-local extracted orchestration with live daemon
 * telemetry and live pushed inter-agent messages, deduplicating workers by
 * sessionId or normalized name and preserving turn-local prompts/subagent outputs.
 */
export function mergeSwarmActivityModels(
  turnModel: SwarmActivityModel | null | undefined,
  liveSnapshot: SwarmActivityModel | null | undefined,
  livePushMessages: readonly SwarmDialogueMessage[] = [],
): SwarmActivityModel | null {
  if (!turnModel && !liveSnapshot && livePushMessages.length === 0) {
    return null;
  }

  const isPlaceholderSessionId = (sid: string): boolean =>
    sid.startsWith("spawn:") ||
    sid.startsWith("worker:") ||
    sid.startsWith("member_") ||
    sid.startsWith("sub:") ||
    sid.startsWith("call_") ||
    sid.startsWith("toolu_");

  const mergedAgents: SwarmAgentNode[] = [];
  const findMergedAgent = (candidate: SwarmAgentNode): SwarmAgentNode | undefined => {
    const cSid = candidate.sessionId.toLowerCase();
    const cName = candidate.name.trim().toLowerCase();
    const cIsPlaceholder = isPlaceholderSessionId(cSid);
    return mergedAgents.find((existing) => {
      if (existing.kind === "coordinator" && candidate.kind === "coordinator") {
        return true;
      }
      const eSid = existing.sessionId.toLowerCase();
      if (eSid === cSid) return true;
      // Never collapse two distinct real daemon sessionIds into one node just
      // because they share a friendly name or task label.
      const eIsPlaceholder = isPlaceholderSessionId(eSid);
      if (!cIsPlaceholder && !eIsPlaceholder) {
        return false;
      }
      if (
        existing.kind === candidate.kind &&
        existing.name.trim().toLowerCase() === cName
      ) {
        return true;
      }
      if (
        existing.kind === candidate.kind &&
        existing.taskLabel &&
        candidate.taskLabel &&
        existing.taskLabel.trim().toLowerCase() ===
          candidate.taskLabel.trim().toLowerCase()
      ) {
        return true;
      }
      return false;
    });
  };

  for (const agent of turnModel?.agents ?? []) {
    mergedAgents.push({
      ...agent,
      todoItems: [...agent.todoItems],
      filesTouched: [...agent.filesTouched],
    });
  }

  for (const liveAgent of liveSnapshot?.agents ?? []) {
    const existing = findMergedAgent(liveAgent);
    if (existing) {
      // Live daemon telemetry is authoritative for runtime status, live phase,
      // todos, files touched, and output tail, while preserving turn-local prompt.
      existing.id = liveAgent.id;
      existing.sessionId = liveAgent.sessionId;
      existing.swarmId = liveAgent.swarmId ?? existing.swarmId;
      existing.parentSessionId =
        liveAgent.parentSessionId ?? existing.parentSessionId;
      existing.status = liveAgent.status;
      existing.liveStatus = liveAgent.liveStatus ?? existing.liveStatus;
      existing.model = liveAgent.model ?? existing.model;
      existing.effort = liveAgent.effort ?? existing.effort;
      existing.workingDir = liveAgent.workingDir ?? existing.workingDir;
      existing.elapsedSecs = liveAgent.elapsedSecs ?? existing.elapsedSecs;
      existing.detail = liveAgent.detail ?? existing.detail;
      existing.waitReason = liveAgent.waitReason ?? existing.waitReason;
      existing.outputTail = liveAgent.outputTail ?? existing.outputTail;
      existing.completionReport =
        liveAgent.completionReport ?? existing.completionReport;
      if (liveAgent.todoItems.length > 0 || liveAgent.todoTotal > 0) {
        existing.todoItems = [...liveAgent.todoItems];
        existing.todoCompleted = liveAgent.todoCompleted;
        existing.todoTotal = liveAgent.todoTotal;
      }
      if (liveAgent.filesTouched.length > 0) {
        existing.filesTouched = Array.from(
          new Set([...existing.filesTouched, ...liveAgent.filesTouched]),
        );
      }
    } else {
      mergedAgents.push({
        ...liveAgent,
        todoItems: [...liveAgent.todoItems],
        filesTouched: [...liveAgent.filesTouched],
      });
    }
  }

  // Deduplicate dialogue messages across turn calls, board snapshots, and push frames.
  // Use full normalized body (not a 64-char prefix) so distinct messages sharing
  // a common opening are preserved, and preserve distinct board `seq` numbers.
  const dedupedMessages: SwarmDialogueMessage[] = [];
  const seenSeqs = new Set<number>();
  const seenUnsequencedContent = new Set<string>();
  const seenSequencedContent = new Map<string, number>();
  const addMessage = (m: SwarmDialogueMessage) => {
    const normalizedBody = m.body.replace(/\s+/g, " ").trim().toLowerCase();
    const contentKey = `${m.kind}|${m.fromName.toLowerCase()}|${m.toName.toLowerCase()}|${(m.channel ?? "").toLowerCase()}|${normalizedBody}`;
    if (typeof m.seq === "number") {
      if (seenSeqs.has(m.seq)) {
        return;
      }
      // If an unsequenced turn-local copy already arrived with identical full
      // content, skip duplicating it while recording this seq.
      if (seenUnsequencedContent.has(contentKey)) {
        seenSeqs.add(m.seq);
        seenSequencedContent.set(contentKey, m.seq);
        return;
      }
      seenSeqs.add(m.seq);
      seenSequencedContent.set(contentKey, m.seq);
      dedupedMessages.push(m);
      return;
    }
    if (seenUnsequencedContent.has(contentKey) || seenSequencedContent.has(contentKey)) {
      return;
    }
    seenUnsequencedContent.add(contentKey);
    dedupedMessages.push(m);
  };

  for (const m of turnModel?.messages ?? []) addMessage(m);
  for (const m of liveSnapshot?.messages ?? []) addMessage(m);
  for (const m of livePushMessages) addMessage(m);

  // Ensure coordinator sits first
  mergedAgents.sort((a, b) => {
    if (a.kind === "coordinator" && b.kind !== "coordinator") return -1;
    if (b.kind === "coordinator" && a.kind !== "coordinator") return 1;
    return 0;
  });

  const nonCoord = mergedAgents.filter((a) => a.kind !== "coordinator");
  const hasActiveWork = nonCoord.some((a) => isSwarmAgentActiveStatus(a.status));

  return {
    swarmId: liveSnapshot?.swarmId ?? turnModel?.swarmId,
    label: liveSnapshot?.label ?? turnModel?.label,
    rootSessionId: turnModel?.rootSessionId ?? liveSnapshot?.rootSessionId,
    planVersion: liveSnapshot?.planVersion ?? turnModel?.planVersion,
    agents: mergedAgents,
    messages: dedupedMessages,
    planItems:
      (liveSnapshot?.planItems.length ?? 0) > 0
        ? liveSnapshot!.planItems
        : (turnModel?.planItems ?? []),
    hasActiveWork,
    updatedAtMs: Math.max(
      turnModel?.updatedAtMs ?? 0,
      liveSnapshot?.updatedAtMs ?? 0,
      Date.now(),
    ),
  };
}

export function summarizeSwarmActivity(
  model: SwarmActivityModel | null | undefined,
): SwarmActivitySummary {
  if (!model) {
    return {
      totalAgents: 0,
      workerCount: 0,
      subagentCount: 0,
      runningCount: 0,
      completedCount: 0,
      blockedCount: 0,
      failedCount: 0,
      stoppedCount: 0,
      messageCount: 0,
      todoCompleted: 0,
      todoTotal: 0,
      overallPercent: null,
      hasActiveWork: false,
      allCompleted: false,
      hasErrors: false,
      elapsedSecs: 0,
      headline: "Agent activity",
    };
  }

  const children = model.agents.filter((a) => a.kind !== "coordinator");
  const pool = children.length > 0 ? children : model.agents;

  const workerCount = children.filter((a) => a.kind === "worker").length;
  const subagentCount = children.filter((a) => a.kind !== "worker").length;
  const runningCount = pool.filter(
    (a) =>
      a.status === "running" ||
      a.status === "streaming" ||
      a.status === "thinking" ||
      a.status === "spawned" ||
      a.status === "waiting",
  ).length;
  const blockedCount = pool.filter((a) => a.status === "blocked").length;
  const completedCount = pool.filter(
    (a) =>
      a.status === "completed" ||
      (a.status === "ready" && Boolean(a.completionReport?.trim())),
  ).length;
  const failedCount = pool.filter(
    (a) => a.status === "failed" || a.status === "crashed",
  ).length;
  const stoppedCount = pool.filter((a) => a.status === "stopped").length;

  let todoCompleted = 0;
  let todoTotal = 0;
  let maxElapsed = 0;
  for (const agent of pool) {
    if (agent.todoTotal > 0) {
      todoTotal += agent.todoTotal;
      todoCompleted += Math.min(agent.todoTotal, agent.todoCompleted);
    }
    if (typeof agent.elapsedSecs === "number" && agent.elapsedSecs > maxElapsed) {
      maxElapsed = agent.elapsedSecs;
    }
  }

  const overallPercent =
    todoTotal > 0
      ? Math.max(0, Math.min(100, Math.round((todoCompleted / todoTotal) * 100)))
      : pool.length > 0
        ? Math.max(
            0,
            Math.min(100, Math.round((completedCount / pool.length) * 100)),
          )
        : null;

  const hasActiveWork = runningCount > 0 || blockedCount > 0;
  const hasErrors = failedCount > 0;
  const allCompleted =
    pool.length > 0 && !hasActiveWork && !hasErrors && completedCount > 0;

  let headline = "Agent Swarm";
  if (workerCount === 0 && subagentCount === 1) {
    headline = `Subagent · ${children[0].name}`;
  } else if (workerCount === 0 && subagentCount > 1) {
    headline = `Subagents · ${subagentCount} runs`;
  } else if (workerCount > 0 && subagentCount > 0) {
    headline = `Swarm · ${workerCount + subagentCount} agents`;
  } else if (workerCount > 0) {
    headline = `Swarm · ${workerCount} worker${workerCount === 1 ? "" : "s"}`;
  }

  return {
    totalAgents: pool.length,
    workerCount,
    subagentCount,
    runningCount,
    completedCount,
    blockedCount,
    failedCount,
    stoppedCount,
    messageCount: model.messages.length,
    todoCompleted,
    todoTotal,
    overallPercent,
    hasActiveWork,
    allCompleted,
    hasErrors,
    elapsedSecs: maxElapsed,
    headline,
  };
}
