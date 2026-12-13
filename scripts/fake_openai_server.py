#!/usr/bin/env python3
"""Deterministic OpenAI-compatible provider for isolated acceptance tests.

Only the model is substituted: tests still use Rayu's HTTP client, tools,
transcripts, daemons, SSH transport and TUI. Optional file gates let a test
hold a real streamed turn while submitting /cloud, without timing sleeps.
"""
import json
import os
from pathlib import Path
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOG = os.environ.get("FAKE_LOG", "")
LABEL = os.environ.get("FAKE_LABEL", "model")
CONTROL = Path(os.environ["FAKE_CONTROL_DIR"]) if os.environ.get("FAKE_CONTROL_DIR") else None
LOCK = threading.Lock()


def text_of(message):
    content = message.get("content") or ""
    if isinstance(content, str):
        return content
    return "\n".join(part.get("text", "") for part in content if isinstance(part, dict))


def is_tool_result_message(message):
    if message.get("role") == "tool":
        return True
    if message.get("role") != "user":
        return False
    content = message.get("content")
    return isinstance(content, list) and any(
        isinstance(part, dict) and part.get("type") == "tool_result"
        for part in content
    )


class H(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def _send_json(self, payload):
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path.endswith("/credits"):
            self._send_json({
                "plan": "pro",
                "planName": "Acceptance",
                "creditsPerPeriod": 1000.0,
                "usedCredits": 0.0,
                "remainingCredits": 1000.0,
                "topupBalance": 100.0,
            })
            return
        if path.endswith("/pop-messages/active"):
            self._send_json({"messages": []})
            return
        self._send_json({
            "object": "list",
            "data": [{
                "id": "fake-model",
                "object": "model",
                "owned_by": "rayu",
                "supportsTools": True,
                "supportsReasoning": False,
            }],
        })

    def _send_anthropic(self, model, stream, text, todo_input):
        if not stream:
            if todo_input is not None:
                content = [{"type": "tool_use", "id": "call_acceptance_todo",
                            "name": "todo", "input": todo_input}]
                stop_reason = "tool_use"
            else:
                content = [{"type": "text", "text": text}]
                stop_reason = "end_turn"
            self._send_json({
                "id": "msg_acceptance",
                "type": "message",
                "role": "assistant",
                "model": model,
                "content": content,
                "stop_reason": stop_reason,
                "usage": {"input_tokens": 1, "output_tokens": 1},
            })
            return

        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def sse(event_type, obj):
            payload = f"event: {event_type}\ndata: {json.dumps(obj)}\n\n".encode()
            self.wfile.write(payload)
            self.wfile.flush()

        sse("message_start", {
            "type": "message_start",
            "message": {
                "id": "msg_acceptance",
                "type": "message",
                "role": "assistant",
                "model": model,
                "usage": {"input_tokens": 1, "output_tokens": 0},
            },
        })
        if todo_input is not None:
            sse("content_block_start", {
                "type": "content_block_start",
                "index": 0,
                "content_block": {
                    "type": "tool_use",
                    "id": "call_acceptance_todo",
                    "name": "todo",
                    "input": {},
                },
            })
            sse("content_block_delta", {
                "type": "content_block_delta",
                "index": 0,
                "delta": {
                    "type": "input_json_delta",
                    "partial_json": json.dumps(todo_input),
                },
            })
            stop_reason = "tool_use"
        else:
            sse("content_block_start", {
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""},
            })
            sse("content_block_delta", {
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": text},
            })
            stop_reason = "end_turn"
        sse("content_block_stop", {"type": "content_block_stop", "index": 0})
        sse("message_delta", {
            "type": "message_delta",
            "delta": {"stop_reason": stop_reason, "stop_sequence": None},
            "usage": {"output_tokens": 1},
        })
        sse("message_stop", {"type": "message_stop"})

    def do_POST(self):
        path = self.path.split("?", 1)[0]
        req = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        msgs = req.get("messages", [])
        with LOCK, open(LOG, "a") as log:
            log.write(json.dumps({"label": LABEL, "messages": msgs, "agent": bool(req.get("tools")),
                                  "time": time.time()}) + "\n")
        flat = json.dumps(msgs)
        seen_notice = "moved from" in flat and "to cloud host" in flat
        text = f"[{LABEL}] ack. saw_cloud_notice={seen_notice}"
        last_user = max(
            (i for i, m in enumerate(msgs)
             if m.get("role") == "user" and not is_tool_result_message(m)),
            default=-1,
        )
        prompt = text_of(msgs[last_user]) if last_user >= 0 else ""
        has_tool_result = any(is_tool_result_message(m) for m in msgs[last_user + 1:])
        todo_input = None
        if CONTROL and "[e2e:todo]" in prompt and not has_tool_result:
            # Go through the real tool executor, rather than mutating TUI state.
            todo_input = {
                "intent": "Create an open task for the handoff acceptance test",
                "todos": [{"id": "acceptance-open", "content": "Continue on cloud",
                           "status": "in_progress", "priority": "high", "confidence": "plausible"}],
            }
        elif CONTROL and (match := re.search(r"\[e2e:hold:([a-z0-9_-]+)\]", prompt)):
            token = match.group(1)
            CONTROL.mkdir(parents=True, exist_ok=True)
            (CONTROL / (token + ".held")).write_text("provider request received\n")
            deadline = time.monotonic() + 90
            while not (CONTROL / (token + ".release")).exists():
                if time.monotonic() >= deadline:
                    self.send_error(504, "acceptance test did not release provider gate")
                    return
                time.sleep(0.05)

        if path.endswith("/messages"):
            self._send_anthropic(req.get("model") or "fake-model", bool(req.get("stream")), text, todo_input)
            return

        tool_calls = None
        if todo_input is not None:
            tool_calls = [{"id": "call_acceptance_todo", "type": "function", "function": {
                "name": "todo", "arguments": json.dumps(todo_input)}}]
        if not req.get("stream"):
            message = {"role": "assistant", "content": None if tool_calls else text}
            if tool_calls:
                message["tool_calls"] = tool_calls
            self._send_json({
                "id": "x", "object": "chat.completion", "model": "fake-model",
                "choices": [{"index": 0, "finish_reason": "tool_calls" if tool_calls else "stop",
                             "message": message}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            })
            return
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def event(obj):
            self.wfile.write(b"data: " + json.dumps(obj).encode() + b"\n\n")
            self.wfile.flush()

        delta = {"role": "assistant", "content": text}
        if tool_calls:
            delta = {"role": "assistant", "tool_calls": [dict(tool_calls[0], index=0)]}
        event({"id": "x", "object": "chat.completion.chunk", "model": "fake-model",
               "choices": [{"index": 0, "delta": delta}]})
        event({"id": "x", "object": "chat.completion.chunk", "model": "fake-model",
               "choices": [{"index": 0, "delta": {},
                            "finish_reason": "tool_calls" if tool_calls else "stop"}],
               "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}})
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


if __name__ == "__main__":
    if not LOG:
        raise SystemExit("FAKE_LOG must name an isolated request log")
    server = ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H)
    if os.environ.get("FAKE_PORT_FILE"):
        Path(os.environ["FAKE_PORT_FILE"]).write_text(str(server.server_port))
    server.serve_forever()
