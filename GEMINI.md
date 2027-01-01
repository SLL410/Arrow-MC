# Arrow-MC (Architecture v5) — Strict Engineering & Swarm Rules

Canonical specification: `docs/ARROW_ARCHITECTURE_V5.ko.md` (개정 8).
**Zero violations of `docs/ARROW_ARCHITECTURE_V5.ko.md` (R1–R20, §4.4 `.arw` N3/N5 Persistence Plan, §9.1.1 5-Tier Fault Isolation, §9.1.2 Connection Liveness, §9.1.3 Coalesced Periodic Persistence, `D-028`–`D-033` post-vanilla SDK / flat neighbor pump / low-level container `StateOp` / `.arw v2` / 2-track numeric ledger invariants) are permitted.**

## 1. Crate Architecture & Dependency Law
- Workspace crates: `arrow-protocol`, `arrow-world`, `arrow-sdk`, `arrow-game`, `arrow-engine`, `arrow-server`, `verify/v5-contracts`.
- **Zero `arrow-runtime`**: Legacy runtime is excluded from Day 0. Do not copy legacy runtime god-files (`server.rs`, `vanilla_runtime.rs`, `ext_bridge.rs`, `api_host.rs`).
- **`arrow-game`**: `#![forbid(unsafe_code)]`. ONLY internal dependency is `arrow-world`. Zero network, file I/O, threads, current time, plugins, `arrow-engine`, `tokio`, `rayon`, `parking_lot`, `crossbeam-channel`, or `HashMap`/`HashSet`/`thread_rng`.
- **`arrow-engine`**: Single tick-thread state owner (`state/{world,player,entity,shared}`). Zero locks/interior mutability (`Mutex`, `RwLock`, `Cell`, `RefCell`, `Atomic*`) in `state/` or game logic. Thread/FFI boundary locks allowed ONLY in `net/`, `persist/`, `sdk/` with `// R2 boundary: <reason>`.

## 2. Mandatory v5 Invariants (R1–R20)
- **R1**: Single owner per state; zero shadow maps or duplicate state caches.
- **R2**: Zero locks or interior mutability in `arrow-game` and `arrow-engine/src/state/`.
- **R3**: Chunk CoW (`Box<[Arc<Section>]>` + `BTreeMap<LocalPos, BlockEntity>` + `ChunkRev`), batch per-tick section staging, 3x3 neighbor revision check for lighting.
- **R4**: Official MC 26.3 assets (`generated/server.jar`, `generated/reports/`) loaded ONCE at startup in `arrow-engine/src/official/` into immutable `OfficialData`.
- **R5**: Distinct integer newtype IDs (`BlockStateId`, `BlockId`, `ItemId`, `EnchantId`, `EntityTypeId`, `MobEffectId`, etc.); string conversion at boundary once with unknown raw preservation.
- **R6**: Sealed 5-way commit results (`Applied(CommitReceipt)` / `Unchanged(Evidence)` / `Scheduled(Ticket)` / `Rejected(Reject)` / `Indeterminate(Ticket)`). `CommitReceipt` minted ONLY inside `change::CommitExecutor`.
- **R7**: Deterministic ordered collections (`BTreeMap`/`BTreeSet`) and seeded RNG only. Zero `HashMap`/`HashSet`/`thread_rng` in `arrow-game` and `arrow-engine`.
- **R8 & R14 & R18**: All state changes flow through `flow/` -> `change/` typestate (`PlannedTx -> ApprovedTx -> ValidatedTx -> PreparedTx (no Clone) -> CommitReceipt`). Illegal states prevented via `enum`. Zero feature `if`-branches in `flow/` or `tick/`.
- **R9**: Non-blocking tick thread; per-connection FIFO `ConnectionInbox` + separate non-droppable lifecycle/disconnect channel; deterministic round-robin cursor; explicit caps & overflow metrics (zero silent drops).
- **R10**: Single `EntityStore` (generational IDs + `SpatialCellGrid`) with persistence format defined alongside each entity kind.
- **R11–R13 & R15–R16 & R19**: Hierarchical single-source registration (`macro_rules!` in child `mod.rs`), Vertical Slice (`arrow-game/src/<feature>/` + `arrow-engine/src/features/<feature>/`), private-by-default (Information Hiding), pass narrow input structs + pure read traits (NEVER `&Engine`/`&Server`), AHA principle, concise `AGENTS.md` per complex feature folder.
- **R17 & R20**: Executable Contract-First (traits + shared Memory/Engine contract tests), server-free behavior contract tests (T1), connection/publish/persist tests (T2), real-TCP black-box tests with `--engine-id` verification (T3), zero reward hacking (`todo!()`, `unimplemented!()`, `#[allow(warnings)]`, `simulate_*` fakes, parameter ignoring, or weakening frozen contracts).

## 3. Three-Tier Write Permissions
- **Free Zone**: Assigned `crates/arrow-game/src/<feature>/`, `crates/arrow-engine/src/features/<feature>/`, `verify/v5-contracts/tests/<assigned>.rs`.
- **Coordinated Zone**: `types/`, `item/`, `change/`, `state/`, `flow/`, `tick/`, `net/`, `persist/`, `official/`, `publish/`, `sdk/` — ONLY the assigned owner edits; zero duplicate foundation implementations.
- **Protected Zone (Coordinator Only)**: `Cargo.toml`, `Cargo.lock`, `abi/`, `tools/`, `clippy.toml`, `GEMINI.md`, `docs/`.
- **No File-Hash Locks during N0–N4**: Integrity is enforced by Rust compiler, `Cargo.lock`, crate `clippy.toml`, `tools/check_v5_architecture.py`, shared contract tests, `git diff`, and the post-N2 `claude/claude-opus-5-6` (`high`) Red-Team audit.

## 4. Readability and verification
- Keep fast-path eligibility in a named helper. Document what invalidates the proof and how the fallback preserves ordering.
- When citing a ledger decision such as R520, explain the reason on the same or next line (for example, keeping both sides of an item transfer in one checkpoint).
- Run `cargo fmt --all -- --check` and strict Clippy. Split long functions at a responsibility boundary. File size warnings invite review, never compressed formatting.
- Defer recoverable pressure without dropping ownership. Keep connection faults local. Add a fatal invariant only with a documented reason and an architecture review.
