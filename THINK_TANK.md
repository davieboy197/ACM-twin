# Think Tank — All Five

Written 30 November 2026, for David. All five ideas from the
GitHub trending check, worked through the same way ACM-twin was:
narrow slice first, honest limits, no world-changing claims until
a small prototype proves something.

The pattern in every one: take what ACM-twin already does — a
signed Twin, private routing, self-resolving tasks with
checkpoints — and point it at a new problem. None of them start
from zero.

---

## 1. Twin Memory

**The problem, unseen:** an AI agent forgets everything when its
device dies, or when you move to another device. Its memory lives
in one place, in one app, and it does not travel with you. When
the device sleeps mid-thought, the memory is stranded with it —
the same stranded-task problem ACM-twin already solves, but for
memory instead of compute.

**What exists:** Mem0 (61k stars) is a universal memory layer for
agents, but it is a cloud service with a local option, not an
identity. Khoj (38k stars) is a personal "second brain", but its
memory is tied to its own app. Neither one is a signed identity
that moves between your own devices, and neither self-resolves
when a device dies.

**The narrow slice (Phase 0, 2–3 weeks):**
- A `MemoryEntry` — key, value, version, device that wrote it,
  signed by the Twin.
- A versioned memory store in Rust, reusing `TwinContext`'s merge
  rules: same-version different-value is a conflict, reported,
  never silently overwritten.
- A checkpoint: memory writes are journaled, so a device that
  dies mid-write replays the journal on wake-up instead of
  losing the last entry.
- Tests: merge invariants (property tests, like ACM-twin),
  journal replay after a simulated kill, private memory never
  syncs to an untrusted device.

**What it does NOT do yet:** no vector search, no embeddings, no
RAG. That is Phase 2, and only if the Phase 0 store proves useful.
No FHE, no ZK.

**Who would use it:** people running a personal agent on more
than one device — laptop + phone + Pi — who are tired of the
agent forgetting what it learned on the other device.

**The hard part:** merge. Two devices editing the same memory at
the same version for weeks is the same problem as context merge,
only with more at stake. Highest-version-wins is not enough
forever.

**First question to answer:** is memory that moves with the Twin
actually better than memory that lives in one app? Build the
store, use it yourself for a week across two devices, and see if
you miss it when it is gone.

---

## 2. ACM + Mesh LLM, Private Edition

**The problem, unseen:** Mesh LLM pools GPUs across machines into
one OpenAI-compatible API — ~3,979 stars, Rust, created February
2026. It is the best distributed inference project out there.
But its own docs say an unpublished mesh is not access-controlled
by default, and a peer that serves your request reads your prompt.
Private work has nowhere to hide. There is no identity, no
"this prompt may only go to a device I have paired".

**What exists:** Mesh LLM (inference, no identity), exo
(distributed inference on Apple silicon), TentaFlow (local model
deployment with fallback). None of them route by *who* may see
the prompt, only by *what* can run it fastest.

**The narrow slice (Phase 0, 2–3 weeks):**
- Do not rebuild Mesh LLM. Use it as the engine.
- Put ACM-twin in front of it as a gate: a prompt tagged
  `private` is only sent to a node whose device is in the Twin's
  signed paired-device list. A prompt tagged `public` can go
  anywhere.
- One test that proves it: a private prompt, a stronger
  untrusted node in the mesh, and the gate refusing it — the
  same invariant ACM-twin already proves for tasks, now for
  prompts.
- A one-page doc: "Mesh LLM, but private work never leaves a
  paired device."

**What it does NOT do yet:** no model splitting, no layer
routing, no changes to Mesh LLM itself. That is their code, not
ours. We are the gate, not the engine.

**Who would use it:** homelab owners with several GPU machines
who already run Mesh LLM, and small teams who cannot send client
prompts to a stranger's node.

**The hard part:** trust. A node can *claim* to be paired. The
gate is only as good as the pairing, and pairing is where most
projects get stuck — the same caveat as ACM-twin Phase 1.

**First question to answer:** will Mesh LLM accept a gate in
front of it, or does its routing fight you? Try one private
prompt through a two-node mesh and watch what actually happens.

---

## 3. Home Mesh Storage

**The problem, unseen:** most houses have around 8 devices that
could become extra storage — phones, laptops, a Pi, an old
tablet — and most of them sit 40% dormant. Your files live in
one place, usually a cloud you do not own, and when that place
dies or that account is locked, the files are stranded. The
storage version of the stranded-task problem.

**What exists:** Syncthing (sync, no identity, no self-healing
sharding), IPFS (distributed, but public by default and slow for
a household), Nextcloud (a server, not a mesh). None of them
shard a file across your own devices, signed by your Twin, and
rebuild it on their own when one device dies.

**The narrow slice (Phase 0, 3–4 weeks):**
- Split one file into 3 shards, any 2 of which rebuild it
  (2-of-3 erasure coding, or simply 3 copies to start — copies
  first, coding later).
- Each shard is encrypted, signed by the Twin, and stored on a
  different paired device.
- A health check: if a device holding a shard dies, the mesh
  rebuilds that shard on another paired device, on its own —
  the self-resolving loop, for storage.
- Tests: lose one device, file still rebuilds; lose two
  devices with 2-of-3, file still rebuilds; an untrusted device
  holding a shard cannot read it.

**What it does NOT do yet:** no big files, no streaming, no
deduplication, no versioning. One file, three shards, rebuild.
No FHE, no ZK.

