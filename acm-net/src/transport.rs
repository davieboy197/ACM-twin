//! Phase 1 transport: a real node-to-node byte channel on iroh.
//!
//! This is the missing piece from Phase 0/1: a program-level transport
//! that makes two real machines find each other and pass bytes. It is
//! deliberately small — an endpoint, a framed byte channel, and nothing
//! else. Sync, task execution and memory live above it.
//!
//! Identity
//! --------
//! The Twin Ed25519 key IS the endpoint identity. iroh's `SecretKey`
//! is a 32-byte Ed25519 seed and its public key is the `EndpointId`;
//! ed25519-dalek uses the same 32-byte seed, so passing a Twin's
//! signing seed (`TwinIdentity::signing_private_key_bytes()`) to
//! [`IrohTransport::open`] makes the endpoint id the hex of the Twin
//! public key — the same string as the Twin ID. No second identity,
//! no certificate to manage: the QUIC/TLS handshake proves the peer
//! holds the Twin key.
//!
//! Local-only
//! ----------
//! Relays are DISABLED (`RelayMode::Disabled`) and no address lookup
//! service is configured (`Builder::empty()`). The only thing added
//! is the [`presets::Minimal`] preset, which sets the mandatory
//! rustls crypto provider (ring, from iroh's default features) and
//! nothing else — note the `N0` presets are NOT used: they publish to
//! n0's DNS server and configure relays. A connection can only be
//! established to a peer whose socket address is already known
//! (from mDNS discovery, a printed ticket, or the CLI). Dialling a
//! bare endpoint id with no address fails. This is the point: in this
//! mode no traffic can leave the local network through a relay, and
//! no packet is ever sent to a server run by anyone else.
//!
//! Framing
//! -------
//! [`FramedChannel`] sends length-prefixed frames: a 4-byte big-endian
//! length, then the payload, max [`MAX_FRAME_BYTES`] (1 MiB). A later
//! agent can send any serialised payload over it — tasks, Twin Memory
//! entries, CRDT updates — without touching this module.
//!
//! What this is NOT
//! ----------------
//! - No encryption beyond what iroh/QUIC already does (all traffic is
//!   end-to-end encrypted and mutually authenticated by endpoint id).
//! - No trust decision: accepting a connection only proves the peer
//!   holds its key. Callers must check `remote_id()` against a paired
//!   list (see [`IrohTransport::accept_from`]) or run the pairing
//!   code / signed-handshake flow (see `acm-node/src/bin/node.rs`).
//! - No discovery: mDNS in `lib.rs` advertises nodes; this module
//!   only dials addresses it is given.
//!
//! Tests
//! -----
//! The tests that open a real connection need UDP (iroh is QUIC over
//! UDP) and are gated behind `ACM_NET_LIVE=1`: some sandboxes block
//! UDP sends entirely, and there the live tests print a note and
//! pass without connecting. Run them on a machine where UDP works.
//! Everything that can be checked without a network — endpoint id
//! derivation, relay-off config, bare-id dial failure, the peer
//! trust check — runs unconditionally.

use std::net::{IpAddr, SocketAddr};

use iroh::endpoint::presets::Minimal;
use iroh::endpoint::Builder as EndpointBuilder;
use iroh::{
    endpoint::{Connection, RecvStream, SendStream},
    Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr,
};
use rand::{rngs::OsRng, RngCore};
use thiserror::Error;

/// ALPN for ACM Twin traffic. Both sides must offer it or the
/// connection is refused during the handshake.
pub const ACM_ALPN: &[u8] = b"acm-twin/1";

/// Largest single frame [`FramedChannel`] will send or receive.
pub const MAX_FRAME_BYTES: usize = 1 << 20; // 1 MiB

/// The relay mode for every ACM endpoint. Relays are always off:
/// local-only traffic must never be able to leave the LAN through a
/// relay server. There is exactly one place that names the mode —
/// this constant — and `open` both builds the endpoint from it and
/// records it, so a test can catch any change.
const RELAY_MODE: RelayMode = RelayMode::Disabled;

