//! Wire the real Twin into the MCP server (`acm-ai::mcp`).
//!
//! The MCP server in `acm-ai` cannot verify signatures itself — that
//! crate has no Ed25519 dependency, by design. It therefore exposes
//! two seams: a [`McpMemoryStore`] trait and an
//! [`AttestationVerifier`] trait, with an unsigned in-memory store
//! and a refusing verifier as defaults. This module closes both
//! seams with the real Twin:
//!
//! - [`TwinMemoryAdapter`] — a `McpMemoryStore` over the signed
//!   [`TwinMemoryStore`]. Writes are signed by the Twin key, so
//!   entries read back through MCP are real signed entries that
//!   verify against the Twin. The privacy rules are enforced
//!   twice: once by the server's gate, once here.
//! - [`TwinAttestationVerifier`] — an `AttestationVerifier` over
//!   [`verify_attestation`]. A presented attestation is accepted
//!   only if the full check passes: known method, owner ==
//!   attester, paired device, not revoked, unexpired, and a valid
//!   Ed25519 signature by the attester Twin.
//!
//! [`wired_server`] builds an [`McpServer`] with both adapters
//! fitted. `node mcp-serve` (in `node.rs`) runs it over stdio.
//!
//! Honest limits, stated here so they are not discovered later:
//! - The store this module wraps is the node's plain Twin Memory
//!   store (`twin-memory.json`). The MCP server never sees the
//!   Loro CRDT sync path; memory written over MCP lands in the
//!   plain store, like any other local write.
//! - The verifier checks expiry against the wall clock at the
//!   moment of the call, not the server's deterministic `now_secs`
//!   — the trait has no time parameter. The server's structural
//!   checks (method, owner, paired, revoked, expiry window) still
//!   run first, against `now_secs`.
//! - A signature proves the attester Twin signed the claim, not
//!   that the owner was really in the room. That part is the OS
//!   biometric gate on the capturing device, which this sandbox
//!   cannot run.

use acm_ai::mcp::{
    AttestationClaim, AttestationVerifier, McpError, McpMemoryStore, McpServer, MemoryRecord,
};
use acm_core::{DeviceId, KnownDevice, TrustLevel};
use acm_twin::attestation::{verify_attestation, Attestation};
use acm_twin::{PairedDevice, TwinId, TwinIdentity, TwinMemoryStore};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

/// A [`McpMemoryStore`] over the signed [`TwinMemoryStore`].
///
/// The store is shared (`Rc<RefCell<..>>`) so the caller keeps a
/// handle on it after the server is built — e.g. to save it to
/// disk, or to check in a test that a write landed as a signed
/// entry. The Twin identity is shared the same way: writes are
/// signed by the Twin key.
pub struct TwinMemoryAdapter {
    identity: Rc<TwinIdentity>,
    store: Rc<RefCell<TwinMemoryStore>>,
}

impl TwinMemoryAdapter {
    pub fn new(identity: Rc<TwinIdentity>, store: Rc<RefCell<TwinMemoryStore>>) -> Self {
        Self { identity, store }
    }
}

impl McpMemoryStore for TwinMemoryAdapter {
    fn read(&self, key: &str, caller_trust: TrustLevel) -> Result<Option<MemoryRecord>, McpError> {
        let store = self.store.borrow();
        match store.get(key) {
            None => Ok(None),
            // A private entry read by an untrusted caller is
            // indistinguishable from a missing key: no leak, not
            // even to confirm the key exists. The server's gate
            // enforces this too; this is the second layer.
            Some(entry) if entry.private && caller_trust == TrustLevel::Untrusted => Ok(None),
            Some(entry) => Ok(Some(MemoryRecord {
                key: entry.key.clone(),
                value: entry.value.clone(),
                version: entry.version,
                private: entry.private,
                device_id: entry.device_id.clone(),
            })),
        }
    }

    fn write(
        &mut self,
        key: &str,
        value: &str,
        private: bool,
        caller_trust: TrustLevel,
        device_id: &DeviceId,
    ) -> Result<MemoryRecord, McpError> {
        // Second layer behind the server's gate: a private write
        // from an untrusted caller never reaches the store.
        if private && caller_trust == TrustLevel::Untrusted {
            return Err(McpError::Gate(
                "private memory write refused for an untrusted caller".to_string(),
            ));
        }
        let mut store = self.store.borrow_mut();
        let entry = store
            .set(&self.identity, key, value, private, device_id)
            .map_err(|e| McpError::InvalidArguments(format!("twin memory write failed: {e}")))?;
        Ok(MemoryRecord {
            key: entry.key.clone(),
            value: entry.value.clone(),
            version: entry.version,
            private: entry.private,
            device_id: entry.device_id.clone(),
        })
    }
}