**Who would use it:** homelab / self-hosting people first, then
anyone who wants a backup that is not a cloud subscription and
not a single hard drive.

**The hard part:** a phone that is only sometimes on the Wi-Fi
is a terrible storage node. The mesh has to know which devices
are reliable enough to hold a shard, and which are only good
for a copy that can be lost. That reliability score is the
whole project, really.

**First question to answer:** how much storage do your own 8
devices actually have free, and how often are they actually
on? Measure that for a week before writing a line of sharding
code — if the answer is "not much, not often", the project is
a backup tool, not a storage mesh.

---

## 4. A Twin Skill

**The problem, unseen:** agent skills are the hottest thing on
GitHub this week — a research skill gained +4,527 stars in a
week, an FFmpeg skill +2,805. But every skill assumes the agent
is one brain in one place. There is no skill that lets a coding
agent *use a Twin* — check a signed identity, route a private
task to a paired device, or resume a task that died. The skills
are clever, the identity underneath them is missing.

**What exists:** the Agent Skills open standard, Google's Stitch
skills, and dozens of independent skills for research, video,
and design. None of them carry an identity, a paired-device
list, or a checkpoint.

**The narrow slice (Phase 0, 1–2 weeks — the quickest of the five):**
- One skill file, following the Agent Skills standard:
  `SKILL.md` + a small Rust CLI that wraps `acm-twin`.
- Three tools the agent can call: `twin-verify` (is this
  manifest signed by the Twin?), `twin-route` (where may this
  private task go?), `twin-resume` (what is the checkpoint for
  this task?).
- A worked example: a coding agent asks the Twin where to run
  a private task, gets "laptop, not stranger", and runs it there.
- Tests: the skill's answers match the Rust tests — the same
  invariants, surfaced to an agent.

**What it does NOT do yet:** no new Rust code of substance.
This is a wrapper and a document, not a new system. That is
the point — it is fast, and it rides the trend instead of
fighting it.

**Who would use it:** anyone running Claude Code, Codex, or
another coding agent who also runs ACM-twin, and researchers
who want to see a Twin used by an agent rather than by a human.

**The hard part:** the skill standard moves fast, and a skill
that is wrong about the standard is worse than no skill. Keep
it to the three tools above and do not invent new fields.

**First question to answer:** does the Agent Skills standard
actually let a skill call an external CLI, or does it expect
everything in the prompt? Read the standard first, write the
skill second.

---

## 5. Dormant Harvester

**The problem, unseen:** your own brainstorming, 30 November:
most people's devices are only used about 60% of the time,
leaving them dormant for 40%. Across a street, a town, a
country, that is a huge amount of idle compute — and nobody
harvests it, because waking a device up, giving it one small
task, and putting it back to sleep without breaking anything
is fiddly, unglamorous work. FractalWorkspace is already doing
federated learning on spare mobile compute, but it is federated
learning — one workload, not "one small task, any task".

**What exists:** FractalWorkspace (federated learning on spare
mobile compute, data stays on-device), BOINC (volunteer
computing, but centralised and not personal), TentaFlow
(fallback to a bigger device, not waking a sleeping one).
None of them is "wake my sleeping Pi, run this one 30-second
job, put it back to sleep, and prove it did not leak".

**The narrow slice (Phase 0, 2–3 weeks):**
- A tiny daemon on one device (a Pi is ideal) that watches
  for sleeping paired devices on the LAN.
- A queue of one kind of small task only — start with
  one: e.g. "summarise this text file" or "run this test
  suite". One workload, not any workload.
- Wake-on-LAN, run the task, checkpoint it, put the device
  back to sleep. If the device does not wake, or dies
  mid-task, the self-resolving loop re-routes it — the code
  for that already exists in ACM-twin.
- A log, in plain English: what woke, what ran, how long,
  how much battery it cost. That log is the Phase 3
  benchmark, started early.

**What it does NOT do yet:** no waking devices over the
internet (LAN only), no paying strangers for compute, no
general-purpose scheduling. One house, one queue, one
workload.

**Who would use it:** homelab people first — the same people
who already own a Pi and a spare laptop — then anyone with a
house full of devices they already own.

**The hard part:** waking a device reliably, and knowing
whether it is actually cheaper (in time and battery) to wake
it than to just run the task locally. If waking costs more
than it saves, the harvester is a toy. Measure that from day
one, honestly.

**First question to answer:** can you wake your own Pi from
sleep, run one command, and put it back to sleep, reliably,
ten times in a row? If not, fix that before building the
queue.

---

## The order, if you do them in turn

1. **Twin Skill** — fastest, 1–2 weeks, rides the trend, reuses
   everything you already have.
2. **Twin Memory** — deepest, builds directly on the Twin and
   the checkpoint work.
3. **Mesh LLM Private Edition** — best pitch in one line, but
   depends on someone else's project cooperating.
4. **Dormant Harvester** — your original 40% idea, but prove
   the wake-up first.
5. **Home Mesh Storage** — biggest, measure your own devices
   for a week before writing the sharding code.

## What not to do

- Do not start all five at once. One narrow slice, prove it,
  then the next. ACM-twin worked because Phase 0 was small.
- Do not claim any of these is a world first until a
  researcher has tried to break the claim and failed — the
  same rule as ACM-twin.
- Do not put your name, job, or location in any public file
  for any of them. Same privacy rule as ACM-twin.
