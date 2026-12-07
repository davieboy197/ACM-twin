# The model: what the assistant runs on

## The default model

**Qwen3-0.6B** — the instruct (chat) model from Qwen, repo
[`Qwen/Qwen3-0.6B`](https://huggingface.co/Qwen/Qwen3-0.6B).

- **Parameters:** 0.6B (752M), 28 layers, 40,960-token context.
- **Format:** original Hugging Face safetensors (BF16), one
  `model.safetensors` weights file plus config and tokenizer
  files — the layout mistral.rs 0.8 loads with
  `ModelBuilder::new(<local directory>).build()`. Qwen3 is a
  supported text family in mistral.rs 0.8 (GGUF architecture
  `qwen3`, and a native `quantized_qwen3` loader).
- **Licence:** Apache-2.0. Open weights, no gate, commercial use
  allowed. The licence file ships in the repo.
- **Size:** 1,503,300,328 bytes for the weights file, plus about
  16 MB of config/tokenizer files — about **1.5 GB** total
  download, about 1.6 GB free disk to be safe.
- **Why this one:** it is the smallest current instruct model
  from a major publisher that mistral.rs supports natively, with
  a permissive licence and a chat template, so it works with no
  server and no conversion step. A 0.6B model is small — that is
  the point of a default: it has to run on an ordinary laptop.
  Bigger Qwen3 models (1.7B, 4B, 8B) use the same layout and
  the same setup, if the machine can hold them.

## Hardware needs

| | CPU-only (typical laptop) | With a GPU |
|---|---|---|
| RAM | 4 GB free (8 GB total machine RAM recommended). The BF16 weights are 1.5 GB; with the default 4-bit in-situ quantisation (ISQ) the running model is roughly 0.5 GB plus KV cache. | Same RAM, plus the model on the GPU if the build enables CUDA/Metal — see below. |
| Disk | ~1.6 GB free for the download. | Same. |
| GPU | Not needed. | Optional. mistral.rs CPU is the default build; GPU support needs the mistral.rs `cuda` / `metal` features, which this build does not enable. A GPU machine still runs the model fine on CPU — slower, but it works. |

Expectations, honestly: on a modern laptop CPU, a 0.6B model
answers short questions in seconds, not instantly, and it is
good at short, concrete tasks — summarising, answering from
your own notes, simple instructions. It is not good at long
reasoning, large documents, or anything needing broad world
knowledge. That is a property of a 0.6B model, not a bug in
this app. See "Honest limits" below.

## One-command setup

The model is **never downloaded by the build and never
downloaded by the app**. It is a step the user runs once:

```sh
bash scripts/download-model.sh
```

from the ACM-twin repo folder. The script says what it
downloads, how big it is, and where it goes
(`~/.local/share/acm-twin/models/qwen3-0.6b` by default;
`--dir` or `ACM_MODEL_DIR` to change it). It is safe to
re-run — verified files are skipped — and it verifies the
weights file by size **and** SHA-256
(`f47f71177f32bcd101b7573ec9171e6a57f4f4d31148d38e382306f42996874b`,
the hash Hugging Face publishes for `Qwen/Qwen3-0.6B`).
A file that fails verification is deleted and retried once,
then the script stops rather than leaving a bad model in
place.

Check an install without downloading anything:

```sh
bash scripts/download-model.sh --check
```

See what it would do, without doing it:

```sh
bash scripts/download-model.sh --dry-run
```

## How the backend is chosen

Configured once, in `~/.config/acm-twin/ai.json` or with
environment variables (env wins). See `acm-ai/src/config.rs`.

```json
{
  "backend": "mistral",
  "model_dir": "/home/alex/.local/share/acm-twin/models/qwen3-0.6b",
  "ollama_model": "qwen2.5:1.5b",
  "ollama_url": "http://localhost:11434",
  "mistral_isq_bits": 4
}
```

| Setting | Default | Meaning |
|---|---|---|
| `backend` | `mistral` | `mistral` (in-process, no server), `ollama`, or `local`. |
| `model_dir` | `~/.local/share/acm-twin/models/qwen3-0.6b` | Where mistral.rs loads the model from. Also `ACM_MODEL_DIR`. |
| `ollama_model` / `ollama_url` | `qwen2.5:1.5b` / `http://localhost:11434` | Ollama alternative. Also `ACM_OLLAMA_MODEL` / `ACM_OLLAMA_URL`. |
| `mistral_isq_bits` | `4` | In-situ quantisation at load (`4` or `8`; `null` loads BF16 as downloaded). |

Rules that never bend:

- **Default model path → mistral.rs.** If the directory
  contains the model files, that backend loads lazily on
  first use. Construction downloads nothing.
- **Ollama if configured.** Pick it with
  `"backend": "ollama"` (or `ACM_AI_BACKEND=ollama`).
  Ollama itself is a separate install on your machine;
  the assistant does not install it. If Ollama is not
  running, generation returns `Unavailable` — it never
  falls back to another backend.
- **`LocalBackend` only as an explicit deterministic
  fallback for testing.** It has to be asked for by name
  (`"backend": "local"`), and its output is labelled
  `[local summary]`, so it can never be mistaken for a
  real model in the user-facing app. It is never a silent
  stand-in.
- **No silent cloud fallback anywhere.** There is no cloud
  code path in this crate at all.

## The Ollama alternative

If you already run Ollama, or you prefer a server:

```sh
ollama pull qwen2.5:1.5b
```

then set `"backend": "ollama"` in the config (or
`ACM_AI_BACKEND=ollama`). The assistant talks to Ollama on
`http://localhost:11434` — your machine, no API key, no
prompt leaving it. A bigger local model works the same way
(`ollama pull llama3:8b` needs roughly 5 GB of free RAM).
Ollama also provides real embeddings, which the mistral.rs
text backend does not (see below).

## What happens with no model

The assistant refuses to answer as if it had a model. What
the user sees, in the chat and in the error text:

> I haven't got a model installed yet, so I can't answer
> that — I won't pretend I can. … To get it, run this one
> command from the ACM-twin folder:
> `bash scripts/download-model.sh`

That message comes from `Persona::no_model_message` and from
`AiConfig::resolve()` returning `BackendChoice::NoModel` —
it is the reply, not a log line. Tools that do not need a
model — reminders, memory search, device routing — still
work with no model installed.

## The complete assistant (persona, memory, tools)

The assistant is a real, complete assistant, not just a gate
in front of a model. The architecture is complete even where
the model is small:

- **Persona** (`acm-ai/src/persona.rs`) — warm, direct,
  honest, plain-spoken. The system prompt and all
  assistant-written messages live in that one module, as
  data, so the voice can be reviewed and changed in one
  place. It introduces itself as Twin.
- **Memory across sessions** — turns are summarised into
  signed Twin Memory entries (`turn.summary.<task_id>`,
  `acm-ai/src/summarise.rs`), conversation + memory persist
  to a local state file (`acm-ai/src/persist.rs`), and the
  next session recalls the relevant past summaries into
  context (`load_past_summaries`). What it remembers travels
  with Twin Memory; what it remembers is shown as "what I
  remember", never as verified fact.
- **Built-in tools** (`acm-ai/src/tools.rs`), all behind the
  Twin gate (paired caller required for anything private):
  - *Reminders* — create / list what's due / mark done,
    stored as signed, private Twin Memory entries.
    **No OS notifications and no background daemon in this
    build**: due reminders are surfaced when you talk to
    the assistant. Say "remind me to water the plants in
    30 minutes"; ask "what reminders are due?".
  - *Memory search* — "what did I say about my favourite
    colour?" searches Twin Memory and quotes what it finds;
    private entries are invisible to untrusted callers.
  - *Device/task routing* — "which device should run this
    model summary?" picks the best device in the home via
    the existing capability/workload routing. Private work
    never goes to an untrusted device. This decides *where*
    work would run; actually executing it on another device
    is the node transport's job and is not in this build.
- **UI seam** (`acm-ai/src/chat.rs`) — `ChatSession::chat`
  is the one call the UI makes. `ChatSession::new(config,
  devices, device_id)`, then `.with_twin(identity, store)`
  and `.with_state_path(path)` as needed, `.greeting()` for
  the opening message, `.chat(ChatRequest::private(msg, id))`
  per turn. `ChatReply` carries the answer, the device it
  ran on, memories and past summaries used, tools used, the
  summary merge report, and due reminders.

## Honest limits

Read this before judging the assistant by a cloud model's
standard — that is the wrong standard, and this section
exists so nobody has to discover it by disappointment.

- **A local model is smaller than the cloud models Guy runs
  on.** Qwen3-0.6B has 0.6 billion parameters; the cloud
  models behind a hosted assistant are hundreds of times
  larger. The assistant will be **as complete as a local
  model allows**: the architecture — persona, memory, tools,
  routing — is complete, but the model behind it is small.
  It will be plain, concrete and sometimes limited, and it
  will say so rather than bluff. That is the honest trade
  for running entirely on your own devices, with nothing
  leaving your home.
- **No real model has been run through mistral.rs yet.**
  The backend, the config, the setup script and the
  no-model path are implemented and tested (see below), but
  no Qwen3-0.6B weights have been downloaded or loaded in
  this build — downloading a model is a user-run step, and
  no model was downloaded to test with. The first real run
  is a user step: install the model, open the chat, and
  expect first-load time (model load plus 4-bit ISQ on first
  use) and CPU-speed answers. If loading fails, the error
  names the problem; it never pretends to have answered.
- **CPU speed, GPU optional.** On a CPU-only machine,
  expect seconds per short answer with the default 4-bit
  ISQ. A GPU build (mistral.rs `cuda`/`metal` features)
  is not wired in this release; a machine with a GPU still
  runs the model on CPU.
- **Embeddings:** the mistral.rs text backend does not
  provide embeddings — `embed` returns `Unavailable` with
  an explanation, never invented vectors. Local memory
  search (RAG) therefore needs a backend that embeds:
  `LocalBackend` for tests, or Ollama with an embedding
  model (`ollama pull nomic-embed-text`). Twin Memory
  search and reminders do not need embeddings and work
  with any backend, including no model.
- **Reminders have no notifications or daemon.** Due
  reminders appear when you open the chat. If the app is
  closed, nothing will pop up to tell you.
- **Routing chooses; it does not execute remotely yet.**
  The routing tool says which device would run a piece of
  work. Actually running it there needs the node transport.
- **State is local to one device.** The chat state file
  does not sync; Twin Memory is the part that travels.
- **The persona is fixed in this build.** It lives in one
  module and can be changed there, but there is no
  per-user persona setting yet.

## Tests

Run from the repo root:

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo test -p acm-ai
cargo test -p acm-ai --features mistral
cargo test -p acm-ai --all-features
```

Covered: backend selection (mistral vs ollama vs local),
the model-missing path (clear message, no panic, no cloud
call), config file and env loading, the download script in
`--check` / `--dry-run` mode (no download), persona text,
history load across sessions, and each tool (reminders,
memory search, routing) including the untrusted-caller
refusals. No test downloads a model.
