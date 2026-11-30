# One Project — Your Personal AI, Private, On Your Devices

One codebase, three parts, one story. This repo used to lead
with the mesh — a protocol for researchers. It now leads with
the middle of the market: a personal AI that knows you,
remembers you, and runs on your own devices, privately.
The Twin and the mesh are the engine underneath, not the
product on the front.

The story, in order:

1. **You are alive, using your personal AI.**
   It knows you, remembers what you told it, and runs on your
   own devices — private work never leaves a device you
   haven't paired.
2. **You depart from the world.**
   What you built and what you knew does not vanish with you.
3. **Your family can access it.**
   Your will, your wishes, and the twin you left behind are
   there for them, in one place.

## The parts

### `acm-core`, `acm-twin`, `acm-net`, `acm-node`, `acm-ai` — Rust

The Twin. Signed identity (Ed25519), versioned context, signed
paired-device list, recovery-key reissue, private-task routing,
self-resolving tasks with checkpoints, mDNS discovery and
pairing, and the full local AI assistant: conversation history,
in-memory memory with RAG retrieval, and an Ollama backend
for a real local model (plus a built-in local backend for
tests and demos).

`cargo test` — see the test count in the README (it grows as
the assistant grows). `cargo run -p acm-node --bin demo`
runs the full two-device story end to end, now through step 12:
the full assistant, remembering what it was told.

See `README.md`, `COGNITIVE_TWIN.md`, `RESEARCH.md`,
`INTEGRATION.md`, `THINK_TANK.md`, and `FULL_CODE.md` (all the
Rust code in one copy-paste file).

### `aura/` — Python

The DNA and memory layer. DigitalDNA (values, goal, baseline,
speech patterns), ChromaDB memory with Ollama embeddings, a
context engine that suggests actions, a social hub, and a
Memorial Garden. Flask server on port 3000, hub on 5000,
WebRTC signalling on 8443.

`aura/core/acm_bridge.py` is the bridge to the Twin: DNA ↔
Twin context with versioned merge rules, AURA chat prompts as
Private `acm-ai` tasks, and the 300-second heartbeat as the
liveness signal for self-resolution. See `aura/ACM_AURA_FIT.md`
for the full fit, including what is *not* fitted yet.

AURA was built from a generator script that was truncated
mid-README; the README was completed faithfully. All 11 Python
files compile. It has not been run here — Flask, ChromaDB and
Ollama are not installed in this workspace, and `install.sh`
downloads Ollama and edits `/etc/hosts`, so run that only on
your own machine.

### `willcraft/` — Flutter

The departing half. A will builder: Personal Details, Executors
& Trustees, Beneficiaries, Funeral Wishes, Digital Assets,
Little Secret, Service Legacy (armed forces, police, fire
services), plus an AI Assistant to answer basic will questions.

The builder screen is a placeholder with no form logic yet;
Service Legacy is "Coming Soon"; the code references the Poppins
font but does not bundle it. Flutter is not installed here, so
it has not been run or analysed.

One correction already made in this repo: the AI Assistant used
to say an executor "must be over 18 and not a beneficiary".
In England and Wales an executor **can** also be a beneficiary
— that restriction applies to witnesses, not executors. The
response now says so.

## How they connect

```
  You, alive, on your own devices
        |
  ACM-twin            AURA
  identity + trust    DNA + memory
  (Rust, signed)      (Python, Ollama)
        \            /
         \  bridge  /
          aura/core/acm_bridge.py
          DNA <-> Twin context
          Private AI tasks
          Heartbeat = liveness
        |
  You depart from the world
        |
  WillCraft Global
  the will + wishes + digital assets
  your family can access
        |
  Memorial Garden (AURA)
  the twin that lives on, in memory
```

## Shared rules

- **Private stays private.** Private work, prompts and memories
  only ever go to paired devices. No cloud fallback.
- **Local first.** Models run locally through Ollama. Data stays
  on your machine.
- **No personal details in public files.** No name, job,
  location or family anywhere in this repo.
- **Honest limits.** Nothing here claims to be proven, finished
  or a world first. Tests, benchmarks and merge rules are the
  evidence; everything else is a plan.

## What is not done yet

- No live sync between AURA and the Twin — the bridge
  translates shapes, it does not move data between running
  programs.
- The social hub does not check Twin manifests yet; memorial
  mode has no authorisation rule yet.
- WillCraft has no form logic, no saving, and no generated will
  document yet.
- The Twin has no TLS paired connection yet (GitHub issue #3),
  no OS keychain storage (issue #1), and no revocation (issue #2).