const LEN_BYTES: usize = 4;

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("endpoint bind failed: {0}")]
    Bind(#[from] iroh::endpoint::BindError),
    #[error("bind address invalid: {0}")]
    BindAddr(String),
    #[error("connect failed: {0}")]
    Connect(#[from] iroh::endpoint::ConnectError),
    #[error("accept failed: {0}")]
    Accept(String),
    #[error("endpoint closed")]
    EndpointClosed,
    #[error("stream error: {0}")]
    Stream(String),
    #[error("frame too large: {0} bytes (max {MAX_FRAME_BYTES})")]
    FrameTooLarge(usize),
    #[error("peer closed the channel mid-frame")]
    Closed,
    #[error("untrusted peer: {0} (expected {1})")]
    UntrustedPeer(EndpointId, EndpointId),
}

/// A local-only iroh endpoint bound to a Twin key.
///
/// Open it with [`IrohTransport::open`] (random UDP port) or
/// [`IrohTransport::open_with_port`] (fixed port, for a stable dial
/// address on a LAN). The endpoint id is the Twin id.
///
/// Cheap to clone: clones share the one endpoint.
#[derive(Debug, Clone)]
pub struct IrohTransport {
    endpoint: Endpoint,
    relay_mode: RelayMode,
}

impl IrohTransport {
    /// Open an endpoint from a Twin signing seed (32 bytes).
    ///
    /// Pass `TwinIdentity::signing_private_key_bytes()`. The endpoint
    /// id is then exactly the Twin ID (hex of the Twin public key).
    pub async fn open(seed: &[u8; 32]) -> Result<Self, TransportError> {
        Self::open_with_port(seed, 0).await
    }

    /// Open an endpoint from a Twin signing seed, bound to `port`
    /// (0 = any free port). Use a fixed port when the dial address
    /// is printed or advertised for another machine to use.
    pub async fn open_with_port(seed: &[u8; 32], port: u16) -> Result<Self, TransportError> {
        let secret = SecretKey::from_bytes(seed);
        // Minimal sets only the mandatory rustls crypto provider
        // (ring); it adds no address lookup and no relays. The N0
        // presets must NOT be used here: they publish to n0's DNS
        // server and configure relays.
        let mut builder = EndpointBuilder::empty()
            .preset(Minimal)
            .secret_key(secret)
            .alpns(vec![ACM_ALPN.to_vec()])
            .relay_mode(RELAY_MODE);
        if port != 0 {
            let addr = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port);
            builder = builder
                .bind_addr(addr)
                .map_err(|e| TransportError::BindAddr(e.to_string()))?;
        }
        let endpoint = builder.bind().await?;
        Ok(Self {
            endpoint,
            relay_mode: RELAY_MODE,
        })
    }

    /// Open an endpoint with a fresh random key. For tests and for
    /// one-off runs; the endpoint id changes every time.
    pub async fn open_ephemeral() -> Result<Self, TransportError> {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self::open(&seed).await
    }

    /// The endpoint id — the Twin public key, i.e. the Twin ID.
    pub fn endpoint_id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// The endpoint id as 64 lowercase hex chars — the Twin ID string.
    pub fn endpoint_id_hex(&self) -> String {
        self.endpoint.id().to_string()
    }

    /// The relay mode this endpoint was built with. Always
    /// `RelayMode::Disabled` for ACM; tested, see `relays_are_disabled`.
    pub fn relay_mode(&self) -> RelayMode {
        self.relay_mode.clone()
    }

    /// True when this endpoint has no relay address at all. With
    /// relays disabled this is always true; it is the observable
    /// half of the relay test (the other half is `relay_mode()`).
    pub fn relays_disabled(&self) -> bool {
        self.endpoint.addr().relay_urls().next().is_none()
    }

    /// The endpoint's current dialable address: its id plus the
    /// socket addresses it is listening on. Share this with a peer
    /// (or its id + one socket address) to let it dial us.
    ///
    /// Note the addresses are the ones iroh discovered for the bound
    /// sockets — on a machine behind NAT, or in a sandbox, that can
    /// be an address the peer cannot route to. For dialling from the
    /// SAME machine use [`IrohTransport::loopback_addrs`] instead.
    pub fn local_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// Socket addresses this endpoint can be dialled at from THIS
    /// machine: the bound ports on loopback. iroh reports the address
    /// of the interface the socket is bound to (a LAN IP, or a
    /// sandbox CGNAT address), which the same machine cannot always
    /// route to; the port is what matters, and loopback always is.
    /// For a peer on another machine, use the LAN address printed by
    /// the node binary instead (see `acm-net/NODE.md`).
    pub fn loopback_addrs(&self) -> Vec<SocketAddr> {
        self.endpoint
            .addr()
            .ip_addrs()
            .map(|a| match a.ip() {
                IpAddr::V4(_) => {
                    SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), a.port())
                }
                IpAddr::V6(_) => {
                    SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), a.port())
                }
            })
            .collect()
    }

    /// Connect to a peer at `peer`. The address must carry the
    /// peer's id and at least one direct socket address — with
    /// relays off and no address lookup, a bare id cannot be dialled.
    pub async fn connect(&self, peer: EndpointAddr) -> Result<Connection, TransportError> {
        Ok(self.endpoint.connect(peer, ACM_ALPN).await?)
    }

    /// Connect to `peer_id` at one of `addrs` (e.g. an address from
    /// mDNS discovery or printed by the peer's `listen` command).
    pub async fn connect_to(
        &self,
        peer_id: EndpointId,
        addrs: &[SocketAddr],
    ) -> Result<Connection, TransportError> {
        self.connect(peer_addr(peer_id, addrs)).await
    }

    /// Accept the next incoming connection. Returns the connection;
    /// the caller MUST check `conn.remote_id()` against its paired
    /// list before trusting the peer — use [`IrohTransport::accept_from`]
    /// when the expected peer is known.
    pub async fn accept(&self) -> Result<Connection, TransportError> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or(TransportError::EndpointClosed)?;
        incoming
            .await
            .map_err(|e| TransportError::Accept(e.to_string()))
    }

    /// Accept one connection, but only from `expected`. Any other
    /// peer is closed immediately and reported as
    /// [`TransportError::UntrustedPeer`]. Use this when reconnecting
    /// to an already-paired device.
    pub async fn accept_from(&self, expected: EndpointId) -> Result<Connection, TransportError> {
        let conn = self.accept().await?;
        let remote = conn.remote_id();
        if let Err(e) = verify_peer(remote, expected) {
            conn.close(0u32.into(), b"untrusted peer");
            return Err(e);
        }
        Ok(conn)
    }

    /// Open a framed channel to `peer` (connect + open a bi stream).
    pub async fn open_channel(&self, peer: EndpointAddr) -> Result<FramedChannel, TransportError> {
        let conn = self.connect(peer).await?;
        FramedChannel::open(conn).await
    }

    /// Accept the next incoming connection and open its first bi
    /// stream as a framed channel. Check `channel.remote_id()`
    /// before trusting the peer.
    pub async fn accept_channel(&self) -> Result<FramedChannel, TransportError> {
        let conn = self.accept().await?;
        FramedChannel::accept(conn).await
    }

    /// Accept a framed channel, but only from `expected` (see
    /// [`IrohTransport::accept_from`]).
    pub async fn accept_channel_from(
        &self,
        expected: EndpointId,
    ) -> Result<FramedChannel, TransportError> {
        let conn = self.accept_from(expected).await?;
        FramedChannel::accept(conn).await
    }

    /// Close the endpoint.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

