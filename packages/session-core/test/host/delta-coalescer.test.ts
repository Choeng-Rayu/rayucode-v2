import { describe, expect, it, vi } from "vitest";
import { HostDeltaCoalescer } from "../../src/host/delta-coalescer.js";
import type { HarnessFrameLike } from "../../src/host/types.js";

describe("HostDeltaCoalescer", () => {
  it("emits leading delta immediately and coalesces follow-ups within 16ms", () => {
    vi.useFakeTimers();
    const emitted: HarnessFrameLike[] = [];
    const coalescer = new HostDeltaCoalescer((f) => emitted.push(f), { windowMs: 16 });

    coalescer.push({ v: 1, ev: "text_delta", session_id: "s1", message_id: "m1", text: "Hello", seq: 1 });
    coalescer.push({ v: 1, ev: "text_delta", session_id: "s1", message_id: "m1", text: " ", seq: 2 });
    coalescer.push({ v: 1, ev: "text_delta", session_id: "s1", message_id: "m1", text: "world", seq: 3 });

    expect(emitted).toHaveLength(1);
    expect(emitted[0]).toMatchObject({ ev: "text_delta", text: "Hello", seq: 1 });

    vi.advanceTimersByTime(16);
    expect(emitted).toHaveLength(2);
    expect(emitted[1]).toMatchObject({
      ev: "text_delta",
      session_id: "s1",
      message_id: "m1",
      text: " world",
      seq: 3,
    });

    coalescer.dispose();
    vi.useRealTimers();
  });

  it("flushes buffered deltas immediately before non-delta events to preserve ordering", () => {
    vi.useFakeTimers();
    const emitted: HarnessFrameLike[] = [];
    const coalescer = new HostDeltaCoalescer((f) => emitted.push(f), { windowMs: 16 });

    coalescer.push({ v: 1, ev: "text_delta", session_id: "s1", text: "Part 1" });
    coalescer.push({ v: 1, ev: "text_delta", session_id: "s1", text: " Part 2" });
    coalescer.push({ v: 1, ev: "text_delta", session_id: "s1", text: " Part 3" });
    coalescer.push({ v: 1, ev: "tool_start", session_id: "s1", call_id: "c1", name: "read" });

    expect(emitted).toHaveLength(3);
    expect(emitted[0]).toMatchObject({ ev: "text_delta", text: "Part 1" });
    expect(emitted[1]).toMatchObject({ ev: "text_delta", text: " Part 2 Part 3" });
    expect(emitted[2]).toMatchObject({ ev: "tool_start", call_id: "c1" });

    coalescer.dispose();
    vi.useRealTimers();
  });

  it("coalesces tool_input_delta per call_id and never merges across different sessions or turn_ids", () => {
    vi.useFakeTimers();
    const emitted: HarnessFrameLike[] = [];
    const coalescer = new HostDeltaCoalescer((f) => emitted.push(f), { windowMs: 16 });

    coalescer.push({ v: 1, ev: "tool_input_delta", session_id: "s1", call_id: "c1", delta: '{"a":' });
    coalescer.push({ v: 1, ev: "tool_input_delta", session_id: "s1", call_id: "c1", delta: '1' });
    coalescer.push({ v: 1, ev: "tool_input_delta", session_id: "s1", call_id: "c1", delta: '}' });
    coalescer.push({ v: 1, ev: "text_delta", session_id: "s2", turn_id: "t1", text: "A" });
    coalescer.push({ v: 1, ev: "text_delta", session_id: "s2", turn_id: "t1", text: "1" });
    coalescer.push({ v: 1, ev: "text_delta", session_id: "s2", turn_id: "t2", text: "B" });

    vi.advanceTimersByTime(16);
    expect(emitted.filter((e) => e.session_id === "s1")).toEqual([
      { v: 1, ev: "tool_input_delta", session_id: "s1", call_id: "c1", delta: '{"a":' },
      { v: 1, ev: "tool_input_delta", session_id: "s1", call_id: "c1", delta: '1}' },
    ]);
    expect(emitted.filter((e) => e.session_id === "s2")).toEqual([
      { v: 1, ev: "text_delta", session_id: "s2", turn_id: "t1", text: "A" },
      { v: 1, ev: "text_delta", session_id: "s2", turn_id: "t1", text: "1" },
      { v: 1, ev: "text_delta", session_id: "s2", turn_id: "t2", text: "B" },
    ]);

    coalescer.dispose();
    vi.useRealTimers();
  });
});
