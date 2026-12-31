# Command rules

- This slice parses and plans the six N2 commands, without owning or mutating game state.
- `CommandSpec` is declared with each command. Group and command registration are hierarchical; dispatch and help consume the same specification.
- `CommandResolver` is the pure read boundary. Never pass an engine, server, or mutable state through this API.
- Return a planned transaction with relevant preconditions, changes and footprint. The common flow owns event handling, validation, commit and publication. Do not mint receipts here.
- Effects, item data, and block state names come from the official-data owner; do not embed guessed registry values.
- Verification (Control wave only): `cargo clippy --locked -p arrow-game --all-targets -- -D warnings` and `cargo test --locked -p arrow-game --lib command::`.