/// A length-prefixed byte channel over one iroh bi-directional stream.
///
/// Frame format: 4-byte big-endian length, then the payload
/// (max [`MAX_FRAME_BYTES`]). Send any serialised payload — a task,
/// a Twin Memory entry, a CRDT update — as one frame per message.
///
/// This is the API the later sync agent builds on: open a channel
/// with [`IrohTransport::open_channel`] /
/// [`IrohTransport::accept_channel`], then `send_frame` /
/// `recv_frame` until the peer closes the stream (`recv_frame`
/// returns `Ok(None)`).
///
/// The channel is request/response friendly: both sides can send and
/// receive on the same stream, in any order, as long as both sides
/// agree on the order (e.g. the node binary's hello → challenge →
/// auth → task → reply sequence).
pub struct FramedChannel {
    send: SendStream,
    recv: RecvStream,
    remote: EndpointId,
}

impl FramedChannel {
    async fn open(conn: Connection) -> Result<Self, TransportError> {
        let remote = conn.remote_id();
        let (send, recv) = conn
            .open_bi()
            .await
            .map_err(|e| TransportError::Stream(e.to_string()))?;
        Ok(Self { send, recv, remote })
    }

    async fn accept(conn: Connection) -> Result<Self, TransportError> {
        let remote = conn.remote_id();
        let (send, recv) = conn
            .accept_bi()
            .await
            .map_err(|e| TransportError::Stream(e.to_string()))?;
        Ok(Self { send, recv, remote })
    }