/// An [`AttestationVerifier`] over
/// [`acm_twin::attestation::verify_attestation`].
///
/// The paired-device list and revoked Twin ids are fixed when
/// the verifier is built. The caller is responsible for keeping
/// them current — e.g. rebuilding the server after a pairing or
/// a revocation.
pub struct TwinAttestationVerifier {
    paired_devices: Vec<PairedDevice>,
    revoked_twin_ids: Vec<TwinId>,
}

impl TwinAttestationVerifier {
    pub fn new(paired_devices: Vec<PairedDevice>, revoked_twin_ids: Vec<TwinId>) -> Self {
        Self {
            paired_devices,
            revoked_twin_ids,
        }
    }
}

impl AttestationVerifier for TwinAttestationVerifier {
    fn verify_signature(&self, claim: &AttestationClaim) -> Result<(), McpError> {
        let attestation = Attestation {
            attester: TwinId(claim.attester.clone()),
            owner: TwinId(claim.owner.clone()),
            issued_at: claim.issued_at,
            expires_at: claim.expires_at,
            method: claim.method.clone(),
            device_id: DeviceId(claim.device_id.clone()),
            peer_endpoint_id: claim.peer_endpoint_id.clone(),
            transport: claim.transport.clone(),
            signature: claim.signature.clone(),
        };
        // The trait carries no time parameter, so expiry is
        // checked against the wall clock here. The server's own
        // structural checks already ran against its `now_secs`.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        verify_attestation(
            &attestation,
            &self.paired_devices,
            &self.revoked_twin_ids,
            now,
        )
        .map_err(|e| McpError::Attestation(format!("attestation rejected: {e}")))
    }
}

