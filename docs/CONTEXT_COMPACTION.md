# Context and compaction

The context is everything the AI gets with a request: Rayu's instructions, the
tools, your instruction files, and the conversation with all files and tool
results in it. Every model takes only so much, and a longer context makes each
request slower and more expensive. So Rayu shortens long chats: it compacts them.

## See what fills the context

| Where | How |
| --- | --- |
| CLI | `/context`, or `/context all` for every file, tool and skill |
| VS Code, Desktop | The circle next to the input, or `/context` |

The size of the whole context is what the provider counted for the last request.
A `~` in front means that it is an estimate, because nothing was counted since
the last compaction or since the chat began. How the size splits up is always an
estimate. It is fitted to the counted size, so the list adds up to it.

| Part | What it is |
| --- | --- |
| Summary of earlier chat | Takes the place of the messages that were compacted |
| Messages | Yours, the AI's answers, and results of tools |
| Files read | Files, folders and searches the AI has looked at, and pictures |
| Memories | What Rayu remembered from earlier chats |
| Built-in tools, MCP tools | Descriptions of the tools. They are part of every request. A tool that is only loaded on demand does not count |
| Skills | The list of skills, not their full text |
| System prompt | Rayu's own instructions |
| Instruction files | `AGENTS.md`, `CLAUDE.md`, `RAYU.md` and others |

`/context` also works while the AI is working. It then shows its last request.

## Compact now

`/compact` lets the AI write a summary of the older messages and work on from it.
You can go on while the summary is written, and still see every message. If the AI
is working, the chat is compacted as soon as it has finished.
`/context summary` shows the summary that the AI works from.

`/compact <what to keep>` tells the AI what the summary must not lose, for
example `/compact keep the API schema and the failing tests`. To keep something
every time, also when Rayu compacts by itself, write it under this heading in an
instruction file:

```markdown
# Compact instructions

Keep the test output and all changes to the database.
```

What the AI still has afterwards:

- the summary: goals, decisions, files, errors and their fixes, open work, and
  the next step
- the last 10 messages. Tool results in them that are longer than 4,000
  characters are shortened to their beginning and end. The newest ones stay
  complete, because the AI still works with them
- Rayu's instructions, the tools, the skills and your instruction files
- open todos, the list of files changed in this chat, and the active skill

What it no longer has: the text of files it read earlier, long tool results, and
small details of older messages. It reads a file again when it needs it, and can
search the whole conversation.

`/rewind` can also go back to a message that is only in the summary. The summary
is dropped then, and the AI gets the messages up to that one back, word for word.

## Rayu compacts by itself

Each model has its own limit. The automatic one is 80% of the context window, and
400k tokens at most. Some makers charge a much higher price once a request is long.
For their models, the automatic limit is 90% of that point.

Both numbers of a model come from Rayu's model list, which the website shows too:
`contextWindow` (or `maxInputTokens`) and `priceStepTokens`. An admin sets them once
for each model, so a new model needs no new version of Rayu. An older gateway does
not send `priceStepTokens`. Then this version goes by what it knows about the models
below:

| Model | Window | Automatic limit | Higher price above |
| --- | --- | --- | --- |
| Claude Opus, Sonnet, Fable | 1M | 400k | |
| GPT-5.4 and later | 1M | 245k | 272k |
| Gemini 3 Pro | 1M | 180k | 200k |
| Grok 4 | 500k to 1M | 180k | 200k |
| Claude Haiku 5.5 | 1M | 90k | 100k |
| MiniMax M3 | 1M | 400k | 512k |
| Other models with a 1M window | 1M | 400k | |
| Models with a smaller window | e.g. 200k | 80%, e.g. 160k | |

`/autocompact` shows the limit of the current model. `/autocompact 300k` chooses
another one: `300k`, `1M`, `250000` or `50%`, at least 50k, and at most 85% of the
window because writing the summary needs some room. It counts in all chats on this
model, also in those that are open. `/autocompact auto` goes back.

The same in `config.toml`:

```toml
[compaction]
reactive_threshold = 0.80           # share of the window
reactive_threshold_tokens = 400000  # and this many tokens at most, for all models

[compaction.models]
"claude-opus-5.5" = 600000
```

If you change `reactive_threshold_tokens`, it also counts for the models with a
higher price for long requests.

`/compact mode proactive` and `/compact mode semantic` start earlier: when the chat
grows fast, or when its topic changes. A size chosen with `/autocompact` is then the
latest point.

## Switch to another model

The chat stays the same, and the limit of the new model counts from then on.

If the chat is too big for the new model, that model could not even read it to
write a summary. So the model it came from writes the summary, as soon as you send
the next message or type `/compact`. Looking through the models costs nothing. If
the earlier model cannot write it, the oldest messages are dropped, so that the
chat can go on.

## For clients

Engines with the capability `context_usage_v1` answer the runtime commands
`context usage` and `autocompact [size|auto]` with a `context_usage` object, and
`context summary` with the summary. See
[`RUNTIME_COMMANDS.md`](./RUNTIME_COMMANDS.md). `compact` takes `instructions`. The
numbers come from `crates/rayucode-base/src/context_usage.rs`, the limits from
`crates/rayucode-base/src/compaction_limits.rs`.
