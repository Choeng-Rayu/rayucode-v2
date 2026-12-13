import { useState } from "react";
import {
  formatSwarmElapsed,
  formatSwarmLivePhase,
  isSwarmAgentActiveStatus,
  type SwarmAgentNode,
} from "@rayu-dev/rayucode-session-core/client";
import {
  CheckCircleIcon,
  CloseIcon,
  FileCodeIcon,
  PendingCircleIcon,
  PlayIcon,
  SpinnerRingIcon,
  StopSquareIcon,
  TerminalIcon,
} from "./SwarmIcons.js";
import { AgentStatusGlyph, statusBadgeTone } from "./SwarmTopologyView.js";

export interface SwarmAgentInspectorProps {
  agent: SwarmAgentNode;
  canControlLifecycle?: boolean;
  isMutating?: boolean;
  onStopAgent?: (agent: SwarmAgentNode) => void | Promise<void>;
  onResumeAgent?: (agent: SwarmAgentNode) => void | Promise<void>;
  onOpenFile?: (filePath: string) => void;
  onClose?: () => void;
}

/**
 * View-only inline inspector for a selected swarm worker or subagent inside
 * the main chat. Allows inspecting live progress, todo lane, prompt brief,
 * output tail / completion report, and touched files, plus Stop / Resume
 * lifecycle control (no steering DM input inside Main Chat by design).
 */
