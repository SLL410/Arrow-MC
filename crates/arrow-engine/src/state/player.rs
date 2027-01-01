//! The admitted tick-thread player owner and touched-player transaction staging.

use std::collections::{BTreeMap, BTreeSet};

use arrow_game::change::{CommitMint, MutationCause, StateOp};
use arrow_game::effects::ActiveEffect;
use arrow_game::item::{
    InventoryBox, InventoryContractStore, InventoryError, InventoryRead, ItemStack, SlotIndex,
    ToolDamageResult,
};
use arrow_game::mining::{MiningSession, MiningState};
use arrow_game::movement::{MovementRead, WALKING_MAX_STEP_SQUARED};
use arrow_game::types::{
    ConnGen, EntityId, GameMode, InventoryRev, PlayerId, PlayerRead, Rotation, SaveGen, Vec3d,
};
use arrow_world::collision::WorldAabb;
use glam::DVec3;
use uuid::Uuid;

use crate::persist::PlayerSaveRecord;

use super::shared::{SpatialChange, StoreError};
use super::world::{SpatialCellGrid, SpatialEntry, SpatialId};

pub struct PlayerRecord {
    uuid: Uuid,
    name: String,
    entity_id: EntityId,
    pos: Vec3d,
    rot: Rotation,
    on_ground: bool,
    mode: GameMode,
    allow_flight: bool,
    flying: bool,
    conn_gen: ConnGen,
    save_gen: SaveGen,
    // Only authenticated startup hydration can open this one-shot window.
    restore_pending: bool,
    inventory: InventoryBox,
    cursor_item: Option<ItemStack>,
    /// Authoritative N2 player-menu sequence, independent of inventory content revision.
    menu_state_id: i32,
    mining: MiningSession,
    effects: Vec<ActiveEffect>,
    max_single_step_squared: f64,
}

impl PlayerRecord {
    pub fn new(
        uuid: Uuid,
        name: String,
        entity_id: EntityId,
        pos: Vec3d,
        rot: Rotation,
        conn_gen: ConnGen,
    ) -> Result<Self, StoreError> {
        if name.is_empty()
            || !valid_pose(pos, rot)
            || entity_id.0 == 0
            || entity_id.0 > i32::MAX as u64
        {
            return Err(StoreError::InvalidInput);
        }
        Ok(Self {
            uuid,
            name,
            entity_id,
            pos,
            rot,
            on_ground: false,
            mode: GameMode::Survival,
            allow_flight: false,
            flying: false,
            conn_gen,
            save_gen: SaveGen(0),
            restore_pending: false,
            inventory: InventoryBox::new(),
            cursor_item: None,
            menu_state_id: 0,
            mining: MiningSession::default(),
            effects: Vec::new(),
            max_single_step_squared: WALKING_MAX_STEP_SQUARED,
        })
    }

    pub fn uuid(&self) -> Uuid {
        self.uuid
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn entity_id(&self) -> EntityId {
        self.entity_id
    }
    pub fn position(&self) -> Vec3d {
        self.pos
    }
    pub fn rotation(&self) -> Rotation {
        self.rot
    }
    /// N2 supports the standing player pose only.
    pub fn eye_y(&self) -> f64 {
        self.pos.y + 1.62
    }
    /// N2 standing AABB from pinned 26.3 EntityTypes.PLAYER float dimensions.
    pub fn world_aabb(&self) -> WorldAabb {
        WorldAabb::from_foot_pos(
            DVec3::new(self.pos.x, self.pos.y, self.pos.z),
            f64::from(0.6_f32),
            f64::from(1.8_f32),
        )
    }
    pub fn on_ground(&self) -> bool {
        self.on_ground
    }
    pub fn mode(&self) -> GameMode {
        self.mode
    }
    pub fn allow_flight(&self) -> bool {
        self.allow_flight
    }
    pub fn flying(&self) -> bool {
        self.flying
    }
    pub fn conn_gen(&self) -> ConnGen {
        self.conn_gen
    }
    pub fn save_gen(&self) -> SaveGen {
        self.save_gen
    }
    pub(crate) fn restore_pending(&self) -> bool {
        self.restore_pending
    }
    pub fn inventory(&self) -> &InventoryBox {
        &self.inventory
    }
    pub fn cursor_item(&self) -> Option<&ItemStack> {
        self.cursor_item.as_ref()
    }
    pub fn menu_state_id(&self) -> i32 {
        self.menu_state_id
    }
    pub fn mining_session(&self) -> MiningSession {
        self.mining
    }
    pub fn effects(&self) -> &[ActiveEffect] {
        &self.effects
    }
    pub fn max_single_step_squared(&self) -> f64 {
        self.max_single_step_squared
    }
}

fn valid_pose(pos: Vec3d, rot: Rotation) -> bool {
    pos.is_finite()
        && rot.yaw.is_finite()
        && rot.pitch.is_finite()
        && pos.x.abs() <= 30_000_000.0
        && pos.z.abs() <= 30_000_000.0
        && pos.y.abs() <= 20_000_000.0
}

/// Visibility cell uses the same finite checked floor/divide rule as the
/// spatial radius owner, with Y included for the complete 3D diameter proof.
pub(crate) fn player_cell(pos: Vec3d) -> Option<(i32, i32, i32)> {
    if !pos.is_finite() {
        return None;
    }
    let [x, y, z] = [pos.x, pos.y, pos.z].map(|value| (value / 16.0).floor());
    if [x, y, z]
        .into_iter()
        .any(|value| !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value))
    {
        return None;
    }
    Some((x as i32, y as i32, z as i32))
}

