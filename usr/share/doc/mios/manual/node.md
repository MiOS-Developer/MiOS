<!-- AI-hint: Manual pages distilled from the source comments of node, sanitized, each passage anchored to the comment it came from. -->

# node

### MiOS Node Cryptographic Handshake & Wire AEAD Encryption...

MiOS Node Cryptographic Handshake & Wire AEAD Encryption Engine (task_332 / task_2565).
Provides mutual Ed25519 identity verification, X25519 ephemeral Diffie-Hellman key exchange,
HKDF-SHA256 session key derivation, and ChaCha20-Poly1305 authenticated symmetric payload encryption.

<!-- mios-src:c66d593e3759 from usr/libexec/mios/node/crypto.py:5-9 -->

### MiOS Edge Node Mesh Discovery, Heartbeat Monitor &...

MiOS Edge Node Mesh Discovery, Heartbeat Monitor & Dead-Peer Eviction Engine (task_331 / task_2564).
Manages zero-conf peer announcements, periodic 5s heartbeats, 3-strike dead peer detection (15s eviction threshold),
degraded state transitions, routing table pruning, and eviction event dispatching.

<!-- mios-src:bcfc38e2dde0 from usr/libexec/mios/node/discovery.py:5-9 -->

### WS-NODE

WS-NODE: Edge Micro-Mesh 16-Byte Fixed Binary Wire Protocol Engine.
`src/mios-rs/mios-node/src/wire.rs` inside `/usr/bin/mios-node` sends and reads these frames.

Header Format (16 Bytes Fixed, Big-Endian Network Byte Order):
+-------------------------------------------------------------------+
| Magic (2B: 0x4D 0x49) | Ver (1B) | Opcode (1B) | NodeID (4B: u32) |
+-------------------------------------------------------------------+
| PayloadLen (4B: u32)             | Checksum (4B: u32 CRC32)       |
+-------------------------------------------------------------------+

### WS-NODE

WS-NODE: Edge Micro-Mesh 16-Byte Fixed Binary Wire Protocol & Async TCP Stream Engine.
Provides byte-for-byte wire compatibility with the Rust mios-node runtime (task_330 / task_2563).

Header Format (16 Bytes Fixed, Big-Endian Network Byte Order):
+-------------------------------------------------------------------+
| Magic (2B: 0x4D 0x49) | Ver (1B) | Opcode (1B) | NodeID (4B: u32) |
+-------------------------------------------------------------------+
| PayloadLen (4B: u32)             | Checksum (4B: u32 CRC32)       |
+-------------------------------------------------------------------+

<!-- mios-src:42584fd7eced from usr/libexec/mios/node/wire.py:5-15 -->
### Strict Architectural Invariant

Strict Architectural Invariant:
    On multi-core systems, strips Core 0 to reserve it for kernel interrupts and system scheduling.
    On single-core systems, Core 0 is retained.

<!-- mios-src:3386c02b7254 from usr/libexec/mios/node/cgroups.py:49-53 -->