/// Build an [`McpServer`] for this Twin with the real signed
/// memory store and the real attestation verifier fitted.
///
/// `devices` is the server's paired-device list for the Twin
/// gate (device ids, not Twin ids). `paired_devices` is the
/// Twin manifest's paired-device list, used by the attestation
/// verifier. `revoked_twin_ids` are the Twin ids revoked in the
/// store — they are refused by both the verifier and the server.
#[allow(clippy::too_many_arguments)]
pub fn wired_server(
    twin_id: &str,
    devices: Vec<KnownDevice>,
    identity: Rc<TwinIdentity>,
    store: Rc<RefCell<TwinMemoryStore>>,
    paired_devices: Vec<PairedDevice>,
    revoked_twin_ids: Vec<TwinId>,
) -> McpServer {
    let adapter = TwinMemoryAdapter::new(Rc::clone(&identity), Rc::clone(&store));
    let verifier = TwinAttestationVerifier::new(paired_devices, revoked_twin_ids.clone());
    McpServer::new(twin_id, devices)
        .with_memory_store(Box::new(adapter))
        .with_attestation_verifier(Box::new(verifier))
        .with_revoked_twin_ids(revoked_twin_ids.iter().map(|t| t.0.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::{Capability, DeviceIdentity};
    use acm_twin::attestation::{issue_attestation, LocalOwnerCheck, Proximity};
    use serde_json::{json, Value};

    fn capability() -> Capability {
        Capability {
            device_name: "laptop".into(),
            cpu_cores: 8,
            ram_gb: 16.0,
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        }
    }

    fn proof(identity: &DeviceIdentity) -> Value {
        let signed = identity.sign_capability(capability()).unwrap();
        serde_json::to_value(&signed).unwrap()
    }

    fn request(id: i64, method: &str, params: Value) -> String {
        serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap()
    }

    /// A wired server plus the handles the test needs: the shared
    /// store, the Twin, and the paired laptop's device identity.
    /// The laptop is paired (gate: Paired) and is in the Twin
    /// manifest's paired-device list (attestation: paired).
    /// Time is the wall clock throughout: the verifier checks
    /// expiry against it, so the tests must too.
    fn wired() -> (
        McpServer,
        Rc<RefCell<TwinMemoryStore>>,
        Rc<TwinIdentity>,
        DeviceIdentity,
    ) {
        let twin = Rc::new(TwinIdentity::generate());
        let device = DeviceIdentity::generate();
        let store = Rc::new(RefCell::new(TwinMemoryStore::new(&twin)));
        let devices = vec![KnownDevice {
            id: device.device_id(),
            trust: TrustLevel::Paired,
            capability: capability(),
        }];
        let paired = vec![PairedDevice::new(
            device.device_id(),
            TrustLevel::Paired,
            "laptop",
        )];
        let server = wired_server(
            &twin.twin_id().0,
            devices,
            Rc::clone(&twin),
            Rc::clone(&store),
            paired,
            vec![],
        );
        (server, store, twin, device)
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn initialize(server: &mut McpServer) {
        let line = request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "0.1.0"},
            }),
        );
        let reply = server.handle_line(&line, now_secs()).unwrap();
        assert!(reply.contains("2025-06-18"), "{reply}");
    }

    fn call(server: &mut McpServer, id: i64, name: &str, arguments: Value, proof: &Value) -> Value {
        let line = request(
            id,
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
                "_meta": {"twin_identity": proof},
            }),
        );
        let reply = server.handle_line(&line, now_secs()).unwrap();
        serde_json::from_str(&reply).unwrap()
    }

    #[test]
    fn memory_write_lands_as_signed_entry() {
        let (mut server, store, twin, device) = wired();
        initialize(&mut server);
        let p = proof(&device);
        let out = call(
            &mut server,
            2,
            "twin_memory_write",
            json!({"key": "fact.colour", "value": "blue", "private": true}),
            &p,
        );
        assert!(
            out["result"]["structuredContent"]["value"] == "blue",
            "{out}"
        );
        // The entry in the shared store is a real signed entry.
        let stored = store.borrow().get("fact.colour").unwrap().clone();
        assert_eq!(stored.value, "blue");
        assert!(stored.private);
        assert!(stored.verify(&twin.verifying_key()).is_ok());
        // And it reads back through MCP.
        let read = call(
            &mut server,
            3,
            "twin_memory_read",
            json!({"key": "fact.colour"}),
            &p,
        );
        assert!(
            read["result"]["structuredContent"]["value"] == "blue",
            "{read}"
        );
    }

    #[test]
    fn private_write_from_untrusted_caller_stores_nothing() {
        let (mut server, store, _twin, _device) = wired();
        initialize(&mut server);
        // A stranger: valid signature, but not in the paired list.
        let stranger = DeviceIdentity::generate();
        let p = proof(&stranger);
        let out = call(
            &mut server,
            2,
            "twin_memory_write",
            json!({"key": "fact.secret", "value": "hidden", "private": true}),
            &p,
        );
        // The gate refuses the call before the tool runs.
        assert!(out.get("error").is_some(), "{out}");
        assert!(store.borrow().get("fact.secret").is_none());
        // A private read by the stranger also finds nothing: the
        // tool reports not-found, identical to a missing key.
        let read = call(
            &mut server,
            3,
            "twin_memory_read",
            json!({"key": "fact.secret"}),
            &p,
        );
        assert!(
            read["result"]["isError"] == true || read.get("error").is_some(),
            "{read}"
        );
    }

    #[test]
    fn attestation_accepted_with_real_signature() {
        let (mut server, _store, twin, device) = wired();
        initialize(&mut server);
        let p = proof(&device);
        let now = now_secs();
        let check = LocalOwnerCheck::new("os-biometric", now);
        let proximity = Proximity::new(device.device_id(), &twin.twin_id().0, "iroh");
        let att = issue_attestation(&twin, &twin.twin_id(), &check, &proximity, now, 300).unwrap();
        let att_json = serde_json::to_value(&att).unwrap();
        // The claim the MCP tool takes: the attestation plus the
        // signature as bytes. `issue_attestation` signs over the
        // same fields the verifier checks.
        let out = call(
            &mut server,
            2,
            "twin_attest_presence",
            json!({"attestation": att_json}),
            &p,
        );
        assert!(
            out["result"]["structuredContent"]["accepted"] == true,
            "{out}"
        );
        assert!(
            out["result"]["structuredContent"]["signature_verified"] == true,
            "{out}"
        );
    }

    #[test]
    fn attestation_with_tampered_signature_rejected() {
        let (mut server, _store, twin, device) = wired();
        initialize(&mut server);
        let p = proof(&device);
        let now = now_secs();
        let check = LocalOwnerCheck::new("os-biometric", now);
        let proximity = Proximity::new(device.device_id(), &twin.twin_id().0, "iroh");
        let mut att =
            issue_attestation(&twin, &twin.twin_id(), &check, &proximity, now, 300).unwrap();
        att.signature[0] ^= 0xff;
        let att_json = serde_json::to_value(&att).unwrap();
        let out = call(
            &mut server,
            2,
            "twin_attest_presence",
            json!({"attestation": att_json}),
            &p,
        );
        // Rejected, as a tool error (isError), not a crash.
        assert!(
            out["result"]["isError"] == true || out.get("error").is_some(),
            "{out}"
        );
    }
}
