<!-- AI-hint: Manual pages distilled from the source comments of net, sanitized, each passage anchored to the comment it came from. -->

# net

### MiOS Edge Mesh Zero-Configuration mDNS/DNS-SD Peer...

MiOS Edge Mesh Zero-Configuration mDNS/DNS-SD Peer Discovery & WireGuard Daemon.

Automates peer discovery and cryptographic mesh network configuration across local LAN:
1. mDNS Service Announcement: Registers `_mios-mesh._udp` with node ID, WireGuard public key, and mesh IP.
2. DNS-SD Browser: Discovers neighboring MiOS nodes and verifies mutual attestation keys.
3. WireGuard Config Synthesizer: Dynamically writes and updates WireGuard peer blocks (`[Peer]`).

<!-- mios-src:508cfead5545 from usr/libexec/mios/net/mdns_mesh.py:4-11 -->

### MiOS NetworkManager Offline Connection Keyfile Pre-Seeder....

MiOS NetworkManager Offline Connection Keyfile Pre-Seeder.

Generates standard NetworkManager .nmconnection keyfiles for offline network pre-seeding
(Wi-Fi WPA-PSK/WPA3-SAE, Ethernet DHCP/Static).

Enforces strict security invariants:
- File permissions MUST be exactly 0600 (-rw-------).
- Keyfiles MUST NOT be world-readable or accessible by unprivileged users.

<!-- mios-src:fd9046c5f1f6 from usr/libexec/mios/net/nm_preseed.py:5-14 -->
