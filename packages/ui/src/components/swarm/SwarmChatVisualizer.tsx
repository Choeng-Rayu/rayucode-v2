import { useEffect, useMemo, useRef, useState } from "react";
import {
  formatSwarmElapsed,
  formatSwarmLivePhase,
  isSwarmAgentActiveStatus,
  summarizeSwarmActivity,
  type SwarmActivityModel,
  type SwarmAgentNode,
} from "@rayu-dev/rayucode-session-core/client";
import {
  AlertTriangleIcon,
  CheckCircleIcon,
  ChevronIcon,
  CloseIcon,
  ErrorCircleIcon,
  ExternalLinkIcon,
  FileCodeIcon,
  PendingCircleIcon,
  SpinnerRingIcon,
  SubagentSparkIcon,
  SwarmNetworkIcon,
} from "./SwarmIcons.js";
import { SwarmAgentInspector } from "./SwarmAgentInspector.js";
import { SwarmDialogueFeed } from "./SwarmDialogueFeed.js";
import { SwarmTopologyView } from "./SwarmTopologyView.js";

export type SwarmVisualizerTab = "flow" | "messages" | "progress";

export interface SwarmVisualizerCallbacks {
  canControlLifecycle?: boolean;
  isMutating?: boolean;
  onStopAgent?: (agent: SwarmAgentNode) => void | Promise<void>;
  onResumeAgent?: (agent: SwarmAgentNode) => void | Promise<void>;
  onOpenFile?: (filePath: string) => void;
  onOpenSwarmView?: () => void;
}

export interface SwarmInlineActivityCardProps extends SwarmVisualizerCallbacks {
  sessionId?: string | null;
  model: SwarmActivityModel | null | undefined;
  isTurnLive?: boolean;
  defaultExpanded?: boolean;
  className?: string;
}

export interface SwarmLiveDockProps extends SwarmVisualizerCallbacks {
  sessionId?: string | null;
  model: SwarmActivityModel | null | undefined;
  defaultExpanded?: boolean;
  className?: string;
}

