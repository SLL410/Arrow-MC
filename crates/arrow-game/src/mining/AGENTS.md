# Mining (N2)

- Responsibility: pure dig lifecycle, 26.3 destroy speed, harvest and
  right-click strip/till/flatten planning. No world, player or inventory is
  owned here; inputs come from their actual authoritative owners.
- Entry points: `destroy_progress`, `progress_at_tick`, `within_reach`,
  `mining_durability_cost`, `evaluate_mining_loot`, `plan_tool_transform`.
  Lifecycle entry points: `plan_start`, `advance_progress`, `plan_break`,
  `plan_cancel`; they use the approved mining-session CAS and typed
  begin/update/clear operations, never direct owner mutation.
- Dependencies: `types`, `item`, `effects`, `change`; immutable
  `LootRead` and `TransformRead` implemented by the official-data adapter.
  Official loot/transform sources are loaded by the engine only.
- Invariants: preserve progress while moving/looking/jumping within reach;
  invalidate changed target/held-tool epoch (including same-slot replacement
  and swap-away-and-back); guard break and transform with real block,
  connection, inventory and tool preconditions. Creative and cancelled
  mining must never damage tools or duplicate drops. STOP at >=0.7 breaks;
  below that it enters DelayedDestroy and completes at >=1.0. A pre-event
  rejection changes neither block nor inventory; the engine may issue an
  explicit cancel transaction afterward to clear the rejected session.
- Rules: exact 26.3 speed from `Player.getDestroySpeed`, progress from
  `BlockBehaviour.getDestroyProgress` and
  `ServerPlayerGameMode.incrementDestroyProgress`; normal mining loot typed
  from official tables. Unsupported data must reject before mutation.
- Verification (Control-owned wave, not individual workers): `cargo clippy
  --locked -p arrow-game --all-targets -- -D warnings`; `cargo test --locked
  -p arrow-game --lib mining::`. Product verification also needs the actual
  engine adapter and T3 TCP lane; source-only edits prove neither.
