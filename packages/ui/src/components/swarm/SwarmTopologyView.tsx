import {
  formatSwarmElapsed,
  formatSwarmLivePhase,
  isSwarmAgentActiveStatus,
  previewSwarmText,
  type SwarmAgentLifecycleStatus,
  type SwarmAgentNode,
  type SwarmDialogueMessage,
} from "@rayu-dev/rayucode-session-core/client";
import {
  AlertTriangleIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  CheckCircleIcon,
  CoordinatorNodeIcon,
  ErrorCircleIcon,
  FileCodeIcon,
  PendingCircleIcon,
  SpinnerRingIcon,
  StoppedCircleIcon,
} from "./SwarmIcons.js";

export interface SwarmTopologyViewProps {
  agents: readonly SwarmAgentNode[];
  messages: readonly SwarmDialogueMessage[];
  selectedAgentId: string | null;
  onSelectAgent: (agentId: string) => void;
}

export function AgentStatusGlyph({
  status,
  className = "size-3.5 shrink-0",
}: {
  status: SwarmAgentLifecycleStatus;
  className?: string;
}) {
  if (
    status === "running" ||
    status === "streaming" ||
    status === "thinking" ||
    status === "spawned"
  ) {
    return (
      <SpinnerRingIcon
        className={`${className} animate-spin text-brand-text`}
      />
    );
  }
  if (status === "completed") {
    return <CheckCircleIcon className={`${className} text-brand-text`} />;
  }
  if (status === "blocked" || status === "waiting") {
    return <AlertTriangleIcon className={`${className} text-warn`} />;
  }
  if (status === "failed" || status === "crashed") {
    return <ErrorCircleIcon className={`${className} text-danger`} />;
  }
  if (status === "stopped") {
    return <StoppedCircleIcon className={`${className} text-muted-ink`} />;
  }
  return <PendingCircleIcon className={`${className} text-faint`} />;
}

export function statusBadgeTone(status: SwarmAgentLifecycleStatus): string {
  if (
    status === "running" ||
    status === "streaming" ||
    status === "thinking" ||
    status === "spawned"
  ) {
    return "border-brand/25 bg-brand-softer text-brand-text";
  }
  if (status === "completed") {
    return "border-brand/20 bg-brand-softer text-brand-text";
  }
  if (status === "blocked" || status === "waiting") {
    return "border-warn/25 bg-warn-soft text-warn";
  }
  if (status === "failed" || status === "crashed") {
    return "border-danger/25 bg-danger-soft text-danger";
  }
  return "border-hairline bg-inset text-muted-ink";
}

function statusDisplayLabel(status: SwarmAgentLifecycleStatus): string {
  switch (status) {
    case "running":
      return "running";
    case "streaming":
      return "streaming";
    case "thinking":
      return "thinking";
    case "spawned":
      return "starting";
    case "waiting":
      return "waiting";
    case "blocked":
      return "blocked";
    case "completed":
      return "done";
    case "failed":
      return "failed";
    case "crashed":
      return "crashed";
    case "stopped":
      return "stopped";
    default:
      return "ready";
  }
}

function kindDisplayLabel(kind: SwarmAgentNode["kind"]): string {
  switch (kind) {
    case "coordinator":
      return "Root";
    case "subagent":
      return "Subagent";
    case "review":
      return "Review";
    case "judge":
      return "Judge";
    default:
      return "Worker";
  }
}

function shortModelLabel(model: string | undefined): string | null {
  if (!model) return null;
  const trimmed = model.trim();
  if (!trimmed || trimmed.toLowerCase() === "inherited") return null;
  const parts = trimmed.split(/[:/]/);
  return parts[parts.length - 1] || trimmed;
}

function latestExchangeForAgent(
  agent: SwarmAgentNode,
  messages: readonly SwarmDialogueMessage[],
): { direction: "in" | "out"; preview: string } | null {
  const nameLower = agent.name.trim().toLowerCase();
  const sidLower = agent.sessionId.toLowerCase();
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    const fromMatches =
      m.fromId.toLowerCase() === sidLower ||
      m.fromName.trim().toLowerCase() === nameLower;
    const toMatches =
      m.toId?.toLowerCase() === sidLower ||
      m.toName.trim().toLowerCase() === nameLower;
    if (fromMatches) {
      return {
        direction: "in",
        preview: m.tldr || previewSwarmText(m.body, 72),
      };
    }
    if (toMatches) {
      return {
        direction: "out",
        preview: m.tldr || previewSwarmText(m.body, 72),
      };
    }
  }
  return null;
}

