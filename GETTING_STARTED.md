# Getting started with ACM-twin — 10 minutes

ACM-twin is a personal AI identity for the devices you own. This
guide takes you from download to asking your second device
something, in about ten minutes. No account, no cloud, no API key.

## What you need

- A computer running Windows, macOS or Linux.
- About 10 minutes.
- For step 3, a second device (laptop, desktop, mini-PC) on the
  same Wi-Fi or LAN. Pairing is the point of the app — but steps
  1–2 work fine on one machine, and step 4 works with a single
  device too.
- No model download to get started: the command-line task loop
  (step 4) answers with the built-in local backend. The web UI's
  chat needs a real model (step 5) — with none installed it refuses
  chat with the one command that fixes it, while reminders, memory
  search and routing still work.

## 1. Get the binaries (2 minutes)

**From GitHub Releases** (once the first release is published —
see `RELEASE.md`): download the archive for your OS, check it
against `SHA256SUMS.txt`, unpack it, and put `acm-setup` and
`node` somewhere on your `PATH` (`~/.local/bin` on Linux,
`~/bin` on macOS, a folder on `PATH` on Windows).

**Or build from source** — needs a stable Rust toolchain:

```sh
git clone <repo-url> acm-twin
cd acm-twin
cargo build --release --features acm-ai/mistral
# Binaries are in target/release/
```

The `acm-ai/mistral` feature is what lets the shipped app run its
default model in-process. Without it the app starts, but UI chat
refuses every turn even with a model installed — the binary cannot
load one. A plain `cargo build` is fine for everything except
running a model.

Check you have them:

```sh
acm-setup --help
node --help        # prints usage; it has no --help flag yet, usage is the help
```

## 2. Run setup (2 minutes)

```sh
acm-setup
```

It does three things:

1. **Creates your Twin** — a long-term Ed25519 identity. Your
   Twin id is the hex of your public key; it is public, and it
   is how your devices recognise each other.
2. **Stores the keys** in your OS keychain (macOS Keychain,
   Windows Credential Manager, Linux Secret Service). Where no
   keychain exists — a headless Linux box, for example — it
   stores them in an encrypted file instead and asks you to
   choose a passphrase (at least 8 characters). Keep that
   passphrase somewhere safe and never with the file: lose it
   and the keys cannot be recovered.
3. **Offers the pairing walkthrough** (step 3, rehearsed).

It asks for a display name for your Twin (default `Alex`) and
nothing else. It is safe to re-run: if a Twin already exists,
it says so and changes nothing — your keys are never
overwritten silently.

Check it worked:

```sh
acm-setup status
```

You should see your Twin id, which backend holds the keys
(`keychain` or `encrypted-file`), and `manifest signature: OK`.

> **One interim quirk (v0.1.0):** the `node` binary still reads
> its key from a `twin.key` file and cannot read the keychain
> yet. If you want the node to run as *this* Twin, let setup
> write that file when it asks — or run setup with
> `acm-setup --export-node-key twin.key`. The file holds private
> keys in the clear: keep it on this machine and never share it.
> A future release removes the need for it once the node loads
> keys from the keychain. If you skip the export, `node` creates
> its own Twin key file on first run instead.

## 3. Pair a second device (4 minutes)

You need a second real machine on the same network. Each device
has its own Twin — pairing is what trusts them to each other.

**On this device**, start listening:

```sh
node listen
```

It prints an endpoint id and an address, for example:

```text
endpoint id (= Twin id): 9f2c…
listening on: 192.168.1.10:48912
dial from the LAN: node send 9f2c… 192.168.1.10:48912
```

**On the second device**, install ACM-twin the same way, run
`acm-setup` there, then send a task using the endpoint id and
address from the listener:

```sh
node send <endpoint-id> <socket-addr> summarise my notes
```

The listener shows a fresh 6-digit pairing code on its screen.
Type that code on the second device when it asks. Both sides
must confirm the same code within 60 seconds, and the sender
must then prove it holds its Twin key with a signed handshake —
only then does the listener run the task.