function SwarmProgressOverview({
  model,
  onOpenFile,
}: {
  model: SwarmActivityModel;
  onOpenFile?: (filePath: string) => void;
}) {
  const children = model.agents.filter((a) => a.kind !== "coordinator");
  const allFiles = useMemo(() => {
    const set = new Set<string>();
    for (const agent of children) {
      for (const file of agent.filesTouched) {
        set.add(file);
      }
    }
    return Array.from(set);
  }, [children]);

  return (
    <div data-slot="swarm-progress-overview" className="flex flex-col gap-3 p-2.5">
      {/* Shared Plan Scopes (when VersionedPlan exists) */}
      {model.planItems.length > 0 && (
        <div>
          <div className="mb-1.5 flex items-center justify-between font-mono text-[10px] text-faint">
            <span className="uppercase tracking-wider">
              Shared Plan {model.planVersion ? `v${model.planVersion}` : ""}
            </span>
            <span className="tabular-nums">{model.planItems.length} scopes</span>
          </div>
          <ol className="space-y-1">
            {model.planItems.map((item) => {
              const lower = item.status.toLowerCase();
              const isDone = lower === "completed" || lower === "done";
              const isRun = lower === "running" || lower === "in_progress" || lower === "active";
              return (
                <li
                  key={item.id}
                  className="flex items-start justify-between gap-2 rounded-md border border-hairline-soft bg-raised px-2 py-1.5 text-xs"
                >
                  <div className="flex min-w-0 items-start gap-1.5">
                    {isDone ? (
                      <CheckCircleIcon className="mt-0.5 size-3.5 shrink-0 text-brand-text" />
                    ) : isRun ? (
                      <SpinnerRingIcon className="mt-0.5 size-3.5 shrink-0 animate-spin text-brand-text" />
                    ) : (
                      <PendingCircleIcon className="mt-0.5 size-3.5 shrink-0 text-faint" />
                    )}
                    <span
                      className={
                        isDone ? "text-muted-ink line-through" : "text-body"
                      }
                    >
                      {item.title}
                    </span>
                  </div>
                  {item.owner && (
                    <span className="shrink-0 font-mono text-[10px] text-muted-ink">
                      {item.owner}
                    </span>
                  )}
                </li>
              );
            })}
          </ol>
        </div>
      )}

      {/* Per-Agent Progress Lanes */}
      {children.length > 0 && (
        <div className="space-y-2">
          {children.map((agent) => (
            <div
              key={agent.id}
              className="rounded-lg border border-hairline-soft bg-raised px-2.5 py-2"
            >
              <div className="flex items-center justify-between gap-2">
                <span className="truncate text-xs font-medium text-ink">
                  {agent.name}
                </span>
                <span className="shrink-0 font-mono text-[10px] tabular-nums text-muted-ink">
                  {agent.todoTotal > 0
                    ? `${agent.todoCompleted}/${agent.todoTotal} tasks`
                    : agent.status}
                </span>
              </div>
              {agent.todoItems.length > 0 ? (
                <ol className="mt-1.5 space-y-1">
                  {agent.todoItems.map((todo, idx) => (
                    <li
                      key={todo.id ?? `${idx}-${todo.content}`}
                      className="flex items-start gap-1.5 text-[11px]"
                    >
                      {todo.status === "completed" ? (
                        <CheckCircleIcon className="mt-0.5 size-3 shrink-0 text-brand-text" />
                      ) : todo.status === "in_progress" ? (
                        <SpinnerRingIcon className="mt-0.5 size-3 shrink-0 animate-spin text-brand-text" />
                      ) : (
                        <PendingCircleIcon className="mt-0.5 size-3 shrink-0 text-faint" />
                      )}
                      <span
                        className={
                          todo.status === "completed"
                            ? "text-muted-ink line-through"
                            : "text-body"
                        }
                      >
                        {todo.content}
                      </span>
                    </li>
                  ))}
                </ol>
              ) : (
                <div className="mt-1 text-[11px] text-muted-ink">
                  {formatSwarmLivePhase(agent)}
                </div>
              )}
            </div>
          ))}
        </div>
      )}

      {/* Aggregated Touched Files */}
      {allFiles.length > 0 && (
        <div>
          <div className="mb-1 font-mono text-[10px] uppercase tracking-wider text-faint">
            Files Touched ({allFiles.length})
          </div>
          <div className="flex flex-wrap gap-1">
            {allFiles.map((file) =>
              onOpenFile ? (
                <button
                  key={file}
                  type="button"
                  onClick={() => onOpenFile(file)}
                  className="inline-flex max-w-full cursor-pointer items-center gap-1 rounded border border-hairline bg-inset px-1.5 py-0.5 font-mono text-[10px] text-code-fn transition-colors hover:border-hairline-strong hover:text-ink"
                >
                  <FileCodeIcon className="size-2.5 shrink-0" />
                  <span className="truncate">{file}</span>
                </button>
              ) : (
                <span
                  key={file}
                  className="inline-flex max-w-full items-center gap-1 rounded border border-hairline bg-inset px-1.5 py-0.5 font-mono text-[10px] text-muted-ink"
                >
                  <FileCodeIcon className="size-2.5 shrink-0" />
                  <span className="truncate">{file}</span>
                </span>
              ),
            )}
          </div>
        </div>
      )}
    </div>
  );
}