    /// The authenticated endpoint id of the peer on this channel
    /// (proven by the QUIC/TLS handshake, not by anything the peer said).
    pub fn remote_id(&self) -> EndpointId {
        self.remote
    }

    /// Send one frame. Errors with [`TransportError::FrameTooLarge`]
    /// without touching the network if the payload is over the limit.
    pub async fn send_frame(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(TransportError::FrameTooLarge(bytes.len()));
        }
        let mut frame = Vec::with_capacity(LEN_BYTES + bytes.len());
        frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        frame.extend_from_slice(bytes);
        self.send
            .write_all(&frame)
            .await
            .map_err(|e| TransportError::Stream(e.to_string()))?;
        Ok(())
    }

    /// Receive one frame. Returns `Ok(None)` when the peer has
    /// finished its send side (clean end of stream). A header that
    /// arrives truncated is also reported as end of stream: the
    /// sender only ever writes whole frames, so a short header means
    /// the peer went away mid-frame; a payload that arrives short is
    /// [`TransportError::Closed`].
    pub async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        let mut len_buf = [0u8; LEN_BYTES];
        if self.recv.read_exact(&mut len_buf).await.is_err() {
            return Ok(None);
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(TransportError::FrameTooLarge(len));
        }
        let mut buf = vec![0u8; len];
        self.recv
            .read_exact(&mut buf)
            .await
            .map_err(|_| TransportError::Closed)?;
        Ok(Some(buf))
    }

    /// Finish the send side so the peer's `recv_frame` returns `None`.
    pub fn finish(&mut self) -> Result<(), TransportError> {
        self.send
            .finish()
            .map_err(|e| TransportError::Stream(e.to_string()))
    }
}

/// The trust decision for an incoming connection: the peer is
/// allowed only if its authenticated endpoint id is the expected
/// one. Pure, so it can be unit-tested without a network — see
/// `tests::verify_peer_rejects_strangers`. `accept_from` calls this
/// and closes the connection on failure.
fn verify_peer(remote: EndpointId, expected: EndpointId) -> Result<(), TransportError> {
    if remote != expected {
        return Err(TransportError::UntrustedPeer(remote, expected));
    }
    Ok(())
}