export function SwarmTopologyView({
  agents,
  messages,
  selectedAgentId,
  onSelectAgent,
}: SwarmTopologyViewProps) {
  const coordinator = agents.find((a) => a.kind === "coordinator");
  const children = agents.filter((a) => a.kind !== "coordinator");

  if (agents.length === 0) {
    return (
      <div className="px-3 py-4 text-center text-xs text-muted-ink">
        No active subagents or swarm workers recorded yet.
      </div>
    );
  }

  const activeChildrenCount = children.filter((a) =>
    isSwarmAgentActiveStatus(a.status),
  ).length;
  const completedChildrenCount = children.filter(
    (a) => a.status === "completed",
  ).length;

  return (
    <div
      data-slot="swarm-topology-view"
      className="flex flex-col gap-2.5 p-2.5"
    >
      {/* Root / Main Agent Coordinator Node (Depth 0) */}
      {coordinator && (
        <div
          data-slot="swarm-root-node"
          className="rounded-lg border border-hairline bg-raised px-2.5 py-2"
        >
          <div className="flex min-w-0 items-center justify-between gap-2">
            <div className="flex min-w-0 items-center gap-1.5">
              <CoordinatorNodeIcon className="size-3.5 shrink-0 text-brand-text" />
              <span className="truncate text-xs font-semibold text-ink">
                {coordinator.name}
              </span>
              <span className="shrink-0 rounded bg-inset px-1.5 py-0.5 font-mono text-[10px] text-muted-ink">
                Root · depth 0
              </span>
              {shortModelLabel(coordinator.model) && (
                <span className="hidden shrink-0 truncate font-mono text-[10px] text-faint @min-[420px]/swarm:inline">
                  {shortModelLabel(coordinator.model)}
                </span>
              )}
            </div>
            <span className="shrink-0 font-mono text-[10px] tabular-nums text-muted-ink">
              {activeChildrenCount > 0
                ? `${activeChildrenCount} active · ${completedChildrenCount} done`
                : children.length > 0
                  ? `${completedChildrenCount}/${children.length} complete`
                  : "coordinating"}
            </span>
          </div>
          {coordinator.taskLabel && (
            <div className="mt-1 truncate text-[11px] text-muted-ink">
              {coordinator.taskLabel}
            </div>
          )}
        </div>
      )}

      {/* Fan-out Connector Rail + Parallel Worker / Subagent Cards */}
      {children.length > 0 && (
        <div className="relative pl-3">
          {/* Hairline spine connecting Root -> depth 1 fan-out */}
          <div
            aria-hidden="true"
            className="pointer-events-none absolute top-0 bottom-3 left-1.5 w-px bg-hairline-strong"
          />

          <div className="grid grid-cols-1 gap-2 @min-[480px]/swarm:grid-cols-2">
            {children.map((agent) => {
              const isSelected = selectedAgentId === agent.id;
              const isActive = isSwarmAgentActiveStatus(agent.status);
              const phaseText = formatSwarmLivePhase(agent);
              const model = shortModelLabel(agent.model);
              const elapsed = formatSwarmElapsed(agent.elapsedSecs);
              const exchange = latestExchangeForAgent(agent, messages);
              const lanePct =
                agent.todoTotal > 0
                  ? Math.round((agent.todoCompleted / agent.todoTotal) * 100)
                  : agent.status === "completed"
                    ? 100
                    : null;
              const activeTodo = agent.todoItems.find(
                (t) => t.status === "in_progress",
              );
              const recentIntents = activeTodo?.toolIntents?.slice(-2) ?? [];

              return (
                <div key={agent.id} className="relative min-w-0">
                  {/* Horizontal connector branch tick */}
                  <span
                    aria-hidden="true"
                    className="pointer-events-none absolute top-4 -left-1.5 h-px w-1.5 bg-hairline-strong"
                  />

                  <button
                    type="button"
                    data-testid={`swarm-agent-card-${agent.id}`}
                    data-agent-status={agent.status}
                    aria-pressed={isSelected}
                    onClick={() => onSelectAgent(agent.id)}
                    className={[
                      "group flex w-full min-w-0 cursor-pointer flex-col gap-1.5 rounded-lg border px-2.5 py-2 text-left transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                      isSelected
                        ? "border-brand/50 bg-active"
                        : isActive
                          ? "border-brand/25 bg-pane hover:bg-hover"
                          : "border-hairline bg-pane hover:bg-hover",
                    ].join(" ")}
                  >
                    {/* Top Row: Status + Name + Kind + Elapsed */}
                    <div className="flex min-w-0 items-center justify-between gap-1.5">
                      <div className="flex min-w-0 items-center gap-1.5">
                        <AgentStatusGlyph status={agent.status} />
                        <span className="truncate text-xs font-medium text-ink">
                          {agent.name}
                        </span>
                        <span className="shrink-0 rounded bg-inset px-1.5 py-0.5 font-mono text-[10px] text-muted-ink">
                          {kindDisplayLabel(agent.kind)}
                        </span>
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5">
                        <span
                          className={[
                            "rounded border px-1.5 py-0.5 font-mono text-[10px] leading-none",
                            statusBadgeTone(agent.status),
                          ].join(" ")}
                        >
                          {statusDisplayLabel(agent.status)}
                        </span>
                        {elapsed && (
                          <span className="font-mono text-[10px] tabular-nums text-faint">
                            {elapsed}
                          </span>
                        )}
                      </div>
                    </div>

                    {/* Live Working Progress Line */}
                    <div className="flex min-w-0 items-center gap-1.5 text-[11px] leading-snug text-body">
                      {isActive && (
                        <span
                          aria-hidden="true"
                          className="size-1.5 shrink-0 animate-pulse rounded-full bg-brand"
                        />
                      )}
                      <span className="truncate">{phaseText}</span>
                    </div>

                    {/* Todo Lane Mini Progress + Active Tool Intents */}
                    {agent.todoTotal > 0 && lanePct !== null && (
                      <div className="flex items-center gap-2">
                        <div className="h-1 flex-1 overflow-hidden rounded-full bg-active">
                          <div
                            className="rayu-effort-bar h-full rounded-full transition-[width] duration-300"
                            style={{ width: `${lanePct}%` }}
                          />
                        </div>
                        <span className="shrink-0 font-mono text-[10px] tabular-nums text-muted-ink">
                          {agent.todoCompleted}/{agent.todoTotal}
                        </span>
                      </div>
                    )}

                    {recentIntents.length > 0 && (
                      <div className="flex flex-wrap items-center gap-1">
                        {recentIntents.map((ti, idx) => (
                          <span
                            key={`${ti.toolName}-${idx}`}
                            className="inline-flex max-w-full items-center gap-1 truncate rounded bg-inset px-1.5 py-0.5 font-mono text-[10px] text-muted-ink"
                          >
                            <span className="text-code-fn">{ti.toolName}</span>
                            <span className="truncate text-faint">
                              {previewSwarmText(ti.intent, 28)}
                            </span>
                          </span>
                        ))}
                      </div>
                    )}

                    {/* Latest Main <-> Agent Exchange Line */}
                    {exchange && (
                      <div className="flex min-w-0 items-center gap-1 border-t border-hairline-soft pt-1 text-[11px] text-muted-ink">
                        {exchange.direction === "out" ? (
                          <ArrowRightIcon className="size-3 shrink-0 text-info" />
                        ) : (
                          <ArrowLeftIcon className="size-3 shrink-0 text-brand-text" />
                        )}
                        <span className="truncate">{exchange.preview}</span>
                      </div>
                    )}

                    {/* Quiet Footer Metadata */}
                    {(model || agent.filesTouched.length > 0) && (
                      <div className="flex items-center justify-between gap-2 font-mono text-[10px] text-faint">
                        <span className="truncate">{model ?? ""}</span>
                        {agent.filesTouched.length > 0 && (
                          <span className="inline-flex shrink-0 items-center gap-1">
                            <FileCodeIcon className="size-2.5" />
                            {agent.filesTouched.length}{" "}
                            {agent.filesTouched.length === 1 ? "file" : "files"}
                          </span>
                        )}
                      </div>
                    )}
                  </button>
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
