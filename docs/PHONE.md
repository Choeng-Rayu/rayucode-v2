# Phones

> **Status:** Implemented in the engine, API v1.26 (`phone_v1`).
> **Products:** CLI (`rayu phone`), Desktop and VS Code (a page in their settings).

The RayuCode phone app uses the chats of a computer: read them, write, answer the
questions of the AI, look at files. A phone is paired once. After that it connects
by itself whenever the engine runs and both are in the same network, for example
the Wi-Fi at home or Tailscale. Everything between them is encrypted.

The computer's side is the crate `rayucode-phone`. It runs in the shared daemon.

## Pairing

1. `rayu phone` shows a QR code. It works once, for 5 minutes.
2. The app scans it and shows a number. The computer shows the same number.
3. Somebody at the computer says yes, and how much this phone may do.

| Answer | Mode | What the phone may do |
| --- | --- | --- |
| `y` | `default` | The AI asks before changes and commands. The phone can answer |
| `e` | `accept_edits` | Changes files, asks before commands |
| `f` | `full_manage` | Everything without asking |
| `n` | | Nothing. It is not let in |

**Let in only phones of people who may use this computer.** A phone that answers the
questions of the AI can say yes to every command, also to one that gives it more
rights. With `plan` it cannot change anything, but the AI still reads for it what it
reads for everybody. `plan` is not among the answers here: `rayu phone may <key> plan`
sets it.

In the same window `p` lists the phones. There they can be changed or removed, and
`o` switches all of it off and on. `rayu phone status`, and every other request in
the table below, prints the answer instead of opening the window. `rayu phone
--json status` prints it as JSON.

A firewall on the computer has to let in TCP port 47820.

## The command `phone`

Desktop, VS Code and the terminal use the same runtime command. It needs no chat:
send it as `global_runtime_command`, or as `runtime_command` with any session. The
engine advertises it as `phone_v1`. An isolated or temporary engine does not have
it, because phones come back to the shared one.

| `args` | What it does |
| --- | --- |
| none, or `status` | Nothing |
| `pair` | Switches on and makes a new code. The one before ends |
| `stop_pairing` | The code ends |
| `confirm <number> <may>` | Lets in the phone that shows this number. Another number is an error, and nobody gets in |
| `decline` | Does not let in the phone that asks |
| `may <key> <may>` | Changes what a phone may do: `plan`, `default`, `accept_edits` or `full_manage` |
| `remove <key>` | The phone is out at once |
| `on`, `off` | `off` closes the port and all connections. The phones stay paired |

`data` of the answer is always the status after it (`PhoneStatus` in both SDKs). A
page asks for it once a second while it is open.

```json
{
  "on": true,
  "name": "Dara's Mac",
  "port": 47820,
  "addresses": ["192.168.0.7", "100.77.1.2"],
  "code": { "link": "rayucode://pair?v=1&k=...&c=...&a=...&n=...", "expires_at_ms": 1798360900000 },
  "asking": { "name": "Galaxy S24", "number": "4821", "expires_at_ms": 1798360990000 },
  "phones": [{ "key": "...", "name": "Galaxy S24", "may": "default", "added_ms": 1798350000000, "seen_ms": 1798360000000, "online": true }],
  "problem": "Port 47820 is used by another program."
}
```

`code`, `asking` and `problem` are missing when there is none. While the port is
taken there is no `code` either: nobody could use it. The engine tries again every
5 seconds.

## When the engine listens

- It is off by default. Then there is no open port and no file.
- `pair` and `on` switch it on. It stays on after a restart of the engine.
- While it is on and at least one phone is paired, the engine does not end by
  itself when no app is open. A phone could not start it again.
- After a restart of the computer the engine runs again when somebody opens
  RayuCode.
- While a phone is connected, macOS and Windows do not go to sleep by themselves
  (`power.prevent_sleep_while_streaming`). On Linux only the work of the AI does
  that, as before: there it would also keep a closed laptop on.

The phones are kept in `~/.rayu/phone/computer.json`, readable only by the user.
Fields that this version does not know stay as they are. A damaged file is reported
as `problem` and never replaced, because every phone would have to pair again.

## How it works

```text
phone ── WebSocket, encrypted ──▶ wire, channel ─▶ state ─▶ guest, work ─▶ Harness API
                                  who is it?       rights   one connection per line
```

- **Greeting.** NaCl `box` (X25519, XSalsa20, Poly1305). The QR code has the public
  key of the computer, so the first message can only be read by this computer. Both
  sides then use fresh keys. A key that is stolen later does not open what was said
  before. A message that is repeated, missing or out of order ends the connection.
- **Lines.** A phone opens a line for each chat. Each line is a connection of its
  own to the Harness API, inside the daemon. It stays open while the phone is away,
  so the AI goes on and its questions wait.
- **Events** have numbers. When the phone is back it says which one was the last,
  and gets the rest. If more has happened than was kept, it loads the chat again.
- **Rights** are checked for every request, one after the other, and only when the
  chat of the line, its mode and its questions are known. The app hides what is not
  allowed, but that is only for the eye.

## What has to stay true

- Nobody gets in without a yes on the computer, given for the number on the phone.
- A phone can use only what `rights.rs` lists. It can never send `phone`, change keys
  or the configuration, sign in or out, or open a folder that was never opened at the
  computer. (One exception: from `default` on it can choose when chats are compacted.)
  New requests of the API are closed to phones until somebody adds them.
- What was checked is what the engine reads. The engine understands some requests in
  more than one shape, for example a list instead of an object. So each request is read
  into `ApiRequest` first, and only that goes on.
- Work that a phone starts never has more rights than the phone. If the chat has
  more, its mode is lowered first. While the AI works with more rights, the phone
  can only watch, stop it, and answer its questions.
- With `plan` a phone changes nothing. It cannot say yes to a command either.
- A phone cannot open files with keys and sign-ins, or anything outside the folder of
  the chat (`files.rs`). What the AI may read is up to the engine, as for every other
  app.
- Nothing from the network can end or block the engine, or use memory without a
  limit. A phone that sends something wrong loses its connection.
- Keys, codes, links and messages are never logged.

| Limit | |
| --- | --- |
| Connections that have not said who they are | 8 for one address, 24 in all, for 8 seconds, a few KB each |
| Wrong codes | 5, then the code ends |
| One message | 24 MB, and 10,000 values |
| Open chats of a phone | 12, and 24 while the AI works in them |
| Connections of a phone to the engine | 24, also those that are just ending |
| Requests that wait | 500 for each chat, 64 MB of memory for each phone |
| Events for a phone that is away | 3 MB for each chat, then it loads the chat again |
| Events for a phone that is slow | 40 MB |
| One file | 12 MB |
| Goodbye to a phone that has to go | 10 seconds, also when it does not read |

## Tests

```bash
cargo test -p rayucode-phone
```

`crates/rayucode-phone/tests/vectors.json` was made by the phone app. It proves that
both sides encrypt in the same way. `RAYU_PHONE_LISTEN=127.0.0.1:8796` lets an
engine for tests listen somewhere else, next to the one that is in use.

## Not here yet

A way over the internet, for a phone that is in another network. The file already
has fields for it (`relay`, `relayAddress`). The engine keeps them and does not use
them.