fn player_chunk(pos: Vec3d) -> Option<(i32, i32)> {
    let (x, z) = (pos.x.floor(), pos.z.floor());
    if !pos.is_finite()
        || [x, z]
            .into_iter()
            .any(|value| !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value))
    {
        return None;
    }
    Some(((x as i32).div_euclid(16), (z as i32).div_euclid(16)))
}

fn bump_owner_rev(revision: &mut u64, wrapped: &mut bool) {
    *revision = revision.wrapping_add(1);
    // Equality is not a proof across a full wrap. Disable cached equality
    // proofs permanently rather than reusing a potentially observed epoch.
    *wrapped |= *revision == 0;
}

#[derive(Default)]
pub struct PlayerStore {
    players: BTreeMap<PlayerId, PlayerRecord>,
    // Derived identity-to-owner indices; all mutable state stays in players.
    names: BTreeMap<String, PlayerId>,
    uuids: BTreeMap<Uuid, PlayerId>,
    wire_ids: BTreeMap<EntityId, PlayerId>,
    active_miners: BTreeSet<PlayerId>,
    active_effect_players: BTreeSet<PlayerId>,
    // Only disconnected identities retain a generation fence.
    retired: BTreeMap<PlayerId, ConnGen>,
    wire_state_rev: u64,
    cell_rev: u64,
    chunk_rev: u64,
    owner_revisions_wrapped: bool,
}

impl PlayerStore {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn wire_state_rev(&self) -> u64 {
        self.wire_state_rev
    }
    pub fn cell_rev(&self) -> u64 {
        self.cell_rev
    }
    pub fn chunk_rev(&self) -> u64 {
        self.chunk_rev
    }
    pub(crate) fn owner_revisions_valid(&self) -> bool {
        !self.owner_revisions_wrapped
    }

    fn bump_all_owner_revs(&mut self) {
        bump_owner_rev(&mut self.wire_state_rev, &mut self.owner_revisions_wrapped);
        bump_owner_rev(&mut self.cell_rev, &mut self.owner_revisions_wrapped);
        bump_owner_rev(&mut self.chunk_rev, &mut self.owner_revisions_wrapped);
    }

    pub fn get(&self, id: PlayerId) -> Option<&PlayerRecord> {
        self.players.get(&id)
    }

    pub fn by_uuid(&self, uuid: Uuid) -> Option<(PlayerId, &PlayerRecord)> {
        let id = *self.uuids.get(&uuid)?;
        Some((id, self.get(id)?))
    }

    pub fn by_name(&self, name: &str) -> Option<(PlayerId, &PlayerRecord)> {
        let id = *self.names.get(&name.to_ascii_lowercase())?;
        Some((id, self.get(id)?))
    }

    pub fn iter(&self) -> impl Iterator<Item = (PlayerId, &PlayerRecord)> {
        self.players.iter().map(|(&id, record)| (id, record))
    }

