# core/acm_bridge.py — AURA <-> ACM-twin bridge.
#
# LOCAL ONLY. This file lives in ~/workspace/aura and is NOT pushed
# to GitHub. It fits the two projects together without merging them:
#
#   ACM-twin (Rust)  = the identity and trust layer.
#     A signed Twin (Ed25519), a versioned context, a signed
#     paired-device list, private-task routing, self-resolving
#     tasks with checkpoints, and an AI gate in front of a local
#     model (acm-ai / Ollama).
#
#   AURA (Python)    = the DNA and memory layer.
#     DigitalDNA (values, goal, baseline, speech patterns),
#     ChromaDB memory, a context engine that suggests actions,
#     a social hub, and a Memorial Garden.
#
# The bridge is a translation, not a merger. AURA's DNA becomes
# Twin context entries (namespaced, versioned). A Twin manifest
# becomes AURA DNA fields. Neither side trusts the other blindly:
# this file NEVER verifies a Twin signature — Ed25519 verification
# must be done by the Rust side (acm-twin). Anything this file
# accepts from a manifest is treated as *unverified* until the
# Rust code has checked it.
#
# No new dependencies. Standard library only.

import json
import time

# AURA DNA field -> Twin context key.
DNA_TO_TWIN = {
    "current_goal": "goal.current",
    "core_values": "values.core",
    "speech_patterns": "speech.patterns",
    "baseline_hr": "health.baseline_hr",
    "mode": "twin.mode",
    "voice_model": "voice.model",
}

TWIN_TO_DNA = {v: k for k, v in DNA_TO_TWIN.items()}


def _now():
    return int(time.time())


def dna_to_twin_context(dna):
    """Translate AURA DigitalDNA into a TwinContext-shaped dict.

    Returns {"entries": {key: {"value": str, "version": int,
    "updated_at": int}}}. Versions come from dna["_twin_versions"]
    when present, so a value AURA has already sent keeps its
    version instead of restarting at 1 every time.
    """
    versions = dna.get("_twin_versions", {})
    entries = {}
    for field, key in DNA_TO_TWIN.items():
        if field not in dna or dna[field] in (None, "", [], {}):
            continue
        value = dna[field]
        if isinstance(value, (list, dict)):
            value = json.dumps(value)
        else:
            value = str(value)
        entries[key] = {
            "value": value,
            "version": int(versions.get(key, 1)),
            "updated_at": int(dna.get("last_updated", _now())),
        }
    return {"entries": entries}


def twin_context_to_dna(twin_context):
    """Translate a TwinContext-shaped dict back into AURA DNA fields.

    Returns (fields, conflicts). Fields that are JSON (lists/dicts)
    are decoded back. Values that do not map to a DNA field are
    ignored — the Twin may carry keys AURA does not understand.
    """
    fields = {}
    for key, entry in twin_context.get("entries", {}).items():
        field = TWIN_TO_DNA.get(key)
        if field is None:
            continue
        value = entry["value"]
        if field in ("core_values", "speech_patterns", "baseline_hr"):
            try:
                value = json.loads(value)
            except (ValueError, TypeError):
                pass
        fields[field] = value
    return fields, []


def merge_dna_with_twin_context(dna, twin_context):
    """Merge Twin context into AURA DNA, Twin merge rules applied.

    - Missing key: take it.
    - Higher version: take it.
    - Lower version: ignore it.
    - Same version, different value: a conflict. Keep the local
      DNA value and report the key. Never silently overwrite.

    Returns (new_dna, conflicts). The input dna is not mutated.
    """
    new_dna = dict(dna)
    versions = dict(dna.get("_twin_versions", {}))
    conflicts = []
    incoming, _ = twin_context_to_dna(twin_context)
    for field, value in incoming.items():
        key = DNA_TO_TWIN[field]
        incoming_version = int(
            twin_context["entries"][key].get("version", 1)
        )
        local_version = int(versions.get(key, 0))
        local_value = dna.get(field)
        if local_value is None or local_value in ("", [], {}):
            new_dna[field] = value
            versions[key] = incoming_version
        elif incoming_version > local_version:
            new_dna[field] = value
            versions[key] = incoming_version
        elif incoming_version == local_version and value != local_value:
            conflicts.append(key)
        # Lower version: ignore.
    new_dna["_twin_versions"] = versions
    new_dna["last_updated"] = _now()
    return new_dna, conflicts


def bump_dna_version(dna, field):
    """Bump the Twin version for one DNA field after AURA changes it,
    so the next merge knows AURA's copy is newer."""
    new_dna = dict(dna)
    versions = dict(dna.get("_twin_versions", {}))
    key = DNA_TO_TWIN.get(field)
    if key:
        versions[key] = int(versions.get(key, 0)) + 1
    new_dna["_twin_versions"] = versions
    return new_dna


def twin_manifest_summary(manifest):
    """Summarise a Twin manifest for AURA, without verifying it.

    Returns twin_id, display name, paired-device count and labels.
    The signature is NOT checked here — call this only after the
    Rust side has verified the manifest, or treat the result as
    unverified.
    """
    profile = manifest.get("profile", {})
    devices = manifest.get("devices", [])
    return {
        "twin_id": manifest.get("twin_id"),
        "display_name": profile.get("display_name", "You"),
        "profile_version": profile.get("version"),
        "paired_devices": [
            {"device_id": d.get("device_id"), "trust": d.get("trust"),
             "label": d.get("label")}
            for d in devices
        ],
        "paired_count": len(devices),
        "verified_here": False,
    }


def ai_task_for_aura(prompt, sensitivity="Private", kind="Generate",
                     task_id=None):
    """Build an acm-ai AiTask-shaped dict for an AURA prompt.

    Sensitivity defaults to Private: an AURA prompt carries your
    DNA, so it only ever goes to a paired device. Pass "Public"
    only for a prompt with nothing personal in it.
    """
    return {
        "id": task_id or f"aura-ai-{int(time.time())}",
        "prompt": prompt,
        "sensitivity": sensitivity,
        "kind": kind,
        "model": None,
    }


def aura_heartbeat_is_alive(last_heartbeat, now=None, window_secs=300):
    """AURA's /heartbeat rule, shared with the Twin's self-resolve
    logic: a device is alive if it checked in within the window.
    A dead device's task is resumed elsewhere, not waited on."""
    now = now or time.time()
    return (now - last_heartbeat) < window_secs
