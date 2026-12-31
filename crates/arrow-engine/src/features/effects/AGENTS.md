# Player effect ticks

- Responsibility: plan finite player-effect countdown and expiry for one logical tick.
- Entry point: `plan_player_effect_ticks(&PlayerStore) -> Result<Vec<PlannedTx>, TxBuildError>`.
  The error is the existing transaction builder's `arrow_game::change::Reject`.
- Rule dependency: `arrow_game::effects::tick_effects` advances a temporary copy;
  surviving effects are updated and only expired effect IDs are removed.
- Ownership: `PlayerStore` remains authoritative. The slice produces plans only;
  the engine caller runs them through `FlowRunner` and the commit owner.
- Invariant: every plan has `MutationCause::Tick` and the player's actual
  `ConnGenIs` fence, so stale connections cannot mutate a replacement player.
  Empty effect lists produce no plan; no local effect cache or packet emission.
- Verification: W12 integrated Wave 2B strict Clippy, existing effect-rule and
  engine transaction tests; module registration and runtime wiring are separate.