    /// Derived index of committed players whose mining state has a target.
    pub fn active_miners(&self) -> impl Iterator<Item = PlayerId> + '_ {
        self.active_miners.iter().copied()
    }

    /// Derived index of committed players with a nonempty effect list.
    pub fn active_effect_players(&self) -> impl Iterator<Item = PlayerId> + '_ {
        self.active_effect_players.iter().copied()
    }

    pub fn has_active_effects(&self) -> bool {
        !self.active_effect_players.is_empty()
    }

    pub fn len(&self) -> usize {
        self.players.len()
    }
    pub fn is_empty(&self) -> bool {
        self.players.is_empty()
    }

    /// Lifecycle admission from the authenticated connection owner. Feature
    /// state changes must instead use a minted transaction.
    pub fn admit(
        &mut self,
        id: PlayerId,
        record: PlayerRecord,
        spatial: &mut SpatialCellGrid,
    ) -> Result<(), StoreError> {
        let name = record.name.to_ascii_lowercase();
        if self.players.contains_key(&id)
            || self.names.contains_key(&name)
            || self.uuids.contains_key(&record.uuid)
            || self.wire_ids.contains_key(&record.entity_id)
        {
            return Err(StoreError::DuplicatePlayer);
        }
        if self
            .retired
            .get(&id)
            .is_some_and(|last| record.conn_gen <= *last)
        {
            return Err(StoreError::StaleConnection);
        }
        spatial.insert(SpatialEntry {
            id: SpatialId::Player(id),
            position: record.pos,
        })?;
        self.names.insert(name, id);
        self.uuids.insert(record.uuid, id);
        self.wire_ids.insert(record.entity_id, id);
        self.retired.remove(&id);
        if record.mining.state.target().is_some() {
            self.active_miners.insert(id);
        }
        if !record.effects.is_empty() {
            self.active_effect_players.insert(id);
        }
        self.players.insert(id, record);
        self.bump_all_owner_revs();
        Ok(())
    }

    /// Admit an authenticated identity at the persisted position, using the
    /// actual shared wire ID and world index. No gameplay or publication is
    /// permitted before restore_from_record finishes. The flag is private and
    /// can only be opened by this startup lifecycle entry point.
    pub fn admit_for_restore(
        &mut self,
        id: PlayerId,
        mut record: PlayerRecord,
        spatial: &mut SpatialCellGrid,
    ) -> Result<(), StoreError> {
        if record.restore_pending
            || record.save_gen != SaveGen(0)
            || record.menu_state_id != 0
            || record.inventory.revision() != InventoryRev(0)
            || !record.effects.is_empty()
            || record.cursor_item.is_some()
        {
            return Err(StoreError::RestoreClosed);
        }
        record.restore_pending = true;
        self.admit(id, record, spatial)
    }

    /// Hydrate only the already-authenticated, fresh login for this UUID and
    /// exact connection generation. Its saved position must already be indexed
    /// by the lifecycle owner; this method never changes an unindexed position
    /// or invents a name, PlayerId, or wire ID.
    pub fn restore_from_record(
        &mut self,
        record: &PlayerSaveRecord,
        conn_gen: ConnGen,
    ) -> Result<PlayerId, StoreError> {
        if !record.valid_cursor_schema()
            || !valid_pose(record.pos, record.rot)
            || (record.flying
                && !record.allow_flight
                && !matches!(record.gamemode, GameMode::Creative | GameMode::Spectator))
        {
            return Err(StoreError::InvalidPersistRecord);
        }
        if record.save_gen.0 == u64::MAX {
            return Err(StoreError::Exhausted);
        }
        let id = *self
            .uuids
            .get(&record.uuid)
            .ok_or(StoreError::MissingPlayer)?;
        let admitted = self.players.get(&id).ok_or(StoreError::MissingPlayer)?;
        if admitted.conn_gen != conn_gen {
            return Err(StoreError::StaleConnection);
        }
        if !admitted.restore_pending || admitted.cursor_item.is_some() {
            return Err(StoreError::RestoreClosed);
        }
        if admitted.pos != record.pos {
            return Err(StoreError::RestorePoseMismatch);
        }

        // Actual frozen inventory mutators validate slot indices and nonempty
        // stacks. Build one replacement before touching the admitted owner,
        // preserving every component, including unknown raw values.
        let mut inventory = InventoryBox::new();
        for (&slot, item) in &record.slots {
            inventory.set_slot(SlotIndex::new(slot)?, Some(item.clone()))?;
        }
        inventory.select_hotbar(SlotIndex(record.held_slot))?;
        let mut effects = record
            .effects
            .iter()
            .map(|effect| ActiveEffect {
                effect: effect.effect,
                amplifier: effect.amplifier,
                remaining_ticks: effect.remaining_ticks,
            })
            .collect::<Vec<_>>();
        effects.sort_unstable_by_key(|effect| effect.effect);
        if effects.iter().any(|effect| effect.remaining_ticks == 0)
            || effects
                .windows(2)
                .any(|pair| pair[0].effect == pair[1].effect)
        {
            return Err(StoreError::InvalidPersistRecord);
        }

        let cursor_item = record.cursor_item.as_deref().cloned();
        let admitted = self
            .players
            .get_mut(&id)
            .expect("validated admitted identity");
        admitted.rot = record.rot;
        admitted.mode = record.gamemode;
        admitted.allow_flight = record.allow_flight;
        admitted.flying = record.flying;
        admitted.inventory = inventory;
        admitted.cursor_item = cursor_item;
        admitted.effects = effects;
        admitted.save_gen = record.save_gen;
        admitted.restore_pending = false;
        if admitted.effects.is_empty() {
            self.active_effect_players.remove(&id);
        } else {
            self.active_effect_players.insert(id);
        }
        self.bump_all_owner_revs();
        Ok(id)
    }

    /// Issue the next real per-player save generation only for the current
    /// admitted connection. Failed or stale requests leave the fence unchanged.
    pub fn next_save_gen(
        &mut self,
        id: PlayerId,
        expected: ConnGen,
    ) -> Result<SaveGen, StoreError> {
        let record = self.players.get_mut(&id).ok_or(StoreError::MissingPlayer)?;
        if record.conn_gen != expected {
            return Err(StoreError::StaleConnection);
        }
        if record.restore_pending {
            return Err(StoreError::RestoreClosed);
        }
        let next = SaveGen(
            record
                .save_gen
                .0
                .checked_add(1)
                .ok_or(StoreError::Exhausted)?,
        );
        record.save_gen = next;
        Ok(next)
    }

    /// Disconnect only the exact admitted generation, never a reused identity.
    pub fn remove(
        &mut self,
        id: PlayerId,
        expected: ConnGen,
        spatial: &mut SpatialCellGrid,
    ) -> Result<PlayerRecord, StoreError> {
        let record = self.get(id).ok_or(StoreError::MissingPlayer)?;
        if record.conn_gen != expected {
            return Err(StoreError::StaleConnection);
        }
        spatial.remove(SpatialEntry {
            id: SpatialId::Player(id),
            position: record.pos,
        })?;
        let record = self.players.remove(&id).expect("validated admitted player");
        self.names.remove(&record.name.to_ascii_lowercase());
        self.uuids.remove(&record.uuid);
        self.wire_ids.remove(&record.entity_id);
        self.active_miners.remove(&id);
        self.active_effect_players.remove(&id);
        self.retired.insert(id, expected);
        self.bump_all_owner_revs();
        Ok(record)
    }

    pub fn stage(&mut self) -> PlayerStage<'_> {
        PlayerStage {
            owner: self,
            edits: BTreeMap::new(),
        }
    }

    /// Preflight-verified single-player pose update without allocating a
    /// temporary edit map on the hot movement commit path.
    pub(crate) fn prepare_single_move(
        &self,
        player: PlayerId,
        position: Vec3d,
        rotation: Rotation,
        on_ground: Option<bool>,
    ) -> Result<Option<PreparedPlayerMove>, StoreError> {
        if !valid_pose(position, rotation) {
            return Err(StoreError::InvalidInput);
        }
        let record = self.players.get(&player).ok_or(StoreError::MissingPlayer)?;
        if record.restore_pending {
            return Err(StoreError::RestoreClosed);
        }
        let ground = on_ground.unwrap_or(record.on_ground);
        if record.pos == position && record.rot == rotation && record.on_ground == ground {
            return Ok(None);
        }
        Ok(Some(PreparedPlayerMove {
            player,
            from: record.pos,
            to: position,
            rot: rotation,
            on_ground: ground,
        }))
    }

    pub(crate) fn commit_single_move(&mut self, prepared: PreparedPlayerMove, _mint: &CommitMint) {
        let Some(record) = self.players.get_mut(&prepared.player) else {
            debug_assert!(false, "prepared player must remain present");
            return;
        };
        let old_cell = player_cell(record.pos);
        let cell_changed = old_cell.is_none() || old_cell != player_cell(prepared.to);
        let old_chunk = player_chunk(record.pos);
        let chunk_changed = old_chunk.is_none() || old_chunk != player_chunk(prepared.to);
        record.pos = prepared.to;
        record.rot = prepared.rot;
        record.on_ground = prepared.on_ground;
        if cell_changed {
            bump_owner_rev(&mut self.cell_rev, &mut self.owner_revisions_wrapped);
        }
        if chunk_changed {
            bump_owner_rev(&mut self.chunk_rev, &mut self.owner_revisions_wrapped);
        }
    }

    /// Shared R20 behavior contract borrows the actual owner's sealed storage.
    /// Production mutations use PlayerStage, not this test-only entrypoint.
    #[cfg(test)]
    pub(super) fn contract_inventory(&mut self, id: PlayerId) -> Option<EngineInventory<'_>> {
        Some(EngineInventory {
            inventory: &mut self.players.get_mut(&id)?.inventory,
        })
    }
}

