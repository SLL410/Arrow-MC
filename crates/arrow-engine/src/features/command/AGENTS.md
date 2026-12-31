# Command ingress (N2)

- This engine slice adapts the merged `arrow_game::command` registry to real read-only owners, shared transaction flow, and publication. It owns no independent registry or gameplay state.
- To add a seventh command, add its pure command file in the appropriate arrow-game subgroup and one entry in that subgroup's `commands!` registration. No command-specific branch belongs in engine ingress or root registration.
- Resolve actual startup OfficialData, immutable shared mining loot tables, and a caller-owned deterministic command seed. Never reload official files per command or invent loot.
- R-295/D-009: destroy rejects unknown/XP-bearing blocks before mutation and rejects block-entity-dependent loot. Read the actual shared block-drops game rule; use the official empty-tool loot evaluator and the shared mining block-drop position/velocity, with the ordinary 10-tick pickup delay. ChangeTx@v3 owns drop target affinity.
- D-008: loopback explicitly enabled offline unsigned command policy only; decode signed envelopes separately without treating them as verified authentication. Player connection generation and actual operator state are mandatory. Trusted console is a separate source.
- R-138: identical `/give` overflow stack inputs can yield identical deterministic motion through `player_toss_velocity`; no Java RNG-stream parity claim. Standing-only N2 eye height comes from the player owner. The target pickup-owner extension belongs to ChangeTx@v3 and the separately authorized pure command planner; no fabricated ownership.
- Command plans enter the common FlowRunner, and all state publication follows the actual committed result. Feedback text is not proof of state mutation.
- D-025/P1-9: `CommandOutcome::emits_teleport` derives from the typed `SetPlayerPosition` in a real successful plan (Applied or Unchanged); command aliases share the same plan. The engine consumes the flag and actual flow footprint, never command names or reparsed targets.
- W12 runs the dedicated integration wave. These tests must use actual state and loot/flow owners, not substitute fake success stubs.
