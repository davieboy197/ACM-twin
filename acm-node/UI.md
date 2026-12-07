# ACM Twin — local web app (`node ui`)

The complete product: setup → Twin → devices → assistant → memory →
tasks, in one navigation. Served by the node itself on localhost; no new
toolchain, no JavaScript framework, no CDN, no cloud.

## Run it

```sh
node ui            # http://127.0.0.1:8080
node ui 9000       # http://127.0.0.1:9000
```

The Twin key is created on first run (`twin.key`, mode 0600), exactly as
with the other subcommands. Conversation history is saved to
`assistant.json`, reminders created on the Reminders page to
`reminders.json`, Twin Memory to `twin-memory.json`, all next to the
key file.

## Open it from a phone on the same home network

```sh
ACM_UI_HOST=0.0.0.0 node ui
```

Then open `http://<this machine's LAN address>:8080` in the phone's
browser. The terminal prints the LAN address on start, and the Settings
page repeats it.

**Trust implication — read this first:** the app has no account and no
password. Anyone on your home network who can reach the port can use
the app: chat as your Twin, read Twin Memory, pair devices, send tasks.
So only bind `0.0.0.0` when you need a second device to reach it, on a
network you trust, and keep it on localhost (`127.0.0.1`, the default)
the rest of the time. Never expose the port to the internet. Pairing
still protects the device-to-device side: a peer only becomes paired
after the 6-digit code for that connection is confirmed, and private
work only ever goes to a paired device.

## What the pages do

- **Assistant** — chat with Twin, your Twin assistant. History persists
  across reloads. Tool use is shown in the chat: routing, memory
  lookups, reminders set, summaries saved. The backend that answered
  is named next to every reply.
- **Twin & setup** — Twin id, key storage (OS keychain vs encrypted
  file), and a get-started checklist driven by real state.
- **Devices** — this device (CPU cores and RAM measured here), paired
  devices, the live pairing code when a peer is connecting, and a form
  to pair a device from here.
- **Memory** — signed Twin Memory entries and conversation summaries,
  with privacy and locality shown per entry.
- **Tasks** — send a task to this device or a paired one; reminders.
- **Agent Card** — the Twin's signed A2A Agent Card, with its
  verification against the Twin id.
- **Settings** — MCP server on/off (starts/stops the real
  `node mcp-serve` process), LAN instructions, backend and version.

## Chat backend

Chat runs through the complete assistant session
(`acm_ai::ChatSession`): persona, conversation history, Twin Memory
recall and the three tools (reminders, memory search, device routing).
Which backend answers is decided once, explicitly, by `acm-ai`'s
config (`~/.config/acm-twin/ai.json`, then environment variables —
see `acm-ai/MODEL.md`):

- **Default: mistral.rs, Qwen3-0.6B, in-process.** Install the model
  once with `bash scripts/download-model.sh` (from the repo folder)
  and restart the UI. Until then chat is refused with that exact
  command — never answered as if a model were there — while the
  tools still work. The status page and every reply name the
  backend, so a refusal is never mistaken for an answer.
- **Ollama:** `ACM_AI_BACKEND=ollama` (model `ACM_OLLAMA_MODEL`,
  default `qwen2.5:1.5b`, at `ACM_OLLAMA_URL`, default
  `http://localhost:11434`). If Ollama is not running, the turn
  fails with that error, never by silently answering with another
  backend. The older `ACM_UI_BACKEND=ollama` knob still maps to
  this unless `ACM_AI_BACKEND` is set.
- **Local (explicit demo backend):** `ACM_AI_BACKEND=local` —
  deterministic summaries, no model, labelled as such on every
  reply. For tests and demos only, never a silent stand-in for a
  real model.

A refused turn is an HTTP 200 with `"ok": false` and the refusal as
the `answer`, so the chat pane shows the fix. The refused turn is
not recorded in the conversation history. Restart the UI after
installing a model: the backend is resolved once, at startup.

## Honest limits

- A paired device's capability is shown only once the peer advertises
  it in a signed manifest; until then the UI says "not advertised yet".
- GPU claims only count from a Twin-signed manifest; nothing here
  probes hardware, and this machine reports no GPU.
- Reminders live in two stores, listed together: chat-created ones in
  signed Twin Memory, page-created ones in `reminders.json`. Nothing
  wakes the machine to fire one — the UI lists what is set and what
  is due, and due ones are surfaced when you talk to the assistant.
- The MCP toggle starts the real server process, but the MCP protocol
  itself is stdio JSON-RPC; a local MCP client spawns it the same way.
- A live two-machine exchange, a real local model answering, and phone
  access over the LAN are unproven on real hardware (the sandbox
  blocks UDP and has no model); the code paths are the same ones the
  CLI subcommands use, covered by tests in-process.
