# ACM node — real two-machine transport on iroh

The missing piece from Phase 0/1: a program that makes two real
machines find each other and pass a task. `node` is that program.
It runs on [iroh](https://github.com/n0-computer/iroh) 1.6.0
(Apache-2.0), with the Twin Ed25519 key as the endpoint identity —
an iroh `EndpointId` IS an Ed25519 public key, so the endpoint id
printed by `listen` is exactly the Twin ID (hex of the Twin public
key). Relays are DISABLED and no address lookup is configured, so
traffic stays on the local network and no packet ever goes to a
server run by anyone else.

## Build

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo build -p acm-node --bin node
```

## Two-machine demo

On each machine, use its own directory with its own `twin.key`.
**The two machines must NOT share a key file** — the key file is
the Twin identity, and two nodes with the same key have the same
endpoint id and cannot dial each other.

Machine A (the listener):

```sh
mkdir ~/acm-node-a && cd ~/acm-node-a
node listen 41727
```

It prints something like:

```text
ACM node listening
  endpoint id (= Twin id): 3f9a… (64 hex chars)
  relays: disabled (local-only)
  listening on: 0.0.0.0:41727
  dial from localhost: node send 3f9a… 127.0.0.1:41727
  dial from the LAN:   node send 3f9a… 192.168.1.20:41727
  waiting for connections (Ctrl-C to stop)…
```

Machine B (the sender), in its own directory:

```sh
mkdir ~/acm-node-b && cd ~/acm-node-b
node send <endpoint-id-from-A> <lan-ip-from-A>:41727 summarise my notes
```

Then:

1. A shows a fresh 6-digit pairing code for the incoming connection.
2. B prompts `pairing code shown on the listener:` — type the code
   from A's screen (60-second window, the OpenDrop pattern).
3. B signs A's nonce challenge with its Twin key; A verifies the
   code, the handshake signature, and that the handshake's device id
   is the same key as the TLS-authenticated endpoint id.
4. B's words become one Private task. A routes it with the existing
   routing rules (a Private task only ever goes to a paired device —
   the 64-core untrusted stranger in the routing table is never
   chosen) and runs it locally, then replies with JSON:

```json
{"status":"ok","ran_on":"<this node's id>","output":"…"}
```

One task per connection; run `send` again for another task. The
listener keeps waiting until Ctrl-C.

Notes:

- The port is optional: `node listen` picks a free port and prints
  it. A fixed port is only so the dial address is stable.
- The key file is `twin.key` in the current directory, or the path
  in `$ACM_TWIN_KEY`. First run creates it (64 raw bytes: Twin
  signing seed + recovery seed, mode 0600). It holds private keys in
  the clear — a prototype store, like the Phase 0 Twin export.
  Production must use the OS keychain.
- Only Private tasks are sent by this CLI. There is no `--public`
  flag yet; the listener routes whatever it receives by the task's
  own sensitivity field.

## Localhost test (two terminals, one machine)

Terminal 1:

```sh
mkdir /tmp/acm-a && cd /tmp/acm-a
node listen 41727
```

Terminal 2:

```sh
mkdir /tmp/acm-b && cd /tmp/acm-b
node send <endpoint-id-from-terminal-1> 127.0.0.1:41727 summarise my notes
```

Type the pairing code from terminal 1 when prompted. The two
terminals MUST be in different directories, so each gets its own
`twin.key` (same key file = same endpoint id = cannot dial).

## Frame protocol (for the later sync agent)

One iroh bi-directional stream, length-prefixed frames: 4-byte
big-endian length + payload, max 1 MiB. The public API is in
`acm-net/src/transport.rs` — `IrohTransport::open_channel` /
`accept_channel` return a `FramedChannel` with `send_frame` /
`recv_frame`. The node binary's sequence on one channel is:

```text
S → L  {"hello": "<sender endpoint id hex>"}
L → S  32-byte nonce (challenge)
S → L  {"code","device_id","public_key","nonce","signature"} (auth)
L → S  {"status":"ok"} or {"status":"rejected","reason":…}
S → L  {"id","sensitivity","payload"} (acm_core::Task JSON)
L → S  {"status":"ok","ran_on","output"} or {"status":"error","reason":…}
```

## What is NOT proven

Honest limits — read before trusting this on real hardware:

- **No live connection has ever run — anywhere in this sandbox
  the UDP is blocked.** The sandbox returns `Operation not
  permitted` on every UDP `sendto`, even on loopback (TCP loopback
  works fine). iroh is QUIC over UDP, so no two endpoints could
  connect here at all: every live test timed out, whatever address
  was dialled (LAN IP or `127.0.0.1`). The framed round-trip,
  `accept_from`, and frame-size tests are therefore gated behind
  `ACM_NET_LIVE=1` — they print a note and pass without connecting
  unless the variable is set. **They have never executed.** Run
  them on a machine where UDP works:
  `ACM_NET_LIVE=1 cargo test -p acm-net transport::`.
- **No real two-machine test has run.** The localhost two-process
  test (two terminals, `127.0.0.1`) could not run either, for the
  same UDP reason — `node listen` starts and prints its id, but
  `node send` can never complete a handshake here. Two physical
  machines on a LAN, with real firewall rules and real Wi-Fi, have
  not been tried.
- **Relay-off behaviour is proven only by config, not by traffic.**
  The tests assert the configured mode is `RelayMode::Disabled`
  and that the endpoint has no relay address. That the endpoint
  never contacts a relay on a real network is a consequence of the
  config, not something observed with packet capture.
- **NAT behaviour is unproven.** With relays off there is no hole
  punching assist and no relay fallback: if the two machines cannot
  reach each other directly (different subnets, client isolation on
  public Wi-Fi, a firewall blocking UDP), the connection will fail
  outright. That is the intended local-only behaviour, but it means
  "it works on my LAN" is the only claim that can be made — and it
  has not even been made yet.
- **mDNS discovery is not wired to iroh addresses.** `listen`
  prints the dial address for copy-paste. The existing mDNS
  advertisement (`_acm-twin._tcp`) still only carries a device id
  and a port; it does not publish the endpoint id + socket address
  a peer needs to dial. That wiring is future work.
- **Pairing is per-connection, not a stored trust list.** The
  listener accepts any endpoint id that presents the right code and
  a valid handshake. There is no persistent "paired devices" list
  yet — the next step is to record paired endpoint ids (see
  `IrohTransport::accept_from`) and refuse everyone else.
- **The key file holds private keys in the clear.** Same caveat as
  the Phase 0 Twin export. Do not reuse a production Twin key here.
- **The task runner is the local stub backend.** The listener runs
  the task through `run_ai_task` with `LocalBackend` (the same
  deterministic backend the demo uses), not a real model. Routing
  is real; the "AI" is a placeholder until a model backend is
  chosen.

## What to check on real hardware

1. Both machines on the same LAN, UDP reachable between them
   (try the listener's printed LAN address, not `127.0.0.1`).
2. Firewall: the listener's UDP port must be open (or the OS
   firewall must allow the `node` binary).
3. The endpoint id printed by `listen` is the Twin id — compare it
   with the id in the machine's `twin.key` Twin if you ever need to
   confirm which Twin a node is.
4. If `send` fails to connect: check the address (IP + port) first,
   then whether the two machines can ping each other, then whether
   a firewall or Wi-Fi client isolation is blocking direct UDP.
   There is no relay to fall back to, by design.
