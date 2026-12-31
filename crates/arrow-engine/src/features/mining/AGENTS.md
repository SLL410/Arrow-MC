# Mining vertical slice

**Responsibility.** Translate the actual protocol mining/use-on actions into
`arrow_game::mining` requests. Pure rules and state-transition plans belong to
that feature; state ownership, mutation and receipt issuance stay with the
generic flow and the engine's real stores. Do not pass an Engine/Server object
or introduce a second mining-session store.

**Entry points.** `adapter.rs` constructs immutable `MiningTables` from the
single loaded `OfficialData` at startup. `MiningTables::read` lends a narrow
typed data view. `ingress.rs` recognizes the three assigned PlayerAction
statuses and preserves a UseItemOn hand/hit/sequence candidate.
`MiningPlanningRead` borrows the actual flow view, reads current player,
inventory, world and mining session, and calls W4's actual pure planners.
Its plan outputs are not commits. R287/R305 START uses W4's actual
`plan_start_metered` with a genuine `CountingBlockRead` over the same
authoritative world, and resolves real equipment/state only from the
observed target. No second target read; the same entrypoint is used by W3's
scaling workload. This is START resolver metering, not all flow/world
reads or measured full-engine scaling; STOP/ABORT/tick/transform unchanged. `events.rs` converts owner-supplied
block-break facts to the SDK ABI; `sdk.rs` exposes actual typed dispatch
against W6 seq131 and W2 fresh-read hooks. `run_mining_plan` uses the actual
single generic FlowRunner, binds payload target/state/player to the plan,
fails closed on missing/mismatched owner payload, and retains actual pre/post
dispatch results. Only its actual receipt-driven post hook can observe the
committed state. The Wave 2B engine packet owner assembles the actual inputs,
not a second SDK or transaction pipeline.
`publish.rs` constructs real protocol update/ack/destruction packets; their
delivery has to use the shared BlockPublisher and real recipient generation.

**Important invariants.**
- Unsupported/missing loot programs are not successful no-drop programs; an
  explicit official zero-pool document is distinct. No file I/O or runtime
  JSON loot decoding in this feature.
- Only standalone official strip/till/flatten transforms are admitted; copper
  scrape/wax/multipart actions and rooted-dirt loot are not implemented here.
  Air uses the official #air tag (not only a default state ID).
- Do not manufacture actor eye/reach/medium, dynamic enchantment IDs, world/
  player generations, XP, or drop decisions. D025 places the bounded N2
  effective facts resolver in this adapter: current admitted PlayerRecord,
  actual world BlockRead and immutable OfficialData, with R332 verified base
  defaults only and fail-closed unsupported custom attribute modifiers.
  The engine supplies the actual fenced player and world, not fallbacks.
  Do not issue block update/ack from predicted state.
- Plan/pre-event/validation/reservation/commit/post-event are the generic
  pipeline, with a fresh actual post-state read. SDK cancellation must preserve
  block, inventory, and drop state, then resync current state and acknowledge
  the actual sequence. No repeated or guessed SDK callback.
- D006 uses W1's actual SharedStore minecraft:block_drops rule with W4's
  overridable drop plans and W3 approval. False becomes OverrideDrop(false)
  only on SDK Continue, never defeats cancellation; missing/mismatched rule
  fails closed. No duplicate drop state or fake default.
- Final cracks clear on terminal action; critical resync/ack/clear frames are
  not silently dropped. W5 R197 single-recipient resync->ack helper attempts
  ack only after actual critical resync acceptance; true pending report and
  unattempted ack are retained by the W9 owner FIFO for the exact ConnGen.
  Retry only Backpressure on that generation, never stale/closed/indeterminate.
  No feature-owned retry queue.

