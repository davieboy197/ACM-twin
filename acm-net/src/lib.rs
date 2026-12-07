//! Phase 1 networking: discovery and pairing.
//!
//! Integrated from:
//! - **exo** (exo-explore/exo): Rust networking via rust-libp2p, with
//!   mDNS for local peer discovery. We use the lighter `mdns-sd` crate
//!   directly here, for the same discovery pattern without the full
//!   libp2p stack — Phase 1 is two devices on a LAN, not a global mesh.
//! - **TentaFlow**: nodes find each other automatically over LAN
//!   discovery, then pair with a 6-digit PIN and Ed25519 verification.
//! - **OpenDrop**: mDNS discovery + 6-digit pairing code, both sides
//!   confirm.
//!
//! This crate does discovery and pairing only. It does not run tasks
//! and does not move a Twin — that is Phase 2, on top of a paired,
//! handshaken connection.

use acm_core::{DeviceIdentity, PairingCode, PairingError, SignedHandshake};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::IpAddr;
use std::time::Duration;
use thiserror::Error;

pub mod transport;

pub use transport::{
    peer_addr, FramedChannel, IrohTransport, TransportError, ACM_ALPN, MAX_FRAME_BYTES,
};

/// Re-exported so binaries can name the endpoint id type without
/// depending on iroh directly.
pub use iroh::EndpointId;

pub const ACM_SERVICE_TYPE: &str = "_acm-twin._tcp.local.";

#[derive(Debug, Error)]
pub enum NetError {
    #[error("mDNS error: {0}")]
    Mdns(#[from] mdns_sd::Error),
    #[error("pairing failed: {0}")]
    Pairing(#[from] PairingError),
}

/// Advertise this device on the LAN as an ACM Twin node.
pub fn register_twin_service(
    daemon: &ServiceDaemon,
    device_id: &str,
    port: u16,
) -> Result<ServiceInfo, NetError> {
    let host_ipv4 = local_ip().unwrap_or_else(|| "127.0.0.1".parse().unwrap());
    let mut properties = HashMap::new();
    properties.insert("device_id".to_string(), device_id.to_string());
    let info = ServiceInfo::new(
        ACM_SERVICE_TYPE,
        device_id,
        &format!("{device_id}.local."),
        host_ipv4,
        port,
        properties,
    )?;
    daemon.register(info.clone())?;
    Ok(info)
}

fn local_ip() -> Option<IpAddr> {
    // Best-effort LAN address: use the address the OS would use to
    // reach the internet, without sending anything.
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// Browse the LAN for ACM Twin nodes for `timeout`, returning the
/// instance names that resolved.
pub fn discover_twins(daemon: &ServiceDaemon, timeout: Duration) -> Vec<String> {
    let receiver = match daemon.browse(ACM_SERVICE_TYPE) {
        Ok(r) => r,
        Err(_) => return vec![],
    };
    let mut found = Vec::new();
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                found.push(info.get_fullname().to_string());
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    found
}

/// A pairing session: a 6-digit code both sides must confirm, then a
/// signed handshake proving the other side holds its key.
pub struct PairingSession {
    code: PairingCode,
}

impl PairingSession {
    pub fn start() -> Self {
        Self {
            code: PairingCode::generate(),
        }
    }

    pub fn code_display(&self) -> &str {
        self.code.display()
    }

    pub fn confirm(&self, other_display: &str) -> Result<(), PairingError> {
        self.code.confirm(other_display)
    }

    /// After the code is confirmed, challenge the other device: it
    /// signs a fresh nonce, we verify it against its claimed ID.
    pub fn verify_handshake(handshake: &SignedHandshake) -> Result<(), PairingError> {
        handshake.verify()
    }

    /// Sign a nonce challenge with our own identity.
    pub fn answer_challenge(identity: &DeviceIdentity, nonce: &[u8; 32]) -> SignedHandshake {
        identity.sign_nonce(nonce)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acm_core::fresh_nonce;

    #[test]
    fn pairing_session_confirms_matching_code() {
        let session = PairingSession::start();
        let shown = session.code_display().to_string();
        assert!(session.confirm(&shown).is_ok());
    }

    #[test]
    fn pairing_session_rejects_wrong_code() {
        let session = PairingSession::start();
        assert_eq!(session.confirm("000000"), Err(PairingError::Mismatch));
    }

    #[test]
    fn handshake_roundtrip_through_session() {
        let a = DeviceIdentity::generate();
        let b = DeviceIdentity::generate();
        let nonce = fresh_nonce();
        // B answers A's challenge.
        let handshake = PairingSession::answer_challenge(&b, &nonce);
        assert!(PairingSession::verify_handshake(&handshake).is_ok());
        // The handshake is B's, not A's.
        assert_ne!(handshake.device_id, a.device_id());
    }
}