impl PlayerRead for PlayerStore {
    fn player_position(&self, id: PlayerId) -> Option<Vec3d> {
        Some(self.get(id)?.pos)
    }
    fn player_rotation(&self, id: PlayerId) -> Option<Rotation> {
        Some(self.get(id)?.rot)
    }
    fn player_game_mode(&self, id: PlayerId) -> Option<GameMode> {
        Some(self.get(id)?.mode)
    }
    fn player_allow_flight(&self, id: PlayerId) -> Option<bool> {
        Some(self.get(id)?.allow_flight)
    }
    fn player_is_flying(&self, id: PlayerId) -> Option<bool> {
        Some(self.get(id)?.flying)
    }
    fn player_conn_gen(&self, id: PlayerId) -> Option<ConnGen> {
        Some(self.get(id)?.conn_gen)
    }
}

impl MovementRead for PlayerStore {
    fn max_single_step_squared(&self, player: PlayerId) -> Option<f64> {
        Some(self.get(player)?.max_single_step_squared)
    }
}

/// The scratch candidate for one touched player. Movement does not clone
/// inventory or effect collections; those are copied only when actually edited.
struct PlayerEdit {
    pos: Vec3d,
    rot: Rotation,
    on_ground: bool,
    mode: GameMode,
    allow_flight: bool,
    flying: bool,
    mining: MiningSession,
    inventory: Option<InventoryBox>,
    cursor: Option<Option<ItemStack>>,
    effects: Option<Vec<ActiveEffect>>,
}