**Verification.** Actual Wave 2A foundations merged at
263d084a9ec3b821b8946f782931090a4110b038 (strict0, 113/113 tests, seq255;
this feature was not registered or verified by that build). D025/P1-9/P1-10
remediation is cumulative on Rev 5 base 13c995ee73e0fe13ccd0634fff18ea789263842e
(only protected documentation/architecture checker changed from Wave 2A).
W12 owns the integrated Cloud build. The assigned commands
are `cargo clippy --locked -p arrow-engine --all-targets -- -D warnings` and
`cargo test --locked -p arrow-engine --lib features::mining::`. Only the three
named T2 tests in MC-W2-08 are authorized; they must execute actual stores, flow,
SDK and packet publication, not replace these with synthetic success. This
source-only patch is not runtime completion: actual W4 planners (seq79) and W2/W1 owner
source signatures are used in the narrow planner adapter. W6 seq131 second
artifact admits PlayerInteract pre-event. W6 seq203 (R301) supplies the
actual R274 `project_item_stack_spec` and action constant; the main-hand
transform event adapter uses current admitted PlayerRecord + held item and
actual typed protocol face/hand, not duplicate DTO conversion or guessed
enum values. Single PlayerInteract pre-event only for W4 transform; no extra
left-click event or fabricated world reference.
W8 OfficialData@v3 full actual seq195 (board579/586, strict0/5 tests)
provides `block_drops_experience(BlockId)->bool` (separately check known ID),
`item_tag_contains(&str,ItemId)->Option<bool>` for actual
`minecraft:enchantable/armor`, and `enchantment_by_name(&str)->Option<EnchantId>`
from the pinned wire-ordered dynamic registry. Startup MiningTables resolves
required IDs once, rejecting missing or duplicate identities; actual
owner reads determine XP/armor and held enchantments, no caller IDs or booleans.
W9 actual seq194 (board581/585, strict0/7 tests) provides
`world_incarnation()->Option<NonZeroU64>`; SDK pre/post rejects missing or
mismatched generation against that real owner, never treats a structural
WorldState as live. The Wave 2B source wiring is present in W9 seq307
(`engine/packets.rs::run_mining_action` and the active-session tick route):
actual admission/ConnGen, registered WorldRef, typed pre/post payload,
single FlowRunner, RNG and generation-bound publication FIFO. Its D025
caller contract delegates N2 dig facts to the re-exported
`derive_n2_mining_dig_facts(&OfficialData, &WorldState, &PlayerRecord, BlockPos)`.
R366 additionally freezes `n2_mining_reach(&PlayerRecord)` for ABORT
(no target/eye read) and `derive_n2_mining_transform_facts(&PlayerRecord, BlockPos)`
for tool use (same held-attribute check and gamemode permission, no dig-only
eye-medium requirement). These leave no mining reach/permission constants
in the engine packet owner. The adapter owns the bounded R332 reach,
gamemode permission, known
Efficiency/Aqua Affinity, standing eye water and base speed factors, using
already loaded official data; no dynamic attribute owner is fabricated.
Existing `MiningPlanningRead::dig_inputs` reads the actual player's
Haste/Conduit/Fatigue effects and applies them exactly once in the pure
rule planner. The engine still fences ConnGen, supplies actual owner
reads, routes packet sequences and owns delivery. D025 source wiring is
not a claim that the integrated build or live TCP/client gate has passed.
All three exact approved tests are unchanged from the Wave 2A base
(R328/R331, seq282; seq295 canonical), NOT_RUN pending W12 integration:
- mining_adapter_official_v3_facts_and_xp_reject: real dynamic IDs, typed
  equipment, official XP/armor, Add(false) presence / Remove tool wear.
- mining_sdk_pre_cancel_and_block_drops_override_suppression: actual owner
  allocator, world/stores, single flow, static pre/post SDK listener and
  retained critical resync/ack with recorded encoded frames.
- mining_ingress_start_tick_finish_and_tool_transform: actual owner session,
  break/drop/wear and strip plan commits plus recorded encoded correction,
  ack and visual/critical crack packets.
The latter two are explicitly isolated T2 scenarios: test scope ID 0 paired
with actual allocated incarnation, real owner state and supplied scenario
facts; no authenticated connection, live registry, resolved live environmental
attributes, socket or delivery counter (None). No test fixture is a production
provider. Unloaded current state rejects rather than pretending air; D025's
sequenced rejection/ACK policy remains the engine delivery owner's job.
No integrated verification or live parity is claimed here.