function SwarmBodyTabs({
  model,
  canControlLifecycle,
  isMutating,
  onStopAgent,
  onResumeAgent,
  onOpenFile,
  onOpenSwarmView,
}: {
  model: SwarmActivityModel;
} & SwarmVisualizerCallbacks) {
  const [activeTab, setActiveTab] = useState<SwarmVisualizerTab>("flow");
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);

  const selectedAgent = useMemo(
    () =>
      selectedAgentId
        ? model.agents.find((a) => a.id === selectedAgentId) ?? null
        : null,
    [model.agents, selectedAgentId],
  );

  const handleSelectAgent = (agentId: string) => {
    setSelectedAgentId((current) => (current === agentId ? null : agentId));
  };

  return (
    <>
      {/* Tab Bar */}
      <div className="flex items-center justify-between gap-2 border-t border-hairline-soft bg-inset/50 px-2.5 py-1.5">
        <div
          role="tablist"
          aria-label="Swarm views"
          className="flex items-center gap-1"
        >
          {(
            [
              ["flow", "Flow"],
              ["messages", `Messages (${model.messages.length})`],
              ["progress", "Progress"],
            ] as const
          ).map(([tabId, label]) => (
            <button
              key={tabId}
              type="button"
              role="tab"
              aria-selected={activeTab === tabId}
              data-testid={`swarm-tab-${tabId}`}
              onClick={() => setActiveTab(tabId)}
              className={[
                "cursor-pointer rounded-md px-2 py-0.5 text-[11px] font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                activeTab === tabId
                  ? "bg-active text-ink"
                  : "text-muted-ink hover:bg-hover hover:text-ink",
              ].join(" ")}
            >
              {label}
            </button>
          ))}
        </div>

        {onOpenSwarmView && (
          <button
            type="button"
            data-testid="swarm-open-full-view"
            onClick={onOpenSwarmView}
            className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] text-muted-ink transition-colors hover:bg-hover hover:text-ink"
          >
            <span className="hidden @min-[380px]/swarm:inline">Swarm view</span>
            <ExternalLinkIcon className="size-3" />
          </button>
        )}
      </div>

      {/* Active Tab Panel */}
      {activeTab === "flow" && (
        <>
          <SwarmTopologyView
            agents={model.agents}
            messages={model.messages}
            selectedAgentId={selectedAgent?.id ?? null}
            onSelectAgent={handleSelectAgent}
          />
          {selectedAgent && (
            <SwarmAgentInspector
              key={selectedAgent.id}
              agent={selectedAgent}
              canControlLifecycle={canControlLifecycle}
              isMutating={isMutating}
              onStopAgent={onStopAgent}
              onResumeAgent={onResumeAgent}
              onOpenFile={onOpenFile}
              onClose={() => setSelectedAgentId(null)}
            />
          )}
        </>
      )}

      {activeTab === "messages" && (
        <SwarmDialogueFeed messages={model.messages} />
      )}

      {activeTab === "progress" && (
        <SwarmProgressOverview model={model} onOpenFile={onOpenFile} />
      )}
    </>
  );
}

/**
 * Embedded inside a Main Chat turn whenever that turn invokes `swarm` or
 * `subagent`/`task`/`review`/`judge` orchestration.
 *
 * Behavior (per confirmed UX spec):
 * - Auto-expands on the Flow view while agents/subagents are actively working.
 * - Auto-collapses to a calm 1-row summary once all agents finish (always 1-click expandable).
 * - View-only inspector inside Main Chat with Stop / Resume lifecycle controls (no DM box).
 */
