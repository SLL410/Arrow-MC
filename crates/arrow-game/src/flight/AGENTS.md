# Flight toggle rules

- Plan from the authoritative game mode, flight permission, and connection generation, never client-supplied permissions.
- Creative/spectator mode or explicit flight permission permits starting flight. A player can stop flying after permission is revoked.
- Unauthorized and stale toggles require a `PlayerAbilities` resync. At commit, a client toggle must preserve the actual permission and cannot enable flight using revoked authorization.
- State changes and sealed receipts come only from the common typed transaction; the planner never mutates a player.
- The integration worker runs `flight::` T1 contracts and common transaction tests. No standalone source-worker builds.