To rehearse what that looks like before you have a second
device handy:

```sh
acm-setup pair
```

It shows you a code, asks you to type it back, verifies the
signed handshake, and prints the real two-device commands.
The rehearsal is local; the live pairing needs the two real
machines above.

**If pairing fails:** a wrong or expired code is the usual
cause — run the send again for a fresh code. If the devices
cannot connect at all, check they are on the same network and
that no firewall is blocking the listener's port. Relays are
disabled on purpose (local-only), so there is no cloud path
around a network problem — that is by design, not a bug.

## 4. Ask it something (1 minute)

With the listener still running on the first device, send a
task from the second:

```sh
node send <endpoint-id> <socket-addr> summarise my notes from today
```

The task is Private: it only ever runs on a paired device.
The listener runs it locally and replies with the result.
Without a model installed, the built-in local backend answers
(a deterministic summary — good enough to prove the routing
works, not a real AI answer). That is the whole loop working:
two devices, one Twin each, paired, one task, no cloud.

> **The web UI is different:** `node ui` chat needs a real model
> (step 5). With none installed it refuses chat with the one
> command that installs one, and the tools — reminders, memory
> search, routing — still work. For a demo without a model, run
> the UI with `ACM_AI_BACKEND=local`: deterministic summaries,
> labelled as such on every reply, never mistaken for a model.

## 5. Add a real model (needed for UI chat, optional for the CLI)

A model is a step **you** run once. Nothing in the app or the
build downloads one for you. The UI chat needs one; the CLI task
loop does not.

- **Default (in-process, no server):** Qwen3-0.6B, about 1.5 GB.
  From the repo folder:
  ```sh
  bash scripts/download-model.sh
  ```
  It verifies the download by size and SHA-256 and is safe to
  re-run. Full detail — hardware needs, what to expect from a
  0.6B model, bigger models — in `acm-ai/MODEL.md`.
- **Alternative (Ollama):** install Ollama, then
  `ollama pull qwen2.5:1.5b` (about 1 GB). The Ollama backend
  talks to `http://localhost:11434` on your own machine.

How the backend is chosen is configured in
`~/.config/acm-twin/ai.json` (or environment variables) — see
`acm-ai/MODEL.md` and `acm-ai/src/config.rs`. Without a model,
the UI chat refuses with the fix and the tools still work; with
a model configured but missing, the backend reports unavailable
instead of silently falling back to anything else. There is no
cloud fallback anywhere. Restart the UI after installing a model:
the backend is resolved once, at startup.

## What next?

- `node ui` — the local web app (same machine, `127.0.0.1:8080`
  by default).
- `node mcp-serve` — your Twin as an MCP server on stdio, for
  MCP clients.
- `node sync-send` / `node sync-listen` — sync Twin Memory
  between paired devices (paired peers only, revocation-checked).
- `node a2a-card` — your Twin's signed A2A Agent Card.

## Honest limits

- **Two real machines** are needed for a live pairing. The
  pairing rehearsal in `acm-setup pair` is local; a live
  two-device exchange has not been run in the sandbox this
  release was built in.
- **Windows and macOS release binaries** are built by CI
  (`.github/workflows/release.yml`); no release has been
  published from it yet, so download links may not exist when
  you read this — build from source in that case.
- **The keychain path** is unproven on real macOS / Windows /
  desktop-Linux hardware in this release; on headless Linux the
  encrypted-file fallback is what runs. Key storage is
  test-covered for both backends, with tests that skip cleanly
  where no keychain exists.
- **A 0.6B model is small.** It answers short, concrete tasks
  well and is not good at long reasoning or broad world
  knowledge. That is a property of the model, not a bug.
- **Biometrics:** unlock is OS-gated only; no platform
  biometric implementation ships in this build, and there is no
  face-recognition code, templates or embeddings anywhere in
  this repo, by design.