impl PlayerEdit {
    fn new(record: &PlayerRecord) -> Self {
        Self {
            pos: record.pos,
            rot: record.rot,
            on_ground: record.on_ground,
            mode: record.mode,
            allow_flight: record.allow_flight,
            flying: record.flying,
            mining: record.mining,
            inventory: None,
            cursor: None,
            effects: None,
        }
    }

    fn inventory_read<'a>(&'a self, original: &'a PlayerRecord) -> &'a InventoryBox {
        self.inventory.as_ref().unwrap_or(&original.inventory)
    }

    fn inventory_edit(&mut self, original: &PlayerRecord) -> EngineInventory<'_> {
        EngineInventory {
            inventory: self
                .inventory
                .get_or_insert_with(|| original.inventory.clone()),
        }
    }

    fn set_mining(&mut self, state: MiningState) -> Result<bool, StoreError> {
        if self.mining.state == state {
            return Ok(false);
        }
        let epoch = self
            .mining
            .epoch
            .checked_add(1)
            .ok_or(StoreError::Exhausted)?;
        self.mining = MiningSession { state, epoch };
        Ok(true)
    }

    fn differs(&self, target: &PlayerRecord) -> bool {
        self.pos != target.pos
            || self.rot != target.rot
            || self.on_ground != target.on_ground
            || self.mode != target.mode
            || self.allow_flight != target.allow_flight
            || self.flying != target.flying
            || self.mining != target.mining
            || self.inventory.as_ref().is_some_and(|inventory| {
                inventory.revision() != target.inventory.revision()
                    || inventory.tool_swap_epoch() != target.inventory.tool_swap_epoch()
            })
            || self
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor != &target.cursor_item)
            || self
                .effects
                .as_ref()
                .is_some_and(|effects| effects != &target.effects)
    }

    fn install(self, target: &mut PlayerRecord) {
        // A menu update represents one committed visible slot/cursor change.
        // Inventory selection alone advances tool_swap_epoch, not this sequence.
        let menu_changed = self
            .inventory
            .as_ref()
            .is_some_and(|inventory| inventory.revision() != target.inventory.revision())
            || self
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor != &target.cursor_item);
        if menu_changed {
            // Pinned 26.3 AbstractContainerMenu.incrementStateId masks to 15 bits.
            target.menu_state_id = target.menu_state_id.wrapping_add(1) & 0x7fff;
        }
        target.pos = self.pos;
        target.rot = self.rot;
        target.on_ground = self.on_ground;
        target.mode = self.mode;
        target.allow_flight = self.allow_flight;
        target.flying = self.flying;
        target.mining = self.mining;
        if let Some(inventory) = self.inventory {
            target.inventory = inventory;
        }
        if let Some(cursor) = self.cursor {
            target.cursor_item = cursor;
        }
        if let Some(effects) = self.effects {
            target.effects = effects;
        }
    }
}

pub struct PlayerStage<'a> {
    owner: &'a mut PlayerStore,
    edits: BTreeMap<PlayerId, PlayerEdit>,
}