export function SwarmAgentInspector({
  agent,
  canControlLifecycle = false,
  isMutating = false,
  onStopAgent,
  onResumeAgent,
  onOpenFile,
  onClose,
}: SwarmAgentInspectorProps) {
  const [showFullPrompt, setShowFullPrompt] = useState(false);

  const isActive = isSwarmAgentActiveStatus(agent.status);
  const canStop =
    canControlLifecycle &&
    agent.kind === "worker" &&
    Boolean(onStopAgent) &&
    isActive;
  const canResume =
    canControlLifecycle &&
    agent.kind === "worker" &&
    Boolean(onResumeAgent) &&
    (agent.status === "stopped" ||
      agent.status === "failed" ||
      agent.status === "crashed" ||
      agent.status === "ready");

  const elapsed = formatSwarmElapsed(agent.elapsedSecs);
  const liveOutput = agent.completionReport || agent.outputTail;
  const phase = formatSwarmLivePhase(agent);

  return (
    <div
      data-slot="swarm-agent-inspector"
      data-testid={`swarm-agent-inspector-${agent.id}`}
      className="border-t border-hairline bg-raised px-3 py-2.5"
    >
      {/* Inspector Header */}
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          <AgentStatusGlyph status={agent.status} />
          <span className="truncate text-xs font-semibold text-ink">
            {agent.name}
          </span>
          <span
            className={[
              "rounded border px-1.5 py-0.5 font-mono text-[10px] leading-none",
              statusBadgeTone(agent.status),
            ].join(" ")}
          >
            {agent.status}
          </span>
          {agent.model && (
            <span className="hidden truncate font-mono text-[10px] text-muted-ink @min-[420px]/swarm:inline">
              {agent.model}
            </span>
          )}
          {elapsed && (
            <span className="font-mono text-[10px] tabular-nums text-faint">
              {elapsed}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          {canStop && (
            <button
              type="button"
              disabled={isMutating}
              data-testid={`swarm-stop-agent-${agent.id}`}
              onClick={() => void onStopAgent?.(agent)}
              className="inline-flex cursor-pointer items-center gap-1 rounded-md border border-danger/30 bg-danger-soft px-2 py-1 text-[11px] font-medium text-danger transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50"
            >
              <StopSquareIcon className="size-3" />
              <span>Stop</span>
            </button>
          )}
          {canResume && (
            <button
              type="button"
              disabled={isMutating}
              data-testid={`swarm-resume-agent-${agent.id}`}
              onClick={() => void onResumeAgent?.(agent)}
              className="inline-flex cursor-pointer items-center gap-1 rounded-md border border-brand/30 bg-brand-softer px-2 py-1 text-[11px] font-medium text-brand-text transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50"
            >
              <PlayIcon className="size-3" />
              <span>Resume</span>
            </button>
          )}
          {onClose && (
            <button
              type="button"
              aria-label="Close agent details"
              onClick={onClose}
              className="grid size-6 cursor-pointer place-items-center rounded-md text-muted-ink transition-colors hover:bg-hover hover:text-ink"
            >
              <CloseIcon className="size-3.5" />
            </button>
          )}
        </div>
      </div>

      {/* Live Phase Summary */}
      <div className="mt-1.5 text-[11px] text-body">{phase}</div>

      {/* Delegated Prompt / Brief */}
      {agent.prompt && (
        <div className="mt-2 rounded-md border border-hairline-soft bg-inset px-2.5 py-1.5">
          <div className="flex items-center justify-between gap-2">
            <span className="font-mono text-[10px] uppercase tracking-wider text-faint">
              Delegated Brief
            </span>
            {agent.prompt.length > 160 && (
              <button
                type="button"
                onClick={() => setShowFullPrompt((v) => !v)}
                className="cursor-pointer font-mono text-[10px] text-brand-text hover:underline"
              >
                {showFullPrompt ? "Less" : "More"}
              </button>
            )}
          </div>
          <p className="mt-1 text-[11px] leading-relaxed whitespace-pre-wrap text-body">
            {showFullPrompt || agent.prompt.length <= 160
              ? agent.prompt
              : `${agent.prompt.slice(0, 160).trimEnd()}…`}
          </p>
        </div>
      )}

      {/* Assigned Todo Lane */}
      {agent.todoItems.length > 0 && (
        <div className="mt-2">
          <div className="mb-1 flex items-center justify-between font-mono text-[10px] text-faint">
            <span className="uppercase tracking-wider">Assigned Todo Lane</span>
            <span className="tabular-nums">
              {agent.todoCompleted}/{agent.todoTotal}
            </span>
          </div>
          <ol className="space-y-1">
            {agent.todoItems.map((item, idx) => (
              <li
                key={item.id ?? `${idx}-${item.content}`}
                className="flex items-start gap-1.5 text-[11px] leading-snug"
              >
                {item.status === "completed" ? (
                  <CheckCircleIcon className="mt-0.5 size-3 shrink-0 text-brand-text" />
                ) : item.status === "in_progress" ? (
                  <SpinnerRingIcon className="mt-0.5 size-3 shrink-0 animate-spin text-brand-text" />
                ) : (
                  <PendingCircleIcon className="mt-0.5 size-3 shrink-0 text-faint" />
                )}
                <span
                  className={
                    item.status === "completed"
                      ? "text-muted-ink line-through"
                      : item.status === "in_progress"
                        ? "font-medium text-ink"
                        : "text-body"
                  }
                >
                  {item.content}
                </span>
              </li>
            ))}
          </ol>
        </div>
      )}

      {/* Live Output Tail / Completion Report */}
      {liveOutput && (
        <div className="mt-2">
          <div className="mb-1 flex items-center gap-1 font-mono text-[10px] uppercase tracking-wider text-faint">
            <TerminalIcon className="size-3" />
            <span>
              {agent.completionReport ? "Reported Output" : "Live Output Tail"}
            </span>
          </div>
          <pre className="max-h-[160px] overflow-auto rounded-md border border-hairline-soft bg-inset p-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-body">
            {liveOutput}
          </pre>
        </div>
      )}

      {/* Touched Files */}
      {agent.filesTouched.length > 0 && (
        <div className="mt-2">
          <div className="mb-1 font-mono text-[10px] uppercase tracking-wider text-faint">
            Touched Files ({agent.filesTouched.length})
          </div>
          <div className="flex flex-wrap gap-1">
            {agent.filesTouched.map((file) =>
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
