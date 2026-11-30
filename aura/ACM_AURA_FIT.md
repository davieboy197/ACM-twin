# How AURA and ACM-twin fit together

Part of the ACM-twin monorepo since 30 November 2026.

AURA is a DNA digital footprint that follows you from device
to device. ACM-twin is a signed Cognitive Twin that does the
same thing from the identity side. They are two halves of one
idea, built in two languages. This is how they fit.

## The one-line fit

**ACM-twin is who you are and who you trust. AURA is what you
know and remember.**

- ACM-twin (Rust) decides *identity, trust and routing*: is this
  really your Twin, is this device paired, may this private task
  go there, and what happens when a device dies mid-task.
- AURA (Python) decides *DNA, memory and action*: what are your
  values and goals, what do you remember, what should you do
  next given where you are and how stressed you are.

Neither one replaces the other. The Twin without DNA is an
empty identity. DNA without a Twin is a profile anyone can copy.

## The mapping, piece by piece

| AURA (Python) | ACM-twin (Rust) | How they fit |
|---|---|---|
| `DigitalDNA` — values, goal, baseline heart rate, speech patterns, voice model, mode | `TwinContext` + `TwinProfile` — versioned context entries, profile | DNA fields translate to namespaced Twin context keys: `goal.current`, `values.core`, `speech.patterns`, `health.baseline_hr`, `twin.mode`, `voice.model`. See `core/acm_bridge.py`. |
| `DigitalDNA.last_updated` | `ContextEntry.version` + `updated_at` | AURA only has a last-updated time; the Twin has a version per key. The bridge keeps versions in `dna["_twin_versions"]`, so AURA's copy does not restart at version 1 on every sync. |
| `memory/chroma_db.py` — ChromaDB + Ollama embeddings | `acm-ai` — `generate` / `embed`, Ollama backend | AURA's memory *is* the Twin Memory idea from `THINK_TANK.md`. Same Ollama embedding model (`nomic-embed-text`), same rule: a private memory is embedded and stored only on a paired device. `acm-ai`'s `embed` is the gate; ChromaDB is the store. |
| `server.py /chat` — Ollama `llama3:8b-instruct-q4_K_M` | `acm-ai` — `OllamaBackend`, `AiTask` | AURA's chat prompt is an `AiTask`. Build it with `ai_task_for_aura()` — sensitivity defaults to Private, because an AURA prompt carries your DNA. The Twin routes it *before* the prompt is sent. |
| `server.py /heartbeat` — alive if checked in within 300s | `acm-core/self_resolve.rs` — device died mid-task, resume elsewhere, give up after 3 | Same rule, same window. AURA's heartbeat *is* the liveness signal the self-resolving loop needs: a device that stops checking in is treated as dead, its task resumes on a paired device, and a private task is held, not leaked. |
| `core/context_engine.py` — `suggest_action` | `acm-core/task.rs` — `route_task` | The context engine decides *what* to suggest; the Twin decides *where* that suggestion may be computed. A suggestion built from your DNA is a private task, so it only runs on a paired device. |
| `social_hub/hub.py` + `p2p/signaling_server.py` — twins meeting in a 3D space | `acm-net` — mDNS discovery + pairing (6-digit code, signed handshake) | The social hub is *who* you meet; `acm-net` is *how* you know it is really them. A twin joining the hub should present a signed Twin manifest; the hub should only show twins whose manifest the Rust side has verified. The hub as written does not do this yet — that is the next step, not a claim that it does. |
| `social_hub/memorial_garden.py` — a twin that lives on after you | `acm-twin` — recovery key reissue | The Memorial Garden is the human side of recovery: a twin that outlives its person. The Twin's recovery key is the technical side: it reissues a new Twin after the main key is lost. They belong together — the garden needs a rule for who may enable memorial mode, and the recovery key is the only credential that should be able to do it. That rule is not written yet. |
| `aura_config.json` — `allow_social_hub: false`, `location_precision: geofence_only`, `auto_delete_after_years: 5` | Twin trust levels — `Untrusted` / `Paired` / `PairedWithEnclave` | AURA's config is the user's *policy*; the Twin's trust levels are the *enforcement*. `allow_social_hub: false` should mean the Twin refuses to advertise itself for social discovery. That wiring is not written yet. |

## The bridge code

`core/acm_bridge.py` (standard library only, no new deps):

- `dna_to_twin_context(dna)` — DNA → Twin context entries.
- `twin_context_to_dna(twin_context)` — Twin context → DNA fields.
- `merge_dna_with_twin_context(dna, twin_context)` — Twin merge
  rules applied to DNA: newer version wins, same-version
  different-value is a conflict (kept local, reported, never
  silently overwritten).
- `bump_dna_version(dna, field)` — bump a field's version after
  AURA changes it.
- `twin_manifest_summary(manifest)` — twin ID, display name,
  paired devices. **Does not verify the signature** — verification
  must be done by the Rust side. Anything from a manifest is
  unverified until Rust has checked it.
- `ai_task_for_aura(prompt, ...)` — build an `AiTask` for an AURA
  prompt, Private by default.
- `aura_heartbeat_is_alive(last, ...)` — the 300-second liveness
  rule, shared with self-resolution.

## What is NOT fitted yet (honest list)

1. **No live sync.** The bridge translates shapes; it does not
   run a server, move a file, or talk to the Rust code. A real
   sync would be: AURA writes its DNA as Twin context JSON, the
   Rust side signs it into a manifest, the manifest travels to
   the other device, AURA on the other side merges it.
2. **No signature verification in Python.** Deliberately. Ed25519
   verification belongs in Rust (`acm-twin`). Python only ever
   *summarises* a manifest.
3. **The social hub does not check Twin manifests yet.** Any twin
   can join as written. Do not present the hub as verified.
4. **Memorial mode has no authorisation rule yet.** Anyone who
   can call `enable_memorial_mode` can enable it. The recovery
   key should be the gate, but that is not wired up.
5. **AURA's config policy is not enforced by the Twin yet.**
   `allow_social_hub: false` is a setting, not a guarantee.

## The order, if you build the fit for real

1. Live DNA ↔ Twin context sync on one machine (bridge + a
   small script, no network).
2. AURA chat through `acm-ai` — private prompts routed by the
   Twin, using the Ollama backend you already have in both.
3. Hub joins gated on a verified Twin manifest.
4. Memorial mode gated on the recovery key.
5. Config policy enforced by the Twin (social hub off means the
   Twin does not advertise).

## What stays separate

- ACM-twin stays Rust, public on GitHub, a seed for thought.
- AURA stays Python, here only, not published.
- No personal details in either public file. AURA's config name
  stays "You". The bridge carries no name, job, location or
  family — DNA fields are values, goals and patterns, not identity.