impl PlayerStage<'_> {
    fn edit(&mut self, id: PlayerId) -> Result<(&PlayerRecord, &mut PlayerEdit), StoreError> {
        let original = self
            .owner
            .players
            .get(&id)
            .ok_or(StoreError::MissingPlayer)?;
        if original.restore_pending {
            return Err(StoreError::RestoreClosed);
        }
        let edit = self
            .edits
            .entry(id)
            .or_insert_with(|| PlayerEdit::new(original));
        Ok((original, edit))
    }

    /// R20 adapter over the real player's lazily staged inventory. Dropping the
    /// stage discards all changes; only the executor can install via CommitMint.
    pub fn inventory(&mut self, id: PlayerId) -> Result<EngineInventory<'_>, StoreError> {
        let (original, edit) = self.edit(id)?;
        Ok(edit.inventory_edit(original))
    }

    /// Selected hotbar changes use the actual inventory owner and its tool
    /// epoch; they do not alter the slot-content revision.
    pub fn select_hotbar(&mut self, id: PlayerId, slot: SlotIndex) -> Result<bool, StoreError> {
        let (original, edit) = self.edit(id)?;
        Ok(edit.inventory_edit(original).select_hotbar(slot)?)
    }

    /// Cursor content is an independent CAS state owner field, not a slot.
    pub fn set_cursor(
        &mut self,
        id: PlayerId,
        item: Option<ItemStack>,
    ) -> Result<bool, StoreError> {
        if item.as_ref().is_some_and(|stack| stack.count == 0) {
            return Err(StoreError::InvalidInput);
        }
        let (original, edit) = self.edit(id)?;
        let current = edit.cursor.as_ref().unwrap_or(&original.cursor_item);
        if current == &item {
            return Ok(false);
        }
        edit.cursor = Some(item);
        Ok(true)
    }

    /// Apply to scratch only. The caller discards the entire stage on any
    /// rejection, prevalidates all index changes, and installs with CommitMint.
    #[expect(
        clippy::too_many_lines,
        reason = "existing exhaustive operation path, split at the next owner change"
    )]
    pub fn apply(&mut self, op: &StateOp, cause: MutationCause) -> Result<bool, StoreError> {
        match op {
            StateOp::SelectPlayerHotbar { player, slot } => {
                self.select_hotbar(*player, SlotIndex(*slot))
            }
            StateOp::SetPlayerCursor { player, item } => self.set_cursor(*player, item.clone()),
            StateOp::SetPlayerSlot { player, slot, item } => {
                let (original, edit) = self.edit(*player)?;
                Ok(edit
                    .inventory_edit(original)
                    .set_slot(*slot, item.clone())?)
            }
            StateOp::DamagePlayerHeldTool {
                player,
                delta,
                max_damage,
            } => {
                let (original, edit) = self.edit(*player)?;
                Ok(edit
                    .inventory_edit(original)
                    .damage_held_tool(*delta, *max_damage)?
                    != ToolDamageResult::Unchanged)
            }
            StateOp::GivePlayerItem {
                player,
                item,
                max_stack,
            } => {
                let (original, edit) = self.edit(*player)?;
                let (_, remainder) = edit
                    .inventory_read(original)
                    .plan_give_item(item.clone(), *max_stack)?;
                if remainder.is_some() {
                    return Err(StoreError::InventoryRemainder);
                }
                let mut inventory = edit.inventory_edit(original);
                let before = inventory.revision();
                if inventory.give_item(item.clone(), *max_stack)?.is_some() {
                    return Err(StoreError::InventoryRemainder);
                }
                Ok(inventory.revision() != before)
            }
            StateOp::ClearPlayerInventory { player } => {
                let (original, edit) = self.edit(*player)?;
                Ok(edit.inventory_edit(original).clear()? != 0)
            }
            StateOp::SetPlayerPosition {
                player,
                position,
                rotation,
                on_ground,
            } => {
                if !valid_pose(*position, *rotation) {
                    return Err(StoreError::InvalidInput);
                }
                let (_, edit) = self.edit(*player)?;
                let ground = on_ground.unwrap_or(edit.on_ground);
                let changed =
                    edit.pos != *position || edit.rot != *rotation || edit.on_ground != ground;
                edit.pos = *position;
                edit.rot = *rotation;
                edit.on_ground = ground;
                Ok(changed)
            }
            StateOp::SetPlayerGameMode { player, mode } => {
                let (_, edit) = self.edit(*player)?;
                let changed = edit.mode != *mode;
                edit.mode = *mode;
                Ok(changed)
            }
            StateOp::SetPlayerFlight {
                player,
                allow_flight,
                flying,
            } => {
                let (_, edit) = self.edit(*player)?;
                if (cause == MutationCause::PlayerAction && *allow_flight != edit.allow_flight)
                    || (*flying
                        && !*allow_flight
                        && !matches!(edit.mode, GameMode::Creative | GameMode::Spectator))
                {
                    return Err(StoreError::FlightPermission);
                }
                let changed = edit.allow_flight != *allow_flight || edit.flying != *flying;
                edit.allow_flight = *allow_flight;
                edit.flying = *flying;
                Ok(changed)
            }
            StateOp::ApplyMobEffect {
                player,
                effect,
                amplifier,
                duration_ticks,
            } => {
                if *duration_ticks == 0 {
                    return Err(StoreError::InvalidInput);
                }
                let (original, edit) = self.edit(*player)?;
                let effects = edit.effects.get_or_insert_with(|| original.effects.clone());
                let next = ActiveEffect {
                    effect: *effect,
                    amplifier: *amplifier,
                    remaining_ticks: *duration_ticks,
                };
                match effects.binary_search_by_key(effect, |current| current.effect) {
                    Ok(index) => {
                        let changed = effects[index] != next;
                        effects[index] = next;
                        Ok(changed)
                    }
                    Err(index) => {
                        effects.insert(index, next);
                        Ok(true)
                    }
                }
            }
            StateOp::RemoveMobEffect { player, effect } => {
                let (original, edit) = self.edit(*player)?;
                let effects = edit.effects.get_or_insert_with(|| original.effects.clone());
                let before = effects.len();
                if let Some(effect) = effect {
                    effects.retain(|current| current.effect != *effect);
                } else {
                    effects.clear();
                }
                Ok(effects.len() != before)
            }
            StateOp::BeginMining {
                player,
                target,
                expected_state,
                start_tick,
                held_slot,
                tool_epoch,
                progress,
            } => {
                let (original, edit) = self.edit(*player)?;
                let inventory = edit.inventory_read(original);
                if !progress.is_finite()
                    || *progress < 0.0
                    || inventory.held_slot() != *held_slot
                    || inventory.tool_swap_epoch() != *tool_epoch
                {
                    return Err(StoreError::InvalidMiningState);
                }
                edit.set_mining(MiningState::Mining {
                    target: *target,
                    expected_state: *expected_state,
                    progress: *progress,
                    start_tick: *start_tick,
                    held_slot: held_slot.0,
                    tool_epoch: *tool_epoch,
                })
            }
            StateOp::UpdateMiningProgress {
                player,
                progress,
                delayed,
            } => {
                if !progress.is_finite() || *progress < 0.0 {
                    return Err(StoreError::InvalidMiningState);
                }
                let (original, edit) = self.edit(*player)?;
                let (target, expected_state, start_tick, held_slot, tool_epoch) =
                    match edit.mining.state {
                        MiningState::Mining {
                            target,
                            expected_state,
                            start_tick,
                            held_slot,
                            tool_epoch,
                            ..
                        } => (
                            target,
                            expected_state,
                            start_tick,
                            SlotIndex(held_slot),
                            tool_epoch,
                        ),
                        MiningState::DelayedDestroy {
                            target,
                            expected_state,
                            start_tick,
                            held_slot,
                            tool_epoch,
                            ..
                        } => (target, expected_state, start_tick, held_slot, tool_epoch),
                        MiningState::Idle | MiningState::AwaitingCommit { .. } => {
                            return Err(StoreError::InvalidMiningState);
                        }
                    };
                let inventory = edit.inventory_read(original);
                if inventory.held_slot() != held_slot || inventory.tool_swap_epoch() != tool_epoch {
                    return Err(StoreError::InvalidMiningState);
                }
                let state = if *delayed {
                    MiningState::DelayedDestroy {
                        target,
                        expected_state,
                        start_tick,
                        held_slot,
                        tool_epoch,
                        progress: *progress,
                    }
                } else {
                    MiningState::Mining {
                        target,
                        expected_state,
                        start_tick,
                        held_slot: held_slot.0,
                        tool_epoch,
                        progress: *progress,
                    }
                };
                edit.set_mining(state)
            }
            StateOp::ClearMining { player } => self.edit(*player)?.1.set_mining(MiningState::Idle),
            StateOp::SetBlock { .. }
            | StateOp::SpawnItemDrop { .. }
            | StateOp::DespawnEntity { .. }
            | StateOp::SetDropStack { .. }
            | StateOp::TickDropTimers { .. }
            | StateOp::SetContainerSlot { .. }
            | StateOp::SetBlockEntityField { .. }
            | StateOp::PlaceBlockEntity { .. }
            | StateOp::UpdateBlockEntityState { .. }
            | StateOp::RemoveBlockEntity { .. }
            | StateOp::SetDropMotion { .. } => Err(StoreError::WrongOperation),
        }
    }

    /// Net state effect, not merely the presence of a successful operation.
    pub fn has_changes(&self) -> bool {
        self.edits.iter().any(|(id, edit)| {
            edit.differs(
                self.owner
                    .players
                    .get(id)
                    .expect("staged player is still present"),
            )
        })
    }

    pub fn spatial_changes(&self) -> Vec<SpatialChange> {
        self.edits
            .iter()
            .filter_map(|(&id, edit)| {
                let from = self
                    .owner
                    .players
                    .get(&id)
                    .expect("staged player is still present")
                    .pos;
                (from != edit.pos).then_some(SpatialChange::Relocate {
                    from: SpatialEntry {
                        id: SpatialId::Player(id),
                        position: from,
                    },
                    to: edit.pos,
                })
            })
            .collect()
    }

    /// Install after all state/index stages validate, within the single commit.
    /// Holding the unique owner borrow prevents intervening record replacement.
    pub fn commit(self, _mint: &CommitMint) {
        for (id, edit) in self.edits {
            let record = self
                .owner
                .players
                .get_mut(&id)
                .expect("staged player is still present");
            let was_active = record.mining.state.target().is_some();
            let had_effects = !record.effects.is_empty();
            let wire_changed = record.mode != edit.mode
                || edit
                    .effects
                    .as_ref()
                    .is_some_and(|effects| effects != &record.effects);
            let old_cell = player_cell(record.pos);
            let cell_changed = old_cell.is_none() || old_cell != player_cell(edit.pos);
            let old_chunk = player_chunk(record.pos);
            let chunk_changed = old_chunk.is_none() || old_chunk != player_chunk(edit.pos);
            edit.install(record);
            if wire_changed {
                bump_owner_rev(
                    &mut self.owner.wire_state_rev,
                    &mut self.owner.owner_revisions_wrapped,
                );
            }
            if cell_changed {
                bump_owner_rev(
                    &mut self.owner.cell_rev,
                    &mut self.owner.owner_revisions_wrapped,
                );
            }
            if chunk_changed {
                bump_owner_rev(
                    &mut self.owner.chunk_rev,
                    &mut self.owner.owner_revisions_wrapped,
                );
            }
            let active = record.mining.state.target().is_some();
            if active != was_active {
                if active {
                    self.owner.active_miners.insert(id);
                } else {
                    self.owner.active_miners.remove(&id);
                }
            }
            let has_effects = !record.effects.is_empty();
            if has_effects != had_effects {
                if has_effects {
                    self.owner.active_effect_players.insert(id);
                } else {
                    self.owner.active_effect_players.remove(&id);
                }
            }
        }
    }
}

