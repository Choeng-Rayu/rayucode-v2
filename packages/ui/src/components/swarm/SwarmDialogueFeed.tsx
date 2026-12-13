import { useMemo, useState } from "react";
import {
  previewSwarmText,
  type SwarmDialogueKind,
  type SwarmDialogueMessage,
} from "@rayu-dev/rayucode-session-core/client";
import { ArrowRightIcon, MessageSquareIcon } from "./SwarmIcons.js";

export interface SwarmDialogueFeedProps {
  messages: readonly SwarmDialogueMessage[];
  filterAgentName?: string | null;
}

type FeedFilter = "all" | "dialogue" | "reports";

function kindMeta(kind: SwarmDialogueKind): { label: string; className: string } {
  switch (kind) {
    case "spawn":
      return {
        label: "Spawn",
        className: "border-info/25 bg-info-soft text-info",
      };
    case "subagent":
      return {
        label: "Subagent",
        className: "border-info/25 bg-info-soft text-info",
      };
    case "dm":
      return {
        label: "DM",
        className: "border-brand/25 bg-brand-softer text-brand-text",
      };
    case "broadcast":
      return {
        label: "Broadcast",
        className: "border-warn/25 bg-warn-soft text-warn",
      };
    case "channel":
      return {
        label: "Channel",
        className: "border-hairline bg-inset text-body",
      };
    case "report":
      return {
        label: "Report",
        className: "border-brand/25 bg-brand-softer text-brand-text",
      };
    default:
      return {
        label: "Status",
        className: "border-hairline bg-inset text-muted-ink",
      };
  }
}

function formatMessageTime(timestampMs: number | undefined): string {
  if (typeof timestampMs !== "number" || !Number.isFinite(timestampMs) || timestampMs <= 0) {
    return "";
  }
  const d = new Date(timestampMs);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}:${String(d.getSeconds()).padStart(2, "0")}`;
}

export function SwarmDialogueFeed({
  messages,
  filterAgentName,
}: SwarmDialogueFeedProps) {
  const [filter, setFilter] = useState<FeedFilter>("all");
  const [expandedIds, setExpandedIds] = useState<Record<string, boolean>>({});

  const visibleMessages = useMemo(() => {
    return messages.filter((m) => {
      if (filterAgentName) {
        const target = filterAgentName.trim().toLowerCase();
        const matches =
          m.fromName.trim().toLowerCase() === target ||
          m.toName.trim().toLowerCase() === target;
        if (!matches) return false;
      }
      if (filter === "reports") {
        return m.kind === "report";
      }
      if (filter === "dialogue") {
        return (
          m.kind === "dm" ||
          m.kind === "broadcast" ||
          m.kind === "channel" ||
          m.kind === "spawn" ||
          m.kind === "subagent"
        );
      }
      return true;
    });
  }, [messages, filter, filterAgentName]);

  if (messages.length === 0) {
    return (
      <div className="flex items-center justify-center gap-1.5 px-3 py-4 text-xs text-muted-ink">
        <MessageSquareIcon className="size-3.5 text-faint" />
        <span>No inter-agent messages recorded yet.</span>
      </div>
    );
  }

  return (
    <div data-slot="swarm-dialogue-feed" className="flex flex-col">
      {/* Compact Filter Strip */}
      <div className="flex items-center justify-between gap-2 border-b border-hairline-soft px-2.5 py-1.5">
        <div className="flex items-center gap-1">
          {(
            [
              ["all", "All"],
              ["dialogue", "Main <-> Agents"],
              ["reports", "Reports"],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              onClick={() => setFilter(id)}
              className={[
                "cursor-pointer rounded-md px-2 py-0.5 text-[11px] font-medium transition-colors",
                filter === id
                  ? "bg-active text-ink"
                  : "text-muted-ink hover:bg-hover hover:text-ink",
              ].join(" ")}
            >
              {label}
            </button>
          ))}
        </div>
        <span className="font-mono text-[10px] tabular-nums text-faint">
          {visibleMessages.length} msg{visibleMessages.length === 1 ? "" : "s"}
        </span>
      </div>

      {/* Chronological Agent Conversation Rows */}
      <ol
        data-testid="swarm-dialogue-list"
        className="max-h-[260px] divide-y divide-hairline-soft overflow-y-auto"
      >
        {visibleMessages.length === 0 ? (
          <li className="px-3 py-3 text-center text-xs text-muted-ink">
            No messages match this filter.
          </li>
        ) : (
          visibleMessages.map((msg) => {
            const meta = kindMeta(msg.kind);
            const time = formatMessageTime(msg.timestampMs);
            const isExpanded = Boolean(expandedIds[msg.id]);
            const preview = msg.tldr || previewSwarmText(msg.body, 110);
            const isCollapsible =
              msg.body.includes("\n") ||
              msg.body.trim().length > preview.trim().length + 8;

            return (
              <li
                key={msg.id}
                data-dialogue-kind={msg.kind}
                className="flex flex-col gap-1 px-2.5 py-2 text-xs"
              >
                <div className="flex min-w-0 flex-wrap items-center justify-between gap-1.5">
                  <div className="flex min-w-0 items-center gap-1.5">
                    <span className="truncate font-mono text-[11px] font-medium text-ink">
                      {msg.fromName}
                    </span>
                    <ArrowRightIcon className="size-3 shrink-0 text-faint" />
                    <span className="truncate font-mono text-[11px] text-body">
                      {msg.toName}
                    </span>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    <span
                      className={[
                        "rounded border px-1.5 py-0.5 font-mono text-[10px] leading-none",
                        msg.status === "error"
                          ? "border-danger/25 bg-danger-soft text-danger"
                          : meta.className,
                      ].join(" ")}
                    >
                      {meta.label}
                    </span>
                    {time && (
                      <span className="font-mono text-[10px] tabular-nums text-faint">
                        {time}
                      </span>
                    )}
                  </div>
                </div>

                <div className="text-xs leading-relaxed text-body">
                  {isExpanded ? (
                    <pre className="mt-1 max-h-[180px] overflow-auto rounded-md border border-hairline-soft bg-inset p-2 font-mono text-[11px] whitespace-pre-wrap text-body">
                      {msg.body}
                    </pre>
                  ) : (
                    <span className="break-words">{preview}</span>
                  )}
                </div>

                {isCollapsible && (
                  <div>
                    <button
                      type="button"
                      onClick={() =>
                        setExpandedIds((prev) => ({
                          ...prev,
                          [msg.id]: !prev[msg.id],
                        }))
                      }
                      className="cursor-pointer font-mono text-[10px] text-brand-text hover:underline"
                    >
                      {isExpanded ? "Collapse" : "Show full message"}
                    </button>
                  </div>
                )}
              </li>
            );
          })
        )}
      </ol>
    </div>
  );
}