export function SwarmInlineActivityCard({
  sessionId,
  model,
  isTurnLive = false,
  defaultExpanded,
  canControlLifecycle = false,
  isMutating = false,
  onStopAgent,
  onResumeAgent,
  onOpenFile,
  onOpenSwarmView,
  className,
}: SwarmInlineActivityCardProps) {
  const summary = useMemo(() => summarizeSwarmActivity(model), [model]);
  const isActive = summary.hasActiveWork || isTurnLive;

  const [userExpanded, setUserExpanded] = useState<boolean | null>(null);
  const prevSessionRef = useRef(sessionId);
  const prevActiveRef = useRef(isActive);

  useEffect(() => {
    if (prevSessionRef.current !== sessionId) {
      prevSessionRef.current = sessionId;
      prevActiveRef.current = isActive;
      setUserExpanded(null);
    }
  }, [sessionId, isActive]);

  useEffect(() => {
    if (isActive && !prevActiveRef.current) {
      // Newly active work: auto-expand
      setUserExpanded(null);
    } else if (!isActive && prevActiveRef.current && summary.allCompleted) {
      // Transitioned from active -> completed: auto-collapse
      setUserExpanded(false);
    }
    prevActiveRef.current = isActive;
  }, [isActive, summary.allCompleted]);

  if (!model || (model.agents.length === 0 && model.messages.length === 0)) {
    return null;
  }

  const expanded = userExpanded ?? defaultExpanded ?? isActive;
  const elapsedLabel = formatSwarmElapsed(summary.elapsedSecs);
  const isPureSubagent = summary.workerCount === 0 && summary.subagentCount > 0;

  const statusText = isActive
    ? `${summary.runningCount} running${summary.completedCount > 0 ? ` · ${summary.completedCount} done` : ""}`
    : summary.hasErrors
      ? `${summary.failedCount} failed · ${summary.completedCount} done`
      : summary.allCompleted
        ? `Completed${elapsedLabel ? ` · ${elapsedLabel}` : ""}`
        : `${summary.totalAgents} agent${summary.totalAgents === 1 ? "" : "s"}`;

  return (
    <section
      data-slot="swarm-inline-activity-card"
      data-testid="swarm-inline-activity-card"
      data-expanded={expanded ? "true" : "false"}
      data-active={isActive ? "true" : "false"}
      aria-label="Subagent and swarm activity"
      className={[
        "@container/swarm rayu-card-bevel my-2 overflow-hidden rounded-xl border border-hairline bg-pane shadow-bevel-surface",
        className,
      ]
        .filter(Boolean)
        .join(" ")}
    >
      {/* Compact Header Row */}
      <button
        type="button"
        data-testid="swarm-inline-toggle"
        aria-expanded={expanded}
        onClick={() => setUserExpanded(!expanded)}
        className="flex w-full min-w-0 cursor-pointer items-center justify-between gap-2 px-3 py-2 text-left transition-colors hover:bg-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <span className="flex min-w-0 flex-1 items-center gap-2">
          {isActive ? (
            <SpinnerRingIcon className="size-3.5 shrink-0 animate-spin text-brand-text" />
          ) : summary.hasErrors ? (
            <ErrorCircleIcon className="size-3.5 shrink-0 text-danger" />
          ) : summary.blockedCount > 0 ? (
            <AlertTriangleIcon className="size-3.5 shrink-0 text-warn" />
          ) : summary.allCompleted ? (
            <CheckCircleIcon className="size-3.5 shrink-0 text-brand-text" />
          ) : isPureSubagent ? (
            <SubagentSparkIcon className="size-3.5 shrink-0 text-brand-text" />
          ) : (
            <SwarmNetworkIcon className="size-3.5 shrink-0 text-brand-text" />
          )}

          <span className="truncate text-xs font-medium text-ink">
            {summary.headline}
          </span>

          <span className="hidden shrink-0 font-mono text-[11px] text-muted-ink @min-[340px]/swarm:inline">
            {statusText}
          </span>
        </span>

        <span className="flex shrink-0 items-center gap-2">
          {!expanded && summary.overallPercent !== null && (
            <span
              className="hidden h-1.5 w-12 overflow-hidden rounded-full bg-active @min-[420px]/swarm:block"
              aria-hidden="true"
            >
              <span
                className="rayu-effort-bar block h-full rounded-full transition-[width] duration-300"
                style={{ width: `${summary.overallPercent}%` }}
              />
            </span>
          )}
          {summary.messageCount > 0 && (
            <span className="font-mono text-[11px] tabular-nums text-faint">
              {summary.messageCount} msg{summary.messageCount === 1 ? "" : "s"}
            </span>
          )}
          <ChevronIcon
            className={[
              "size-3.5 shrink-0 text-muted-ink transition-transform duration-150",
              expanded ? "rotate-180" : "",
            ]
              .filter(Boolean)
              .join(" ")}
          />
        </span>
      </button>

      {/* Progress Hairline Bar while Expanded */}
      {expanded && summary.overallPercent !== null && (
        <div
          className="h-[2px] w-full overflow-hidden bg-active"
          role="progressbar"
          aria-valuenow={summary.overallPercent}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-label="Swarm progress"
        >
          <div
            className="rayu-effort-bar h-full transition-[width] duration-300"
            style={{ width: `${summary.overallPercent}%` }}
          />
        </div>
      )}

      {expanded && (
        <SwarmBodyTabs
          model={model}
          canControlLifecycle={canControlLifecycle}
          isMutating={isMutating}
          onStopAgent={onStopAgent}
          onResumeAgent={onResumeAgent}
          onOpenFile={onOpenFile}
          onOpenSwarmView={onOpenSwarmView}
        />
      )}
    </section>
  );
}

/**
 * Compact cross-turn floating dock rendered directly above `TaskChecklistCard`
 * / composer when background swarm workers or subagents are active.
 * Auto-hidden when empty, auto-collapses when all complete, dismissible once done.
 */
