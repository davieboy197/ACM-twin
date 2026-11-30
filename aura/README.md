# 🌟 AURA - Your Digital Twin

**Your presence, amplified. Your legacy, preserved.**

## What is AURA?

AURA is a privacy-first, offline AI system that:
- Learns from your digital life (with your permission)
- Helps you make better decisions in real-time
- Creates a living memorial for your loved ones after you pass
- Connects with other AURA twins in a beautiful 3D social space

## Project structure

```
~/aura/
├── server.py                  # Main AURA server (Flask, port 3000)
├── core/
│   ├── digital_dna.py         # DigitalDNA — your values, goals, baselines
│   └── context_engine.py      # suggest_action — one real-world suggestion
├── memory/
│   └── chroma_db.py           # ChromaDB memory, Ollama embeddings
├── social_hub/
│   ├── hub.py                 # Social hub (Flask-SocketIO, port 5000)
│   ├── memorial_garden.py     # Memorial Garden
│   ├── p2p/
│   │   └── signaling_server.py # WebRTC signalling (port 8443)
│   └── static/
│       ├── index.html         # 3D social hub
│       └── memorial.html      # Memorial Garden
├── user_data/                 # Your data — created at install time
├── aura_config.json           # Settings (social hub off by default)
├── requirements.txt
└── install.sh
```

## Quick Start

```bash
# 1. Run the installer
chmod +x install.sh
./install.sh

# 2. Start AURA
source venv/bin/activate
python server.py

# 3. Open in browser
open http://aura.local:3000
```

The installer pulls the local models (`llama3:8b-instruct-q4_K_M` for
chat and suggestions, `nomic-embed-text` for memory embeddings),
creates a Python virtual environment, installs the dependencies
listed in `requirements.txt`, and adds `127.0.0.1 aura.local` to
`/etc/hosts` so the twin is reachable at `http://aura.local:3000`.

## How to run it

- **Main server** — `python server.py`. Serves the twin on port 3000:
  - `POST /context` — send context (location, heart rate, …); the
    DigitalDNA is updated and one suggestion is returned.
  - `POST /memory` — add a memory (`text`, optional `tags`).
  - `POST /chat` — ask the twin a question; it answers using
    retrieved memories and the local model.
  - `GET` / `POST /config` — read or save `aura_config.json`.
  - `GET /heartbeat` — `{"alive": true}` if context arrived in
    the last 5 minutes.
- **Social hub** — `python social_hub/hub.py` (port 5000). A 3D
  space where twins can connect. Joining is denied unless
  `allow_social_hub` is set to `true` in `aura_config.json`
  (it is `false` by default).
- **Signalling server** — `python social_hub/p2p/signaling_server.py`
  (port 8443). WebRTC signalling for twin-to-twin rooms; rooms
  are cleaned up after 5 minutes.
- **Memorial Garden** — `/social_hub/memorial` in the hub. A quiet
  3D space for the twins of loved ones who have passed, as described
  in the project introduction.

## Privacy

All data stays on your machine. No internet is required after
setup. The models run locally through Ollama, memories are stored
locally in ChromaDB under `user_data/`, and the social hub is off
unless you turn it on. Location is geofence-only by default, and
`auto_delete_after_years` is set to 5 in `aura_config.json`.

## Fitting with ACM-twin (local only)

AURA is the DNA and memory layer; ACM-twin (Rust) is the identity
and trust layer. They fit together here, in this workspace only —
nothing about the fit has been pushed to GitHub.

- `core/acm_bridge.py` translates AURA's DigitalDNA into Twin
  context entries (`goal.current`, `values.core`, and so on) and
  back, using the Twin's merge rules: newer version wins, a
  same-version clash is reported, never silently overwritten.
- AURA's chat prompts become `acm-ai` tasks, Private by default,
  so a prompt carrying your DNA only goes to a paired device.
- AURA's heartbeat is the liveness signal the Twin's
  self-resolving loop needs: a device that stops checking in is
  treated as dead, and its task resumes elsewhere.

Full write-up, including what is *not* fitted yet, in
`ACM_AURA_FIT.md`.