/// Build a dialable address for a peer from its endpoint id and the
/// socket addresses it listens on. The later sync agent can build
/// this from mDNS results or from a printed ticket.
pub fn peer_addr(peer_id: EndpointId, addrs: &[SocketAddr]) -> EndpointAddr {
    EndpointAddr::from_parts(peer_id, addrs.iter().map(|a| TransportAddr::Ip(*a)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Live tests need UDP: iroh is QUIC over UDP, and some sandboxes
    /// block UDP sends entirely (this one returns EPERM on sendto,
    /// even on loopback). Set ACM_NET_LIVE=1 on a machine where UDP
    /// works to run them; otherwise they print a note and pass
    /// without connecting.
    fn live_tests_enabled() -> bool {
        if std::env::var("ACM_NET_LIVE").is_ok() {
            return true;
        }
        eprintln!("skipped: live UDP test needs ACM_NET_LIVE=1 (this sandbox blocks UDP sends)");
        false
    }

    #[test]
    fn verify_peer_rejects_strangers() {
        let a = SecretKey::from_bytes(&[1u8; 32]).public();
        let b = SecretKey::from_bytes(&[2u8; 32]).public();
        assert!(verify_peer(a, a).is_ok());
        assert!(matches!(
            verify_peer(b, a).unwrap_err(),
            TransportError::UntrustedPeer(remote, expected) if remote == b && expected == a
        ));
    }

    #[tokio::test]
    async fn endpoint_id_derives_from_given_seed() {
        let seed = [7u8; 32];
        let t = IrohTransport::open(&seed).await.unwrap();
        let expected = SecretKey::from_bytes(&seed).public();
        assert_eq!(t.endpoint_id(), expected);
        assert_eq!(t.endpoint_id().as_bytes(), expected.as_bytes());
        // The hex id is the hex of the public key — the Twin ID format.
        assert_eq!(t.endpoint_id_hex(), hex(expected.as_bytes()));
        assert_eq!(t.endpoint_id_hex().len(), 64);
        t.close().await;
    }

    #[tokio::test]
    async fn two_transports_from_different_seeds_have_different_ids() {
        let a = IrohTransport::open(&[1u8; 32]).await.unwrap();
        let b = IrohTransport::open(&[2u8; 32]).await.unwrap();
        assert_ne!(a.endpoint_id(), b.endpoint_id());
        a.close().await;
        b.close().await;
    }

    #[tokio::test]
    async fn relays_are_disabled() {
        let t = IrohTransport::open_ephemeral().await.unwrap();
        // The configured mode: exactly one place names it.
        assert!(matches!(t.relay_mode(), RelayMode::Disabled));
        // The observable half: no relay address anywhere.
        assert!(t.relays_disabled());
        assert!(t.local_addr().relay_urls().next().is_none());
        assert!(t
            .local_addr()
            .addrs
            .iter()
            .all(|a| !matches!(a, TransportAddr::Relay(_))));
        // But the endpoint did bind a real socket.
        assert!(t.local_addr().ip_addrs().next().is_some());
        t.close().await;
    }

    #[tokio::test]
    async fn framed_roundtrip_over_local_pair() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let b_addr = peer_addr(b.endpoint_id(), &b.loopback_addrs());
        let b_id = b.endpoint_id();
        let a_id = a.endpoint_id();

        let accept_task = tokio::spawn(async move {
            let mut ch = b.accept_channel().await.unwrap();
            assert_eq!(ch.remote_id(), a_id);
            let got = ch.recv_frame().await.unwrap().unwrap();
            assert_eq!(got, b"hello from A");
            ch.send_frame(b"hello back from B").await.unwrap();
            ch.finish().unwrap();
            b.close().await;
        });

        let mut ch = a.open_channel(b_addr).await.unwrap();
        assert_eq!(ch.remote_id(), b_id);
        ch.send_frame(b"hello from A").await.unwrap();
        let reply = ch.recv_frame().await.unwrap().unwrap();
        assert_eq!(reply, b"hello back from B");
        assert_eq!(ch.recv_frame().await.unwrap(), None);
        ch.finish().unwrap();
        a.close().await;
        accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn bare_id_dial_fails_without_relay_or_lookup() {
        // With relays off and no address lookup, an endpoint id on
        // its own is not enough to connect: there is nowhere to look
        // the address up. This must fail, not hang.
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let dial = timeout(
            Duration::from_secs(15),
            a.connect(EndpointAddr::new(b.endpoint_id())),
        )
        .await;
        assert!(dial.is_ok(), "bare-id dial hung past 15s");
        assert!(
            dial.unwrap().is_err(),
            "bare-id dial unexpectedly succeeded"
        );
        a.close().await;
        b.close().await;
    }

    #[tokio::test]
    async fn accept_from_rejects_untrusted_peer() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let c = IrohTransport::open_ephemeral().await.unwrap();
        let a_addr = peer_addr(a.endpoint_id(), &a.loopback_addrs());
        let b_id = b.endpoint_id();
        let c_id = c.endpoint_id();

        // A waits for B, but C dials instead.
        let accept_task = tokio::spawn(async move {
            let err = a.accept_from(b_id).await.unwrap_err();
            assert!(
                matches!(err, TransportError::UntrustedPeer(remote, expected)
                    if remote == c_id && expected == b_id),
                "wrong error: {err:?}"
            );
            a.close().await;
        });

        // C's dial succeeds at the QUIC level; A closes it on accept.
        let conn = c.connect(a_addr).await.unwrap();
        conn.close(0u32.into(), b"done");
        c.close().await;
        accept_task.await.unwrap();
        b.close().await;
    }

    #[tokio::test]
    async fn accept_from_accepts_the_expected_peer() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let a_addr = peer_addr(a.endpoint_id(), &a.loopback_addrs());
        let b_id = b.endpoint_id();
        let a_id = a.endpoint_id();

        let accept_task = tokio::spawn(async move {
            let conn = a.accept_from(b_id).await.unwrap();
            assert_eq!(conn.remote_id(), b_id);
            a.close().await;
        });

        let conn = b.connect(a_addr).await.unwrap();
        assert_eq!(conn.remote_id(), a_id);
        conn.close(0u32.into(), b"done");
        b.close().await;
        accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn frame_too_large_rejected_locally() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let b_addr = peer_addr(b.endpoint_id(), &b.loopback_addrs());
        let accept_task = tokio::spawn(async move {
            let mut ch = b.accept_channel().await.unwrap();
            // The oversized send never reached the wire: a small
            // frame still arrives fine afterwards.
            let got = ch.recv_frame().await.unwrap().unwrap();
            assert_eq!(got, b"small and fine");
            b.close().await;
        });

        let mut ch = a.open_channel(b_addr).await.unwrap();
        let big = vec![0u8; MAX_FRAME_BYTES + 1];
        assert!(matches!(
            ch.send_frame(&big).await.unwrap_err(),
            TransportError::FrameTooLarge(_)
        ));
        ch.send_frame(b"small and fine").await.unwrap();
        ch.finish().unwrap();
        a.close().await;
        accept_task.await.unwrap();
    }

    #[tokio::test]
    async fn oversized_frame_header_rejected_on_receive() {
        if !live_tests_enabled() {
            return;
        }
        let a = IrohTransport::open_ephemeral().await.unwrap();
        let b = IrohTransport::open_ephemeral().await.unwrap();
        let b_addr = peer_addr(b.endpoint_id(), &b.loopback_addrs());
        let accept_task = tokio::spawn(async move {
            let conn = b.accept().await.unwrap();
            let mut ch = FramedChannel::accept(conn).await.unwrap();
            let err = ch.recv_frame().await.unwrap_err();
            assert!(
                matches!(err, TransportError::FrameTooLarge(n) if n == MAX_FRAME_BYTES + 1),
                "wrong error: {err:?}"
            );
            b.close().await;
        });

        // A peer that writes a raw oversized length prefix by hand.
        let conn = a.connect(b_addr).await.unwrap();
        let (mut send, _recv) = conn.open_bi().await.unwrap();
        send.write_all(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes())
            .await
            .unwrap();
        send.finish().unwrap();
        a.close().await;
        accept_task.await.unwrap();
    }
}