export function SwarmLiveDock({
  sessionId,
  model,
  defaultExpanded = false,
  canControlLifecycle = false,
  isMutating = false,
  onStopAgent,
  onResumeAgent,
  onOpenFile,
  onOpenSwarmView,
  className,
}: SwarmLiveDockProps) {
  const summary = useMemo(() => summarizeSwarmActivity(model), [model]);
  const [userExpanded, setUserExpanded] = useState<boolean | null>(null);
  const [dismissed, setDismissed] = useState(false);

  const prevSessionRef = useRef(sessionId);
  const prevActiveRef = useRef(summary.hasActiveWork);

  useEffect(() => {
    if (prevSessionRef.current !== sessionId) {
      prevSessionRef.current = sessionId;
      prevActiveRef.current = summary.hasActiveWork;
      setUserExpanded(null);
      setDismissed(false);
    }
  }, [sessionId, summary.hasActiveWork]);

  useEffect(() => {
    if (summary.hasActiveWork) {
      setDismissed(false);
    } else if (prevActiveRef.current && summary.allCompleted) {
      setUserExpanded(false);
    }
    prevActiveRef.current = summary.hasActiveWork;
  }, [summary.hasActiveWork, summary.allCompleted]);

  const nonCoordAgents = useMemo(
    () => (model?.agents ?? []).filter((a) => a.kind !== "coordinator"),
    [model?.agents],
  );

  if (
    !model ||
    nonCoordAgents.length === 0 ||
    (dismissed && !summary.hasActiveWork)
  ) {
    return null;
  }

  const expanded = userExpanded ?? defaultExpanded;
  const activeWorkers = nonCoordAgents.filter((a) =>
    isSwarmAgentActiveStatus(a.status),
  );
  const leadAgent = activeWorkers[0] ?? nonCoordAgents[0];
  const latestMsg = model.messages[model.messages.length - 1];

  return (
    <section
      data-slot="swarm-live-dock"
      data-testid="swarm-live-dock"
      data-expanded={expanded ? "true" : "false"}
      data-active={summary.hasActiveWork ? "true" : "false"}
      aria-label="Live swarm status dock"
      className={[
        "@container/swarm rayu-card-bevel overflow-hidden rounded-xl border border-hairline bg-pane shadow-bevel-surface",
        className,
      ]
        .filter(Boolean)
        .join(" ")}
    >
      <div className="flex items-center gap-1 px-2.5 py-1.5">
        <button
          type="button"
          data-testid="swarm-live-dock-toggle"
          aria-expanded={expanded}
          onClick={() => setUserExpanded(!expanded)}
          className="flex min-w-0 flex-1 cursor-pointer items-center justify-between gap-2 rounded-lg px-1 py-0.5 text-left transition-colors hover:bg-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <span className="flex min-w-0 flex-1 items-center gap-2">
            {summary.hasActiveWork ? (
              <span
                aria-hidden="true"
                className="size-2 shrink-0 animate-pulse rounded-full bg-brand"
              />
            ) : summary.hasErrors ? (
              <ErrorCircleIcon className="size-3.5 shrink-0 text-danger" />
            ) : (
              <CheckCircleIcon className="size-3.5 shrink-0 text-brand-text" />
            )}

            <span className="shrink-0 text-xs font-medium text-ink">
              {summary.headline}
            </span>

            {!expanded && leadAgent && (
              <span className="hidden min-w-0 truncate text-[11px] text-muted-ink @min-[340px]/swarm:inline">
                {summary.hasActiveWork
                  ? `${leadAgent.name}: ${formatSwarmLivePhase(leadAgent)}`
                  : latestMsg
                    ? `${latestMsg.fromName} -> ${latestMsg.toName}: ${latestMsg.tldr ?? latestMsg.body}`
                    : `${summary.completedCount}/${summary.totalAgents} completed`}
              </span>
            )}
          </span>

          <span className="flex shrink-0 items-center gap-2">
            <span className="font-mono text-[11px] tabular-nums text-muted-ink">
              {summary.hasActiveWork
                ? `${summary.runningCount}/${summary.totalAgents} active`
                : `${summary.completedCount}/${summary.totalAgents}`}
            </span>
            <ChevronIcon
              className={[
                "size-3.5 shrink-0 text-muted-ink transition-transform duration-150",
                expanded ? "rotate-180" : "",
              ]
                .filter(Boolean)
                .join(" ")}
            />
          </span>
        </button>

        {!summary.hasActiveWork && (
          <button
            type="button"
            data-testid="swarm-live-dock-dismiss"
            aria-label="Dismiss completed swarm dock"
            onClick={() => setDismissed(true)}
            className="grid size-6 shrink-0 cursor-pointer place-items-center rounded-md text-muted-ink transition-colors hover:bg-hover hover:text-ink"
          >
            <CloseIcon className="size-3.5" />
          </button>
        )}
      </div>

      {expanded && (
        <SwarmBodyTabs
          model={model}
          canControlLifecycle={canControlLifecycle}
          isMutating={isMutating}
          onStopAgent={onStopAgent}
          onResumeAgent={onResumeAgent}
          onOpenFile={onOpenFile}
          onOpenSwarmView={onOpenSwarmView}
        />
      )}
    </section>
  );
}
