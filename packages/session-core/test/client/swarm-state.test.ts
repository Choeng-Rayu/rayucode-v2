import { describe, expect, it } from "vitest";
import {
  extractSwarmActivityFromToolCalls,
  isSwarmOrSubagentToolName,
  mergeSwarmActivityModels,
  normalizeLiveSwarmPushMessage,
  normalizeRawSwarmSnapshot,
  summarizeSwarmActivity,
  unwrapSwarmTldrContent,
} from "../../src/client/swarm-state.js";

describe("swarm-state canonical model & parsers", () => {
  it("recognizes all Rust swarm and subagent tool names", () => {
    for (const name of [
      "swarm",
      "communicate",
      "subagent",
      "task",
      "task_runner",
      "review",
      "autoreview",
      "judge",
      "autojudge",
    ]) {
      expect(isSwarmOrSubagentToolName(name)).toBe(true);
    }
    expect(isSwarmOrSubagentToolName("bash")).toBe(false);
    expect(isSwarmOrSubagentToolName("read_file")).toBe(false);
  });

  it("unwraps Rust TUI zero-width swarm-tldr markers cleanly", () => {
    const encoded =
      "\u200b\u200bswarm-tldr:collapsed\u200b\u200b6/6 tests green\nFull report:\nAll retry tests passed.";
    expect(unwrapSwarmTldrContent(encoded)).toEqual({
      tldr: "6/6 tests green",
      body: "Full report:\nAll retry tests passed.",
    });
    expect(unwrapSwarmTldrContent("plain message")).toEqual({
      body: "plain message",
    });
  });

  it("extracts swarm spawn, dm, broadcast, subagent runs, and synthetic worker replies", () => {
    const model = extractSwarmActivityFromToolCalls({
      rootSessionId: "ses_coord",
      rootName: "Main Agent",
      isTurnLive: true,
      toolCalls: [
        {
          id: "call_1",
          name: "swarm",
          input: {
            action: "spawn",
            label: "worker-1",
            prompt: "Fix retry dedup in src/retry/stream.rs",
            model: "claude-sonnet-4-5",
          },
          output: "Spawned worker 'worker-1' (ses_w1)",
          status: "done",
          durationMs: 1200,
        },
        {
          id: "call_2",
          name: "swarm",
          input: {
            action: "dm",
            to_session: "worker-1",
            tldr: "Include streaming regression test",
            message: "Please also add a streaming mid-flight dedup test.",
          },
          output: "Delivered DM to worker-1",
          status: "done",
        },
        {
          id: "call_3",
          name: "subagent",
          input: {
            description: "Audit API compatibility",
            subagent_type: "explore",
            prompt: "Check wire compatibility across CLI, Desktop, and VS Code.",
          },
          output: "All v1.16 fields are strictly additive.",
          status: "done",
          durationMs: 4200,
        },
      ],
      syntheticNotices: [
        {
          id: "n1",
          content: "DM from worker-1: Added the streaming regression test; 6/6 pass.",
        },
      ],
    });

    expect(model).not.toBeNull();
    expect(model!.agents.map((a) => [a.name, a.kind])).toEqual([
      ["Main Agent", "coordinator"],
      ["worker-1", "worker"],
      ["Audit API compatibility", "subagent"],
    ]);

    expect(model!.messages.map((m) => `${m.kind}:${m.fromName}->${m.toName}`)).toEqual([
      "spawn:Main Agent->worker-1",
      "dm:Main Agent->worker-1",
      "subagent:Main Agent->Audit API compatibility",
      "report:Audit API compatibility->Main Agent",
      "dm:worker-1->Main Agent",
    ]);

    const summary = summarizeSwarmActivity(model);
    expect(summary.workerCount).toBe(1);
    expect(summary.subagentCount).toBe(1);
    expect(summary.runningCount).toBe(1);
    expect(summary.completedCount).toBe(1);
    expect(summary.hasActiveWork).toBe(true);
  });

  it("normalizes live Rust snapshot including subagents, todo_intents, and structured board routing, and scopes out foreign swarms", () => {
    const snap = normalizeRawSwarmSnapshot(
      {
        swarm_id: "swm_a",
        members: [
          {
            session_id: "ses_coord",
            swarm_id: "swm_a",
            friendly_name: "coordinator",
            role: "coordinator",
            status: "running",
          },
          {
            session_id: "ses_w1",
            swarm_id: "swm_a",
            friendly_name: "worker-1",
            role: "agent",
            status: "running",
            report_back_to_session_id: "ses_coord",
            todo_progress: [2, 3],
            todo_items: [
              { content: "Reproduce bug", status: "completed" },
              {
                content: "Guard duplicate key",
                status: "in_progress",
                tool_intents: [
                  { tool_name: "bash", intent: "cargo test retry", done: false },
                ],
              },
              { content: "Verify CI", status: "pending" },
            ],
            files_touched: ["src/retry/stream.rs"],
            runtime: {
              model: "claude-sonnet-4-5",
              live_status: {
                phase: "running_tool",
                tool_name: "bash",
                tool_intent: "cargo test retry",
                elapsed_ms: 14000,
              },
            },
          },
          {
            session_id: "ses_foreign",
            swarm_id: "swm_other",
            friendly_name: "foreign-worker",
            role: "agent",
            status: "running",
          },
        ],
        subagents: [
          {
            subagent_id: "sub_rev_1",
            parent_session_id: "ses_coord",
            kind: "review",
            label: "Security review",
            role: "review",
            status: "running",
            live_status: { phase: "thinking", elapsed_ms: 5000 },
          },
          {
            subagent_id: "sub_foreign",
            parent_session_id: "ses_foreign",
            kind: "subagent",
            label: "Foreign subagent",
            status: "running",
          },
        ],
        board: [
          {
            seq: 11,
            swarm_id: "swm_a",
            session_id: "ses_w1",
            session_name: "worker-1",
            timestamp_ms: 1700000000000,
            event: {
              type: "notification",
              notification_type: "completion",
              message: "All 6 retry_budget tests pass.",
              to_session: "ses_coord",
              to_name: "coordinator",
              tldr: "6/6 green",
            },
          },
        ],
        plans: [
          {
            swarm_id: "swm_a",
            version: 3,
            items: [{ id: "t1", title: "Fix retry dedup", status: "in_progress", owner: "worker-1" }],
          },
        ],
      },
      "ses_coord",
    );

    expect(snap).not.toBeNull();
    // Foreign swarm member and foreign subagent are excluded
    expect(snap!.agents.map((a) => a.name)).toEqual([
      "coordinator",
      "Security review",
      "worker-1",
    ]);
    const worker = snap!.agents.find((a) => a.name === "worker-1")!;
    expect(worker.todoCompleted).toBe(2);
    expect(worker.todoTotal).toBe(3);
    expect(worker.todoItems[1]?.toolIntents?.[0]?.toolName).toBe("bash");
    expect(worker.liveStatus?.toolName).toBe("bash");
    expect(snap!.messages[0]).toMatchObject({
      kind: "report",
      fromName: "worker-1",
      toName: "coordinator",
      tldr: "6/6 green",
    });
    expect(snap!.planVersion).toBe(3);
  });

  it("merges turn-local spawns with live daemon status and push messages without duplicates", () => {
    const turn = extractSwarmActivityFromToolCalls({
      rootSessionId: "ses_coord",
      isTurnLive: true,
      toolCalls: [
        {
          id: "c1",
          name: "swarm",
          input: { action: "spawn", label: "worker-1", prompt: "Build parser" },
          output: "Spawned worker 'worker-1' (ses_w1)",
          status: "done",
        },
      ],
    });
    const live = normalizeRawSwarmSnapshot(
      {
        swarm_id: "swm_1",
        members: [
          { session_id: "ses_coord", swarm_id: "swm_1", friendly_name: "Main Agent", role: "coordinator", status: "running" },
          {
            session_id: "ses_w1",
            swarm_id: "swm_1",
            friendly_name: "worker-1",
            role: "agent",
            status: "completed",
            report_back_to_session_id: "ses_coord",
            latest_completion_report: "Parser complete.",
          },
        ],
        board: [],
        plans: [],
      },
      "ses_coord",
    );
    const pushed = normalizeLiveSwarmPushMessage({
      session_id: "ses_coord",
      swarm_id: "swm_1",
      seq: 5,
      kind: "completion",
      from_session: "ses_w1",
      from_name: "worker-1",
      to_session: "ses_coord",
      to_name: "Main Agent",
      tldr: "Parser done",
      message: "Parser complete.",
      timestamp_ms: 1700000001000,
    });

    const merged = mergeSwarmActivityModels(turn, live, [pushed, pushed]);
    expect(merged).not.toBeNull();
    expect(merged!.agents.filter((a) => a.name === "worker-1")).toHaveLength(1);
    const w1 = merged!.agents.find((a) => a.name === "worker-1")!;
    expect(w1.prompt).toBe("Build parser");
    expect(w1.status).toBe("completed");
    expect(w1.completionReport).toBe("Parser complete.");
    expect(merged!.messages).toHaveLength(2); // 1 spawn + 1 deduplicated completion push
    expect(summarizeSwarmActivity(merged).allCompleted).toBe(true);
  });

  it("retains all members of a single-swarm ApiEvent::SwarmStatus push without per-member swarm_id", () => {
    const pushEvent = {
      ev: "swarm_status",
      session_id: "ses_coord",
      swarm_id: "swm_live",
      members: [
        { session_id: "ses_coord", friendly_name: "coordinator", role: "coordinator", status: "running" },
        { session_id: "ses_w1", friendly_name: "worker-api", role: "worker", status: "running", detail: "Implementing routes" },
      ],
      subagents: [],
    };
    const sameSession = normalizeRawSwarmSnapshot(pushEvent, "ses_coord");
    expect(sameSession).not.toBeNull();
    expect(sameSession!.agents.map((a) => a.name)).toEqual([
      "coordinator",
      "worker-api",
    ]);

    const otherSession = normalizeRawSwarmSnapshot(pushEvent, "ses_unrelated");
    expect(otherSession).toBeNull();
  });

  it("does not bleed foreign swarm plans when targetSwarmId has no plan", () => {
    const snap = normalizeRawSwarmSnapshot(
      {
        swarm_id: "swm_mine",
        members: [
          { session_id: "ses_coord", swarm_id: "swm_mine", friendly_name: "coord", role: "coordinator", status: "ready" },
        ],
        plans: [
          {
            swarm_id: "swm_foreign",
            version: 9,
            items: [{ id: "f1", title: "Secret foreign task", status: "running" }],
          },
        ],
      },
      "ses_coord",
    );
    expect(snap).not.toBeNull();
    expect(snap!.planItems).toEqual([]);
    expect(snap!.planVersion).toBeUndefined();
  });

  it("never collapses two distinct real worker sessionIds with identical names or task labels", () => {
    const live = normalizeRawSwarmSnapshot(
      {
        swarm_id: "swm_1",
        members: [
          { session_id: "ses_coord", swarm_id: "swm_1", friendly_name: "coord", role: "coordinator", status: "running" },
          { session_id: "ses_real_1", swarm_id: "swm_1", friendly_name: "worker", role: "agent", status: "running", task_label: "Run tests" },
          { session_id: "ses_real_2", swarm_id: "swm_1", friendly_name: "worker", role: "agent", status: "running", task_label: "Run tests" },
        ],
      },
      "ses_coord",
    );
    const merged = mergeSwarmActivityModels(null, live, []);
    expect(merged).not.toBeNull();
    const workers = merged!.agents.filter((a) => a.kind === "worker");
    expect(workers.map((w) => w.sessionId).sort()).toEqual(["ses_real_1", "ses_real_2"]);
  });

  it("preserves distinct messages sharing the same 64-char prefix and unwraps broadcast TLDRs", () => {
    const prefix = "All verification suites ran against the workspace build target cleanly: ";
    const m1 = normalizeLiveSwarmPushMessage({
      session_id: "ses_coord",
      swarm_id: "swm_1",
      seq: 101,
      kind: "dm",
      from_session: "ses_w1",
      from_name: "worker-1",
      to_session: "ses_coord",
      to_name: "Main Agent",
      message: `${prefix}suite A passed (12/12).`,
      timestamp_ms: 1700000000001,
    });
    const m2 = normalizeLiveSwarmPushMessage({
      session_id: "ses_coord",
      swarm_id: "swm_1",
      seq: 102,
      kind: "dm",
      from_session: "ses_w1",
      from_name: "worker-1",
      to_session: "ses_coord",
      to_name: "Main Agent",
      message: `${prefix}suite B failed (1/12).`,
      timestamp_ms: 1700000000002,
    });
    const merged = mergeSwarmActivityModels(null, null, [m1, m2]);
    expect(merged!.messages).toHaveLength(2);

    const bcastExtracted = extractSwarmActivityFromToolCalls({
      rootSessionId: "ses_coord",
      toolCalls: [],
      syntheticNotices: [
        {
          id: "nb1",
          content:
            "broadcast from worker-1: \u200b\u200bswarm-tldr:collapsed\u200b\u200bShort summary\nDetailed broadcast body",
        },
      ],
    });
    expect(bcastExtracted!.messages[0]).toMatchObject({
      kind: "broadcast",
      tldr: "Short summary",
      body: "Detailed broadcast body",
    });
  });

  it("counts ready workers with a completionReport as completed in summarizeSwarmActivity", () => {
    const snap = normalizeRawSwarmSnapshot(
      {
        swarm_id: "swm_1",
        members: [
          { session_id: "ses_coord", swarm_id: "swm_1", friendly_name: "coord", role: "coordinator", status: "ready" },
          {
            session_id: "ses_w1",
            swarm_id: "swm_1",
            friendly_name: "worker-1",
            role: "agent",
            status: "ready",
            latest_completion_report: "Finished refactoring auth module.",
          },
        ],
      },
      "ses_coord",
    );
    const summary = summarizeSwarmActivity(snap);
    expect(summary.completedCount).toBe(1);
    expect(summary.allCompleted).toBe(true);
  });

  it("extracts short (session ses_w1) IDs without mistaking worker names for real session IDs", () => {
    const turnModel = extractSwarmActivityFromToolCalls({
      rootSessionId: "ses_coord",
      isTurnLive: true,
      toolCalls: [
        {
          id: "call_spawn_1",
          name: "swarm",
          input: { action: "spawn", name: "auth-worker", task: "Audit JWT" },
          output: "Spawned worker auth-worker (session ses_w1)",
          status: "done",
        },
        {
          id: "call_spawn_2",
          name: "swarm",
          input: { action: "spawn", name: "no-sid-worker", task: "Check docs" },
          output: "Spawned worker no-sid-worker",
          status: "done",
        },
      ],
    });
    expect(turnModel?.agents.find((a) => a.name === "auth-worker")?.sessionId).toBe("ses_w1");
    expect(turnModel?.agents.find((a) => a.name === "no-sid-worker")?.sessionId).toBe(
      "spawn:call_spawn_2",
    );

    const liveSnap = normalizeRawSwarmSnapshot(
      {
        swarm_id: "swm_auth",
        session_id: "ses_coord",
        members: [
          { session_id: "ses_coord", name: "coordinator", role: "coordinator", status: "completed" },
          { session_id: "ses_w1", name: "auth-worker", role: "worker", status: "completed" },
          { session_id: "ses_w2", name: "no-sid-worker", role: "worker", status: "completed" },
        ],
      },
      "ses_coord",
    );
    const merged = mergeSwarmActivityModels(turnModel, liveSnap);
    expect(merged?.agents.filter((a) => a.kind === "worker")).toHaveLength(2);
    expect(summarizeSwarmActivity(merged).runningCount).toBe(0);
    expect(summarizeSwarmActivity(merged).completedCount).toBe(2);
  });
});
