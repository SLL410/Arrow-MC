# Engine assembly (Rev 5 / D-025)

The engine owns orchestration; game rules live in arrow-game and feature adapters. Never mint or replay receipts, duplicate state stores, fake wire ACK/readiness, or bypass the actual staged transaction.

- fault: §9.1.1 five-tier blast radius. Input rejects resync/ACK or send chat feedback and count; only the exact connection closes on connection faults; only the failing plugin/call is rejected on SDK faults. Actual entity/Indeterminate footprint isolation blocks only overlapping owners. Only unrecoverable invariant corruption crosses the tick boundary as EngineFault.
- startup and delivery/: verified asset/durable state load, revision-fenced chunk/light frames, actual generation-bound initial/critical/visual publication and visibility.
- packets and ingress: typed packet decode, exact sequence disposition (unloaded => ACK only), feature invocation, connection and cursor-return lifecycle. No game-specific reach, effect, or command rules here.
- tick, persistence, connections and sdk: fixed scheduler and typed phase faults, coalesced durable key/SaveGen queue, stable identity and lifecycle, real flushed SDK snapshots and plugin command batches.

§9.2 Redline ①: the current CommitExecutor full-state mutable borrow is the explicit future region-partitioning seam. Every ChangeSet carries an explicit Footprint; do not enable parallel tick planning before a one-thread versus N-thread equivalence proof. Redline ②: derive per-action RNG from world seed, tick, actual PlayerId and actor-local action index; no shared global stream.

Never turn a local String error into a fatal tick. Use the actual ConnId, generation, dispatch receipt, isolated footprint and completion ownership; no guessed identities or counters. Verification is the strict integrated W12 Clippy/T1–T3/architecture gate on the exact owner artifacts; this source slice alone is not verified_live.