/// Real sealed inventory adapter. No independently allocated inventory or
/// direct writable slot exposure.
pub struct EngineInventory<'a> {
    inventory: &'a mut InventoryBox,
}

impl InventoryRead for EngineInventory<'_> {
    fn slot(&self, slot: SlotIndex) -> Option<&ItemStack> {
        self.inventory.slot(slot)
    }
    fn held_slot(&self) -> SlotIndex {
        self.inventory.held_slot()
    }
    fn revision(&self) -> InventoryRev {
        self.inventory.revision()
    }
    fn tool_swap_epoch(&self) -> u64 {
        self.inventory.tool_swap_epoch()
    }
}

impl InventoryContractStore for EngineInventory<'_> {
    fn set_slot(
        &mut self,
        slot: SlotIndex,
        item: Option<ItemStack>,
    ) -> Result<bool, InventoryError> {
        self.inventory.set_slot(slot, item)
    }
    fn select_hotbar(&mut self, slot: SlotIndex) -> Result<bool, InventoryError> {
        self.inventory.select_hotbar(slot)
    }
    fn give_item(
        &mut self,
        stack: ItemStack,
        max_stack: u16,
    ) -> Result<Option<ItemStack>, InventoryError> {
        self.inventory.give_item(stack, max_stack)
    }
    fn clear(&mut self) -> Result<u64, InventoryError> {
        self.inventory.clear()
    }
    fn damage_held_tool(
        &mut self,
        delta: u32,
        max_damage: u32,
    ) -> Result<ToolDamageResult, InventoryError> {
        self.inventory.damage_held_tool(delta, max_damage)
    }
}

/// Move-only preflight-verified single-player pose update for zero-alloc
/// movement commits. Cannot be cloned, mutated, or replayed across commits.
#[derive(Debug)]
pub(crate) struct PreparedPlayerMove {
    player: PlayerId,
    from: Vec3d,
    to: Vec3d,
    rot: Rotation,
    on_ground: bool,
}

impl PreparedPlayerMove {
    pub(crate) fn from(&self) -> Vec3d {
        self.from
    }
    pub(crate) fn to(&self) -> Vec3d {
        self.to
    }
}
