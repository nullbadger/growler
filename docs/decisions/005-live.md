# ADR 005 · Stream complete snapshots on a POST

**Implemented · 2026-12-12** · [Protocol §7](../protocol.md#7-subscriptions) · [Threats T-001 and T-004](../THREAT_MODEL.md#23-threat-catalog)

**Context.** A dashboard needs a fresh selection when relevant state changes. A patch protocol introduces client-side merge state and ordering requirements.

**Decision.** A live read uses the ordinary selection and an open CBOR sequence. Every execution has a fresh spend budget and the stream's shared cancellation flag. Resolvers register opaque topics; the application notifies them explicitly. Keep an existing subscription through the next snapshot. On topic changes a bus generation check closes the gap before subscription. Assign `seq` when delivering an item.

**Alternatives.** A separate socket service adds a protocol and lifecycle. Patches or an event log could support incremental state or replay, but would require version and recovery semantics.

**Consequences.** Every subscriber re-executes independently. A changed subscription can cause an extra snapshot. The mailbox replaces one pending snapshot, then disconnects a persistently slow reader. There is no resume or automatic reauthentication. The application owns revocation and topic choice. A proxy must stream without buffering.

**Evidence.** `server/live/` mailbox tests and `tests/server.rs` cover sequence, topic filtering, limits and shutdown. The example demonstrates watching a small pulse for a more expensive view.
