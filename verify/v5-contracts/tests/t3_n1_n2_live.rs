//! N1/N2 black-box contracts: actual executable/receipt identity, real
//! Protocol 777 TCP packets, and actual process/plugin lifecycle receipts.
//! This oracle never instantiates an engine or writes player/world fixtures
//! into authoritative state files.

use arrow_protocol::generated::{blocks, packet_ids::play, registries};
use arrow_protocol::packets::chunk::{
    DEFAULT_MIN_Y, DEFAULT_SECTION_COUNT, MAX_CHUNK_SECTION_BUFFER_BYTES, block_section_index,
    global_block_state_bits,
};
use arrow_protocol::packets::inventory::{
    ContainerSetContent, ContainerSetSlot, DataComponent, ItemStack, SetCarriedItemC2S, SetHeldSlot,
};
use arrow_protocol::packets::play::{
    BlockChangedAck, BlockFace, BlockUpdate, InteractionHand, PlayerAbilityFlags,
    PlayerPositionFlags, UseItemOn,
};
use arrow_protocol::packets::play_ext::{
    ArrowWire26_3, METADATA_SERIALIZERS_26_3, MetadataValue, SetEntityMetadata,
    entity_metadata_index,
};
use arrow_protocol::packets::play_s2c_combat_effects::{
    RemoveMobEffectS2C, TakeItemEntityS2C, UpdateMobEffectS2C,
};
use arrow_protocol::packets::play_s2c_world_blocks::{
    PaletteRules, PalettedPayload, read_combined_chunk_coords,
};
use arrow_protocol::{BlockPos, NbtTag, PacketReader, RawPacket, ServerboundPacket};
use bytes::BytesMut;
use glam::DVec3;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::process::Command;
use uuid::Uuid;
use v5_contracts::{EngineIdentity, TestClient, verify_server_identity};

const WIRE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OBSERVED_BYTES: usize = 128 * 1024 * 1024;
const MAX_OBSERVED_PACKETS: usize = 32 * 1024;

struct Observation {
    at: Instant,
    packet: RawPacket,
}

/// Retain actual Play observations, including automatically answered control
/// frames. Each action waits for fresh frames after a cursor, never a prior
/// packet with a matching ID. A timeout/EOF is a failure, not a skipped case.
struct Peer {
    client: TestClient,
    history: Vec<Observation>,
    bytes_seen: usize,
}

impl Peer {
    async fn connect(addr: SocketAddr, name: &str) -> Self {
        let client = TestClient::connect_and_login(addr, name)
            .await
            .expect("real Protocol 777 login/configuration/Play Login");
        Self {
            client,
            history: Vec::new(),
            bytes_seen: 0,
        }
    }

    fn cursor(&self) -> usize {
        self.history.len()
    }

    async fn receive_one(&mut self, timeout: Duration) -> bool {
        let Some(packet) = self
            .client
            .recv_packet_timeout(timeout)
            .await
            .expect("actual TCP receive/control reply")
        else {
            return false;
        };
        assert_ne!(
            packet.id,
            play::clientbound::DISCONNECT,
            "server unexpectedly disconnected: {:?}",
            packet.payload
        );
        self.bytes_seen = self
            .bytes_seen
            .checked_add(packet.payload.len())
            .expect("wire observation byte counter");
        assert!(
            self.bytes_seen <= MAX_OBSERVED_BYTES && self.history.len() < MAX_OBSERVED_PACKETS,
            "bounded wire evidence exceeded"
        );
        self.history.push(Observation {
            at: Instant::now(),
            packet,
        });
        true
    }

    async fn wait_for(
        &mut self,
        mut from: usize,
        description: &str,
        mut predicate: impl FnMut(&RawPacket) -> bool,
    ) -> usize {
        let deadline = Instant::now() + WIRE_TIMEOUT;
        loop {
            while from < self.history.len() {
                if predicate(&self.history[from].packet) {
                    return from;
                }
                from += 1;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out awaiting server evidence: {description}; received {} Play packets",
                self.history.len()
            );
            self.receive_one(remaining.min(Duration::from_millis(250)))
                .await;
        }
    }

    /// Observe a specified negative/timing window while servicing the real
    /// connection. The caller can inspect all packets captured in the window.
    async fn observe_for(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            self.receive_one(remaining.min(Duration::from_millis(250)))
                .await;
        }
    }

    async fn select_hotbar(&mut self, slot: i32) {
        let mut payload = BytesMut::new();
        SetCarriedItemC2S { slot }
            .encode_body(&mut payload)
            .expect("real hotbar C2S codec");
        self.client
            .send_packet(SetCarriedItemC2S::PACKET_ID, &payload)
            .await
            .expect("send hotbar selection over TCP");
    }

    async fn use_item_on(&mut self, location: BlockPos, face: BlockFace, sequence: i32) {
        let mut payload = BytesMut::new();
        let (cursor_x, cursor_y, cursor_z) = match face {
            BlockFace::Down => (0.5, 0.0, 0.5),
            BlockFace::Up => (0.5, 1.0, 0.5),
            BlockFace::North => (0.5, 0.5, 0.0),
            BlockFace::South => (0.5, 0.5, 1.0),
            BlockFace::West => (0.0, 0.5, 0.5),
            BlockFace::East => (1.0, 0.5, 0.5),
        };
        UseItemOn {
            hand: InteractionHand::MainHand,
            location,
            face,
            cursor_x,
            cursor_y,
            cursor_z,
            inside: false,
            world_border_hit: false,
            sequence,
        }
        .encode(&mut payload)
        .expect("real UseItemOn C2S codec");
        self.client
            .send_packet(UseItemOn::PACKET_ID, &payload)
            .await
            .expect("send item transform over TCP");
    }
}

fn require_end(r: &PacketReader<'_>, packet: &RawPacket) {
    assert!(
        r.is_empty(),
        "packet {} had {} unconsumed bytes",
        packet.id,
        r.remaining()
    );
}

#[derive(Clone, Copy, Debug)]
struct PositionEvidence {
    teleport_id: i32,
    position: DVec3,
    yaw: f32,
    pitch: f32,
    flags: PlayerPositionFlags,
}

fn player_position(packet: &RawPacket) -> Option<PositionEvidence> {
    if packet.id != play::clientbound::PLAYER_POSITION {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let teleport_id = r.read_varint().expect("teleport ID");
    let position = r.read_dvec3().expect("self position");
    let motion = r.read_dvec3().expect("self delta motion");
    let yaw = r.read_f32().expect("self yaw");
    let pitch = r.read_f32().expect("self pitch");
    let flags = PlayerPositionFlags::from_bits(r.read_i32().expect("self flags"))
        .expect("actual 777 position flags");
    require_end(&r, packet);
    assert!(position.is_finite() && motion.is_finite() && yaw.is_finite() && pitch.is_finite());
    Some(PositionEvidence {
        teleport_id,
        position,
        yaw,
        pitch,
        flags,
    })
}

fn login_entity(packet: &RawPacket) -> Option<i32> {
    if packet.id != play::clientbound::LOGIN {
        return None;
    }
    // TestClient already validates the full official 26.3 PlayLogin body.
    Some(
        PacketReader::new(&packet.payload)
            .read_i32()
            .expect("own PlayLogin entity ID"),
    )
}

#[derive(Clone, Copy, Debug)]
struct SpawnEvidence {
    id: i32,
    uuid: Uuid,
    kind: i32,
    position: DVec3,
}

fn spawned_entity(packet: &RawPacket) -> Option<SpawnEvidence> {
    if packet.id != play::clientbound::ADD_ENTITY {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let id = r.read_varint().expect("entity ID");
    let uuid = r.read_uuid().expect("entity UUID");
    let kind = r.read_varint().expect("entity type ID");
    let position = r.read_dvec3().expect("entity spawn position");
    let velocity = r.read_lp_vec3().expect("entity spawn velocity");
    r.read_angle().expect("pitch");
    r.read_angle().expect("yaw");
    r.read_angle().expect("head yaw");
    r.read_varint().expect("spawn data");
    require_end(&r, packet);
    assert!(position.is_finite() && velocity.is_finite());
    Some(SpawnEvidence {
        id,
        uuid,
        kind,
        position,
    })
}

fn entity_position(packet: &RawPacket) -> Option<(i32, DVec3, PlayerPositionFlags)> {
    if packet.id != play::clientbound::TELEPORT_ENTITY {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let id = r.read_varint().expect("observer entity ID");
    let position = r.read_dvec3().expect("observer entity position");
    let motion = r.read_dvec3().expect("observer delta motion");
    let yaw = r.read_f32().expect("observer yaw");
    let pitch = r.read_f32().expect("observer pitch");
    let flags = PlayerPositionFlags::from_bits(r.read_i32().expect("observer flags"))
        .expect("actual 777 flags");
    r.read_bool().expect("observer ground state");
    require_end(&r, packet);
    assert!(position.is_finite() && motion.is_finite() && yaw.is_finite() && pitch.is_finite());
    Some((id, position, flags))
}

fn metadata_stack(packet: &RawPacket, expected_entity: i32) -> Option<ItemStack> {
    if packet.id != play::clientbound::SET_ENTITY_DATA {
        return None;
    }
    if PacketReader::new(&packet.payload)
        .read_varint()
        .expect("metadata entity ID")
        != expected_entity
    {
        return None;
    }
    let metadata = SetEntityMetadata::decode_payload(
        &ArrowWire26_3,
        METADATA_SERIALIZERS_26_3,
        &packet.payload,
    )
    .expect("actual ItemEntity metadata");
    match metadata
        .metadata
        .entries()
        .get(&entity_metadata_index::ITEM_ENTITY_STACK)
    {
        Some(MetadataValue::Slot(stack)) => Some(stack.clone()),
        _ => None,
    }
}

fn removed_entity(packet: &RawPacket, id: i32) -> bool {
    if packet.id != play::clientbound::REMOVE_ENTITIES {
        return false;
    }
    let mut r = PacketReader::new(&packet.payload);
    let ids = r
        .read_vec(4096, |r| r.read_varint())
        .expect("actual removal IDs");
    require_end(&r, packet);
    ids.contains(&id)
}

fn pickup(packet: &RawPacket) -> Option<TakeItemEntityS2C> {
    (packet.id == play::clientbound::TAKE_ITEM_ENTITY).then(|| {
        TakeItemEntityS2C::decode(&mut PacketReader::new(&packet.payload))
            .expect("actual pickup animation")
    })
}

fn block_update(packet: &RawPacket) -> Option<BlockUpdate> {
    if packet.id != play::clientbound::BLOCK_UPDATE {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let value = BlockUpdate::decode(&mut r).expect("actual block readback");
    require_end(&r, packet);
    Some(value)
}

fn ack(packet: &RawPacket) -> Option<i32> {
    if packet.id != play::clientbound::BLOCK_CHANGED_ACK {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let value = BlockChangedAck::decode(&mut r).expect("actual block acknowledgement");
    require_end(&r, packet);
    Some(value.sequence)
}

fn abilities(packet: &RawPacket) -> Option<PlayerAbilityFlags> {
    if packet.id != play::clientbound::PLAYER_ABILITIES {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let flags = PlayerAbilityFlags::from_bits(r.read_u8().expect("ability flags"))
        .expect("known ability flags");
    let speed = r.read_f32().expect("flight speed");
    let fov = r.read_f32().expect("FOV modifier");
    require_end(&r, packet);
    assert!(speed.is_finite() && fov.is_finite());
    Some(flags)
}

fn effect(packet: &RawPacket) -> Option<UpdateMobEffectS2C> {
    (packet.id == play::clientbound::UPDATE_MOB_EFFECT).then(|| {
        UpdateMobEffectS2C::decode(&mut PacketReader::new(&packet.payload))
            .expect("actual effect state")
    })
}

fn text_contains(tag: &NbtTag, marker: &str) -> bool {
    match tag {
        NbtTag::String(text) => text.contains(marker),
        NbtTag::List(tags) => tags.iter().any(|tag| text_contains(tag, marker)),
        NbtTag::Compound(tags) => tags
            .entries()
            .iter()
            .any(|(_, tag)| text_contains(tag, marker)),
        _ => false,
    }
}

fn non_overlay_system_chat(packet: &RawPacket) -> Option<NbtTag> {
    if packet.id != play::clientbound::SYSTEM_CHAT {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let component = NbtTag::decode_network(&mut r).expect("actual SystemChat component");
    let overlay = r.read_bool().expect("overlay flag");
    require_end(&r, packet);
    (!overlay).then_some(component)
}

fn chat_contains(packet: &RawPacket, marker: &str) -> bool {
    non_overlay_system_chat(packet).is_some_and(|component| text_contains(&component, marker))
}

/// Reconstruct the observed player container from a real complete packet then
/// its subsequent explicit slot deltas. Absence is not an empty inventory.
fn inventory_snapshot(history: &[Observation]) -> Option<BTreeMap<i16, ItemStack>> {
    let mut slots = None::<BTreeMap<i16, ItemStack>>;
    for observation in history {
        let packet = &observation.packet;
        let mut r = PacketReader::new(&packet.payload);
        match packet.id {
            play::clientbound::CONTAINER_SET_CONTENT => {
                let content =
                    ContainerSetContent::decode_body(&mut r).expect("actual container snapshot");
                require_end(&r, packet);
                if content.container_id == 0 {
                    slots = Some(
                        content
                            .items
                            .into_iter()
                            .enumerate()
                            .map(|(idx, stack)| {
                                (i16::try_from(idx).expect("wire slot index"), stack)
                            })
                            .collect(),
                    );
                }
            }
            play::clientbound::CONTAINER_SET_SLOT => {
                let delta = ContainerSetSlot::decode_body(&mut r).expect("actual slot update");
                require_end(&r, packet);
                if delta.container_id == 0
                    && delta.slot >= 0
                    && let Some(slots) = slots.as_mut()
                {
                    slots.insert(delta.slot, delta.item);
                }
            }
            _ => {}
        }
    }
    slots
}

fn selected_slot(packet: &RawPacket) -> Option<i32> {
    if packet.id != play::clientbound::SET_HELD_SLOT {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let slot = SetHeldSlot::decode_body(&mut r).expect("actual selected-slot synchronization");
    require_end(&r, packet);
    Some(slot.slot)
}

fn item_count(stack: &ItemStack, name: &str) -> i32 {
    let id = registries::item::by_name(name).expect("official item registry name");
    match stack {
        ItemStack::Present { item_id, count, .. } if *item_id == id => *count,
        _ => 0,
    }
}

fn item_damage_patch(stack: &ItemStack) -> Option<i32> {
    match stack {
        ItemStack::Present { patch, .. } => {
            patch.added.iter().find_map(|component| match component {
                DataComponent::Damage(damage) => Some(*damage),
                _ => None,
            })
        }
        ItemStack::Empty => None,
    }
}

fn nonnegative(n: i32, max: usize, field: &str) -> usize {
    let n = usize::try_from(n).unwrap_or_else(|_| panic!("negative {field}"));
    assert!(n <= max, "{field} exceeds bounded wire size");
    n
}

/// Skip only the structurally observed biome container to reach the next
/// block section; the client does not claim biome parity. Indirect vs direct
/// entry widths come from the actual 26.3 frame, not guessed registry IDs.
fn skip_biomes(r: &mut PacketReader<'_>) {
    let bits = r.read_u8().expect("biome bits");
    if bits == 0 {
        nonnegative(
            r.read_varint().expect("single biome ID"),
            i32::MAX as usize,
            "biome ID",
        );
        return;
    }
    assert!(bits <= 31, "invalid biome palette bits");
    if (1..=3).contains(&bits) {
        let count = nonnegative(
            r.read_varint().expect("biome palette length"),
            1usize << bits,
            "biome palette",
        );
        assert!(count > 0);
        for _ in 0..count {
            nonnegative(
                r.read_varint().expect("biome palette ID"),
                i32::MAX as usize,
                "biome ID",
            );
        }
    }
    let words = 64_usize.div_ceil(64 / usize::from(bits));
    r.read_bytes(words * 8).expect("non-spanning biome words");
}

fn palette_state(palette: &PalettedPayload, index: usize) -> i32 {
    match palette {
        PalettedPayload::Single(id) => *id,
        PalettedPayload::Indirect {
            bits,
            palette,
            words,
        } => {
            let per_word = 64 / usize::from(*bits);
            let mask = (1u64 << *bits) - 1;
            palette[((words[index / per_word] >> ((index % per_word) * usize::from(*bits))) & mask)
                as usize]
        }
        PalettedPayload::Global { bits, words } => {
            let per_word = 64 / usize::from(*bits);
            let mask = (1u64 << *bits) - 1;
            ((words[index / per_word] >> ((index % per_word) * usize::from(*bits))) & mask) as i32
        }
    }
}

/// Read a block from the real initial Overworld chunk packet, independently
/// of mutation acknowledgements. Only the target block is asserted, not the
/// entirety of biome/light/heightmap parity. Never query filesystem state in
/// lieu of this wire snapshot when proving restart visibility.
fn chunk_block(packet: &RawPacket, target: BlockPos) -> Option<i32> {
    if packet.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let coords = read_combined_chunk_coords(&mut r).expect("actual combined chunk coordinates");
    if coords != (target.x.div_euclid(16), target.z.div_euclid(16)) {
        return None;
    }
    let section = usize::try_from((target.y - DEFAULT_MIN_Y).div_euclid(16))
        .expect("target Overworld section");
    assert!(section < DEFAULT_SECTION_COUNT);
    let heightmap_count = nonnegative(r.read_varint().expect("heightmap count"), 64, "heightmaps");
    for _ in 0..heightmap_count {
        r.read_varint().expect("heightmap type");
        let words = nonnegative(
            r.read_varint().expect("heightmap words"),
            4096,
            "heightmap words",
        );
        r.read_bytes(words * 8).expect("heightmap bytes");
    }
    let len = nonnegative(
        r.read_varint().expect("section byte length"),
        MAX_CHUNK_SECTION_BUFFER_BYTES,
        "chunk section bytes",
    );
    let mut sections = PacketReader::new(r.read_bytes(len).expect("actual section byte buffer"));
    let rules = PaletteRules {
        cells: 4096,
        min_indirect: 4,
        max_indirect: 8,
        global_bits: global_block_state_bits(),
    };
    for idx in 0..=section {
        let blocks = sections.read_i16().expect("section non-empty block count");
        let fluids = sections.read_i16().expect("section fluid count");
        assert!((0..=4096).contains(&blocks) && (0..=4096).contains(&fluids));
        let palette = PalettedPayload::read(&mut sections, rules, &|id| {
            blocks::block_state_info(id).is_some()
        })
        .expect("actual block palette");
        if idx == section {
            let offset = block_section_index(
                target.x.rem_euclid(16) as usize,
                target.y.rem_euclid(16) as usize,
                target.z.rem_euclid(16) as usize,
            );
            return Some(palette_state(&palette, offset));
        }
        skip_biomes(&mut sections);
    }
    unreachable!("validated target section was not reached")
}

fn official_state(name: &str) -> i32 {
    blocks::default_state_id(name).expect("official generated block-state ID")
}

fn total_item(slots: &BTreeMap<i16, ItemStack>, item: &str) -> i32 {
    slots.values().map(|stack| item_count(stack, item)).sum()
}

fn slot_for(slots: &BTreeMap<i16, ItemStack>, item: &str) -> Option<i16> {
    slots
        .iter()
        .find_map(|(index, stack)| (item_count(stack, item) > 0).then_some(*index))
}

async fn await_inventory(
    peer: &mut Peer,
    from: usize,
    description: &str,
    mut matches: impl FnMut(&BTreeMap<i16, ItemStack>) -> bool,
) -> BTreeMap<i16, ItemStack> {
    let deadline = Instant::now() + WIRE_TIMEOUT;
    loop {
        let fresh_inventory = peer.history[from..].iter().any(|entry| {
            matches!(
                entry.packet.id,
                play::clientbound::CONTAINER_SET_CONTENT | play::clientbound::CONTAINER_SET_SLOT
            )
        });
        if fresh_inventory
            && let Some(slots) = inventory_snapshot(&peer.history)
            && matches(&slots)
        {
            return slots;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out awaiting authoritative inventory: {description}"
        );
        peer.receive_one(remaining.min(Duration::from_millis(250)))
            .await;
    }
}

async fn set_block(peer: &mut Peer, pos: BlockPos, block: &str) -> usize {
    let expected = official_state(block);
    let start = peer.cursor();
    // Exact W7 source grammar: /setblock <x> <y> <z> <block> [replace|keep|destroy].
    peer.client
        .send_command(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z))
        .await
        .expect("real setblock command");
    peer.wait_for(start, "setblock authoritative block update", |p| {
        block_update(p).is_some_and(|update| update.pos == pos && update.block_state_id == expected)
    })
    .await
}

async fn teleport(peer: &mut Peer, player: &str, target: DVec3) -> PositionEvidence {
    let start = peer.cursor();
    // Decimal coordinates avoid the official integer X/Z centering rule.
    peer.client
        .send_command(&format!(
            "tp {player} {:.3} {:.3} {:.3}",
            target.x, target.y, target.z
        ))
        .await
        .expect("real tp command");
    let index = peer
        .wait_for(start, "authoritative self teleport", |p| {
            player_position(p).is_some_and(|position| {
                position.flags.is_empty() && position.position.distance_squared(target) < 1.0e-8
            })
        })
        .await;
    player_position(&peer.history[index].packet).expect("observed teleport")
}

async fn gamemode(peer: &mut Peer, player: &str, mode: &str, allow_flight: bool) {
    let start = peer.cursor();
    peer.client
        .send_command(&format!("gamemode {mode} {player}"))
        .await
        .expect("real gamemode command");
    peer.wait_for(start, "authoritative mode/flight capabilities", |p| {
        abilities(p).is_some_and(|flags| {
            flags.contains(PlayerAbilityFlags::ALLOW_FLYING) == allow_flight
                && flags.contains(PlayerAbilityFlags::CREATIVE_MODE) == (mode == "creative")
                && flags.contains(PlayerAbilityFlags::INVULNERABLE)
                    == matches!(mode, "creative" | "spectator")
        })
    })
    .await;
}

async fn give(peer: &mut Peer, player: &str, item: &str, count: i32) -> BTreeMap<i16, ItemStack> {
    let before = inventory_snapshot(&peer.history).expect("real before-inventory snapshot");
    let expected = total_item(&before, item)
        .checked_add(count)
        .expect("inventory quantity expectation");
    let cursor = peer.cursor();
    peer.client
        .send_command(&format!("give {player} {item} {count}"))
        .await
        .expect("real give command");
    await_inventory(peer, cursor, "give item count", |slots| {
        total_item(slots, item) == expected
    })
    .await
}

async fn clear_item(peer: &mut Peer, player: &str, item: &str) {
    assert!(
        total_item(
            &inventory_snapshot(&peer.history).expect("real before-inventory snapshot"),
            item
        ) > 0
    );
    let cursor = peer.cursor();
    peer.client
        .send_command(&format!("clear {player} {item}"))
        .await
        .expect("real clear command");
    await_inventory(peer, cursor, "clear item count", |slots| {
        total_item(slots, item) == 0
    })
    .await;
}

async fn give_effect(
    peer: &mut Peer,
    player: &str,
    entity: i32,
    name: &str,
    effect_id: i32,
    seconds: u32,
    amplifier: u8,
) {
    let start = peer.cursor();
    peer.client
        .send_command(&format!(
            "effect give {player} {name} {seconds} {amplifier}"
        ))
        .await
        .expect("real effect give command");
    peer.wait_for(start, "authoritative effect packet", |p| {
        effect(p).is_some_and(|effect| {
            effect.entity_id == entity
                && effect.effect_id == effect_id
                && effect.effect_amplifier == i32::from(amplifier)
                && effect.effect_duration_ticks > 0
                && effect.effect_duration_ticks
                    <= i32::try_from(seconds * 20).expect("test effect duration")
        })
    })
    .await;
}

async fn clear_effect(peer: &mut Peer, player: &str, entity: i32, name: &str, effect_id: i32) {
    let start = peer.cursor();
    peer.client
        .send_command(&format!("effect clear {player} {name}"))
        .await
        .expect("real effect clear command");
    peer.wait_for(start, "authoritative effect removal", |p| {
        if p.id != play::clientbound::REMOVE_MOB_EFFECT {
            return false;
        }
        let effect = RemoveMobEffectS2C::decode(&mut PacketReader::new(&p.payload))
            .expect("actual remove effect packet");
        effect.entity_id == entity && effect.effect_id == effect_id
    })
    .await;
}

struct Joined {
    entity_id: i32,
    position: PositionEvidence,
    held_slot: i32,
}

/// A completed TestClient PlayLogin is not enough: observe actual initial
/// self position and the real chunk containing it before sending PlayerLoaded.
async fn join_ready(peer: &mut Peer) -> Joined {
    let login_index = peer
        .wait_for(0, "real Play Login", |p| login_entity(p).is_some())
        .await;
    let entity_id = login_entity(&peer.history[login_index].packet).expect("own entity ID");
    let position_index = peer
        .wait_for(0, "absolute initial self position", |p| {
            player_position(p).is_some_and(|position| position.flags.is_empty())
        })
        .await;
    let position =
        player_position(&peer.history[position_index].packet).expect("observed initial position");
    // Merged ConnectionIo allocates positive, non-reused per-connection IDs;
    // TestClient acknowledges the actual received initial correction.
    assert!(
        position.teleport_id > 0,
        "invalid actual initial teleport ID"
    );
    // W9 cp762 initial wire uses the authoritative inventory held slot before
    // terrain. Retain that value for the restart scenario, never infer it.
    let held_index = peer
        .wait_for(0, "actual initial held slot", |p| {
            selected_slot(p).is_some()
        })
        .await;
    let held_slot =
        selected_slot(&peer.history[held_index].packet).expect("observed actual held slot");
    assert!(
        (0..9).contains(&held_slot),
        "initial hotbar slot out of bounds"
    );
    let chunk = (
        (position.position.x.floor() as i32).div_euclid(16),
        (position.position.z.floor() as i32).div_euclid(16),
    );
    peer.wait_for(0, "actual initial spawn chunk", |p| {
        p.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT
            && read_combined_chunk_coords(&mut PacketReader::new(&p.payload))
                .expect("initial chunk coordinates")
                == chunk
    })
    .await;
    peer.client
        .send_player_loaded()
        .await
        .expect("send loaded after actual terrain observation");
    Joined {
        entity_id,
        position,
        held_slot,
    }
}

async fn visibility_chat_scenario(
    alice: &mut Peer,
    bob: &mut Peer,
    alice_joined: &Joined,
    bob_joined: &Joined,
) {
    let alice_uuid = arrow_protocol::offline_player_uuid("Alice");
    // Bob must actually see Alice's entity; a join event or login success
    // from Alice alone is not observer visibility evidence.
    let add = bob
        .wait_for(0, "Bob sees actual Alice spawn", |p| {
            spawned_entity(p).is_some_and(|spawn| {
                spawn.id == alice_joined.entity_id
                    && spawn.uuid == alice_uuid
                    && spawn.kind == registries::entity_type::PLAYER
            })
        })
        .await;
    let spawn = spawned_entity(&bob.history[add].packet).expect("real Alice entity spawn");
    assert!(
        spawn
            .position
            .distance_squared(bob_joined.position.position)
            <= 128.0 * 128.0
    );

    let target = alice_joined.position.position + DVec3::new(1.0, 0.0, 0.0);
    assert!(target.distance_squared(bob_joined.position.position) <= 128.0 * 128.0);
    let movement_start = bob.cursor();
    alice
        .client
        .send_move(
            target,
            alice_joined.position.yaw,
            alice_joined.position.pitch,
            true,
        )
        .await
        .expect("real Alice movement C2S");
    bob.wait_for(
        movement_start,
        "Bob receives Alice's actual committed movement",
        |p| {
            entity_position(p).is_some_and(|(entity, position, flags)| {
                entity == spawn.id
                    && flags
                        == (PlayerPositionFlags::DELTA_X
                            | PlayerPositionFlags::DELTA_Y
                            | PlayerPositionFlags::DELTA_Z)
                    && position.distance_squared(target) < 1.0e-8
            })
        },
    )
    .await;

    let marker = format!("arrow-t3-chat-{}", Uuid::new_v4());
    let chat_start = bob.cursor();
    alice
        .client
        .send_chat(&marker)
        .await
        .expect("real unsigned offline chat C2S");
    bob.wait_for(
        chat_start,
        "Bob receives Alice's actual SystemChat broadcast",
        |p| chat_contains(p, &marker),
    )
    .await;
}

async fn flight_commands_scenario(
    peer: &mut Peer,
    joined: &Joined,
    player: &str,
    non_operator: &mut Peer,
    non_operator_name: &str,
) {
    assert_ne!(
        arrow_protocol::offline_player_uuid(player),
        arrow_protocol::offline_player_uuid(non_operator_name),
        "R308 requires a distinct unlisted loopback offline player"
    );
    await_inventory(peer, 0, "initial player inventory snapshot", |_| true).await;
    ensure_survival(peer, player).await;
    gamemode(peer, player, "creative", true).await;
    let start = peer.cursor();
    peer.client
        .send_abilities_flying(true)
        .await
        .expect("real creative flight toggle");
    peer.wait_for(start, "creative flight applied", |p| {
        abilities(p).is_some_and(|flags| {
            flags.contains(PlayerAbilityFlags::ALLOW_FLYING | PlayerAbilityFlags::FLYING)
        })
    })
    .await;

    gamemode(peer, player, "survival", false).await;
    let start = peer.cursor();
    peer.client
        .send_abilities_flying(true)
        .await
        .expect("real unauthorized survival flight attempt");
    peer.wait_for(
        start,
        "survival flight denied and authoritative abilities resynced",
        |p| {
            abilities(p).is_some_and(|flags| {
                !flags.intersects(
                    PlayerAbilityFlags::FLYING
                        | PlayerAbilityFlags::ALLOW_FLYING
                        | PlayerAbilityFlags::CREATIVE_MODE,
                )
            })
        },
    )
    .await;

    let initial = joined.position.position;
    let target_block = BlockPos::new(
        initial.x.floor() as i32 + 2,
        initial.y.floor() as i32 + 1,
        initial.z.floor() as i32,
    );
    // The actual initial chunk chooses a distinct replacement state; an
    // already-equal setblock is not evidence of a committed state change.
    let initial_chunk = peer
        .wait_for(0, "actual initial target block chunk", |p| {
            chunk_block(p, target_block).is_some()
        })
        .await;
    let current = chunk_block(&peer.history[initial_chunk].packet, target_block)
        .expect("observed initial block at command site");
    let replacement = if current == official_state("minecraft:stone") {
        "minecraft:dirt"
    } else {
        "minecraft:stone"
    };
    set_block(peer, target_block, replacement).await;
    let teleport_target = initial + DVec3::new(0.0, 0.0, 2.0);
    teleport(peer, player, teleport_target).await;
    // R308: the launch allowlist contains only the first player's offline
    // UUID. The second real connection tries the exact same privileged
    // command on the exact same target before the restricted operator does.
    // W7 R315 actual ingress.rs:53-64 wraps PermissionDenied as this exact
    // non-overlay NbtTag::String SystemChat, only to the current recipient.
    // Require fresh exact denial, never a substring or absence of a packet.
    let before = await_inventory(non_operator, 0, "initial non-operator inventory", |_| true).await;
    let give_command = format!("give {non_operator_name} minecraft:stone 5");
    let denied = non_operator.cursor();
    non_operator
        .client
        .send_command(&give_command)
        .await
        .expect("real non-operator command C2S");
    non_operator
        .wait_for(
            denied,
            "actual fail-closed permission rejection",
            |packet| {
                matches!(non_overlay_system_chat(packet), Some(NbtTag::String(text))
            if text == "Command rejected: Command permission denied")
            },
        )
        .await;
    non_operator.observe_for(Duration::from_millis(500)).await;
    assert_eq!(
        inventory_snapshot(&non_operator.history).expect("actual inventory after denied give"),
        before,
        "non-operator command mutated the target inventory"
    );

    // Positive contrast on the same server and target, changing only the
    // command's issuer. Count the actual authorized delta, and exercise
    // /clear through the same restricted operator on that target.
    let expected_count = total_item(&before, "minecraft:stone")
        .checked_add(5)
        .expect("give quantity");
    let accepted = non_operator.cursor();
    peer.client
        .send_command(&give_command)
        .await
        .expect("real restricted-operator give C2S");
    await_inventory(
        non_operator,
        accepted,
        "actual authorized give on the same target",
        |slots| total_item(slots, "minecraft:stone") == expected_count,
    )
    .await;
    let cleared = non_operator.cursor();
    peer.client
        .send_command(&format!("clear {non_operator_name} minecraft:stone"))
        .await
        .expect("real restricted-operator clear C2S");
    await_inventory(
        non_operator,
        cleared,
        "actual authorized clear on the same target",
        |slots| total_item(slots, "minecraft:stone") == 0,
    )
    .await;
    // Pinned 26.3 registries.json: minecraft:mob_effect minecraft:speed = 0.
    give_effect(peer, player, joined.entity_id, "minecraft:speed", 0, 30, 1).await;
    clear_effect(peer, player, joined.entity_id, "minecraft:speed", 0).await;
}

/// W4's actual 26.3 contract uses early STOP -> delayed destroy, with
/// continued server-owned mining ticks. Measure actual TCP receipt time of
/// authoritative AIR, not a formula, fabricated tick counter, or sleep.
struct BreakEvidence {
    since: usize,
    elapsed: Duration,
}

async fn mine_block(
    peer: &mut Peer,
    target: BlockPos,
    start_sequence: i32,
    end_sequence: i32,
) -> BreakEvidence {
    let since = peer.cursor();
    let started = Instant::now();
    peer.client
        .send_dig_start(target, BlockFace::Up, start_sequence)
        .await
        .expect("real START_DESTROY_BLOCK");
    peer.client
        .send_dig_finish(target, BlockFace::Up, end_sequence)
        .await
        .expect("real early STOP_DESTROY_BLOCK");
    let air = official_state("minecraft:air");
    let changed = peer
        .wait_for(
            since,
            "actual mined-block AIR update after server mining ticks",
            |p| {
                block_update(p)
                    .is_some_and(|update| update.pos == target && update.block_state_id == air)
            },
        )
        .await;
    let elapsed = peer.history[changed].at.duration_since(started);
    peer.wait_for(since, "actual finish sequence ACK", |p| {
        ack(p).is_some_and(|sequence| sequence == end_sequence)
    })
    .await;
    BreakEvidence { since, elapsed }
}

async fn cancel_mining(
    peer: &mut Peer,
    target: BlockPos,
    expected_state: i32,
    start_sequence: i32,
    cancel_sequence: i32,
) -> usize {
    let since = peer.cursor();
    peer.client
        .send_dig_start(target, BlockFace::Up, start_sequence)
        .await
        .expect("real mining start before cancel");
    peer.client
        .send_dig_cancel(target, BlockFace::Up, cancel_sequence)
        .await
        .expect("real ABORT_DESTROY_BLOCK");
    peer.wait_for(since, "actual cancel ACK", |p| {
        ack(p).is_some_and(|sequence| sequence == cancel_sequence)
    })
    .await;
    peer.wait_for(
        since,
        "actual cancelled block resync, original state retained",
        |p| {
            block_update(p).is_some_and(|update| {
                update.pos == target && update.block_state_id == expected_state
            })
        },
    )
    .await;
    // A bounded observation window services the socket while checking that
    // the cancelled session does not continue to a later block break.
    peer.observe_for(Duration::from_millis(500)).await;
    assert!(
        !peer.history[since..]
            .iter()
            .any(
                |entry| block_update(&entry.packet).is_some_and(|update| update.pos == target
                    && update.block_state_id == official_state("minecraft:air"))
            ),
        "cancelled break later applied"
    );
    since
}

async fn await_real_drop(
    peer: &mut Peer,
    since: usize,
    target: BlockPos,
    item: &str,
) -> (SpawnEvidence, ItemStack) {
    let center = DVec3::new(
        f64::from(target.x) + 0.5,
        f64::from(target.y) + 0.5,
        f64::from(target.z) + 0.5,
    );
    let index = peer
        .wait_for(since, "real ItemEntity spawn near mined block", |p| {
            spawned_entity(p).is_some_and(|spawn| {
                spawn.kind == registries::entity_type::ITEM
                    && spawn.position.distance_squared(center) < 4.0
            })
        })
        .await;
    let spawn = spawned_entity(&peer.history[index].packet).expect("observed drop");
    let metadata = peer
        .wait_for(index, "actual drop item metadata", |p| {
            metadata_stack(p, spawn.id).is_some_and(|stack| item_count(&stack, item) > 0)
        })
        .await;
    let stack = metadata_stack(&peer.history[metadata].packet, spawn.id)
        .expect("actual drop's wire ItemStack");
    (spawn, stack)
}

async fn pickup_real_drop(
    peer: &mut Peer,
    spawn: SpawnEvidence,
    stack: &ItemStack,
    name: &str,
    yaw: f32,
    pitch: f32,
) {
    let before = inventory_snapshot(&peer.history).expect("actual inventory before pickup");
    let expected = total_item(&before, name)
        .checked_add(item_count(stack, name))
        .expect("pickup quantity conservation");
    let since = peer.cursor();
    peer.client
        .send_move(spawn.position, yaw, pitch, true)
        .await
        .expect("move real player into drop pickup range");
    let after = await_inventory(peer, since, "authoritative pickup item count", |slots| {
        total_item(slots, name) == expected
    })
    .await;
    assert_eq!(total_item(&after, name), expected);
    peer.wait_for(since, "actual picked-up entity removal", |p| {
        removed_entity(p, spawn.id)
    })
    .await;
    // TakeItemEntity is an optional visual, not proof of pickup. If received,
    // it must describe the same real transfer; authoritative inventory and
    // removal above are mandatory regardless of visual backpressure.
    for observation in &peer.history[since..] {
        if let Some(take) = pickup(&observation.packet).filter(|take| take.item_id == spawn.id) {
            assert_eq!(take.amount, item_count(stack, name));
        }
    }
}

struct PersistenceExpectation {
    player_position: DVec3,
    held_slot: i32,
    inventory: BTreeMap<i16, ItemStack>,
    mined: [BlockPos; 2],
    remaining_drop: SpawnEvidence,
    remaining_stack: ItemStack,
}

async fn persistence_before(
    peer: &mut Peer,
    joined: &Joined,
    player: &str,
) -> PersistenceExpectation {
    await_inventory(peer, 0, "initial real player inventory", |_| true).await;
    ensure_survival(peer, player).await;
    let origin = joined.position.position;
    let x = origin.x.floor() as i32;
    let y = origin.y.floor() as i32;
    let z = origin.z.floor() as i32;
    let first = BlockPos::new(x + 3, y, z);
    let second = BlockPos::new(x - 3, y, z);

    // Oak logs are non-XP, hand-harvestable blocks. No direct world or
    // inventory fixture write: both are set through the actual command path.
    // Establish a legitimate grounded pose from actual received terrain,
    // not a direct mutation of the authoritative player state.
    let floor = BlockPos::new(x, y - 1, z);
    assert!(
        peer.history.iter().any(|entry| {
            chunk_block(&entry.packet, floor)
                .is_some_and(|state| state != official_state("minecraft:air"))
        }),
        "actual spawn floor must be loaded and non-air before grounded movement"
    );
    peer.client
        .send_move(origin, joined.position.yaw, joined.position.pitch, true)
        .await
        .expect("real grounded pose C2S before hand mining");
    set_block(peer, first, "minecraft:oak_log").await;
    let broken = mine_block(peer, first, 1, 2).await;
    let (spawn, stack) = await_real_drop(peer, broken.since, first, "minecraft:oak_log").await;
    pickup_real_drop(
        peer,
        spawn,
        &stack,
        "minecraft:oak_log",
        joined.position.yaw,
        joined.position.pitch,
    )
    .await;

    teleport(peer, player, origin).await;
    set_block(peer, second, "minecraft:oak_log").await;
    let broken = mine_block(peer, second, 3, 4).await;
    let (remaining_drop, remaining_stack) =
        await_real_drop(peer, broken.since, second, "minecraft:oak_log").await;

    // Move away from, not into, the uncollected second drop using actual C2S.
    // The persisted position is proved by the restart's wire correction,
    // not by storing an expected position in an in-process fake player.
    let target = origin + DVec3::new(2.0, 0.0, 0.0);
    peer.client
        .send_move(target, joined.position.yaw, joined.position.pitch, true)
        .await
        .expect("real movement before graceful server shutdown");
    peer.observe_for(Duration::from_millis(500)).await;
    assert!(
        !peer.history[broken.since..]
            .iter()
            .any(|observation| removed_entity(&observation.packet, remaining_drop.id)),
        "intended persisted drop was removed before shutdown"
    );
    let inventory = inventory_snapshot(&peer.history).expect("actual inventory before save");
    assert!(total_item(&inventory, "minecraft:oak_log") >= item_count(&stack, "minecraft:oak_log"));
    let held_slot = peer
        .history
        .iter()
        .rev()
        .find_map(|entry| selected_slot(&entry.packet))
        .expect("actual held slot before graceful shutdown");
    PersistenceExpectation {
        player_position: target,
        held_slot,
        inventory,
        mined: [first, second],
        remaining_drop,
        remaining_stack,
    }
}

async fn persistence_after(peer: &mut Peer, joined: &Joined, expected: &PersistenceExpectation) {
    assert!(
        joined
            .position
            .position
            .distance_squared(expected.player_position)
            < 1.0e-8,
        "restart did not restore actual movement position"
    );
    assert_eq!(
        joined.held_slot, expected.held_slot,
        "restart did not restore actual held slot"
    );
    let actual = await_inventory(
        peer,
        0,
        "restored complete real player inventory",
        |slots| slots == &expected.inventory,
    )
    .await;
    assert_eq!(actual, expected.inventory);
    for block in expected.mined {
        let received = peer
            .wait_for(0, "reloaded chunk includes previously mined block", |p| {
                chunk_block(p, block).is_some()
            })
            .await;
        let restored = chunk_block(&peer.history[received].packet, block)
            .expect("actual received block state");
        assert_eq!(
            restored,
            official_state("minecraft:air"),
            "world delta lost across restart at {block:?}"
        );
    }
    // Entity runtime IDs may be assigned anew. Match the genuine remaining
    // drop by actual item stack and its persisted neighborhood, not by an
    // assumed runtime ID. A fresh isolated test world has no other left drop.
    let spawn_index = peer
        .wait_for(
            0,
            "persisted ground drop sent to reconnecting client",
            |p| {
                spawned_entity(p).is_some_and(|spawn| {
                    spawn.kind == registries::entity_type::ITEM
                        && spawn
                            .position
                            .distance_squared(expected.remaining_drop.position)
                            < 9.0
                })
            },
        )
        .await;
    let spawn =
        spawned_entity(&peer.history[spawn_index].packet).expect("actual reloaded ItemEntity");
    peer.wait_for(
        spawn_index,
        "persisted ground drop's exact item and count",
        |p| metadata_stack(p, spawn.id).is_some_and(|stack| stack == expected.remaining_stack),
    )
    .await;
}

fn damage_of(slots: &BTreeMap<i16, ItemStack>, item: &str) -> Option<i32> {
    let index = slot_for(slots, item)?;
    item_damage_patch(slots.get(&index)?)
}

async fn hotbar_tool(peer: &mut Peer, player: &str, previous: Option<&str>, item: &str) {
    if let Some(previous) = previous {
        clear_item(peer, player, previous).await;
    }
    // Fresh/cleared hotbar slot zero is the first free storage slot in the
    // verified InventoryBox give planner. Select through the actual C2S;
    // do not guess a ContainerSetSlot wire-menu-to-native index translation.
    give(peer, player, item, 1).await;
    peer.select_hotbar(0).await;
}

async fn transform(peer: &mut Peer, target: BlockPos, expected_block: &str, sequence: i32) {
    let since = peer.cursor();
    peer.use_item_on(target, BlockFace::Up, sequence).await;
    let state = official_state(expected_block);
    peer.wait_for(since, "actual right-click tool transform", |p| {
        block_update(p).is_some_and(|update| update.pos == target && update.block_state_id == state)
    })
    .await;
    peer.wait_for(since, "actual UseItemOn action ACK", |p| {
        ack(p).is_some_and(|id| id == sequence)
    })
    .await;
}

async fn mining_scenario(peer: &mut Peer, joined: &Joined, player: &str) {
    let initial_slots =
        await_inventory(peer, 0, "initial complete player inventory", |_| true).await;
    if initial_slots
        .values()
        .any(|stack| !matches!(stack, ItemStack::Empty))
    {
        let cursor = peer.cursor();
        peer.client
            .send_command(&format!("clear {player}"))
            .await
            .expect("actual setup clear command");
        await_inventory(
            peer,
            cursor,
            "cleared real inventory before giving tool",
            |slots| {
                slots
                    .values()
                    .all(|stack| matches!(stack, ItemStack::Empty))
            },
        )
        .await;
    }
    ensure_survival(peer, player).await;
    let origin = joined.position.position;
    let target = BlockPos::new(
        origin.x.floor() as i32 + 2,
        origin.y.floor() as i32 + 1,
        origin.z.floor() as i32,
    );
    let above = BlockPos::new(target.x, target.y + 1, target.z);
    let chunk_index = peer
        .wait_for(0, "actual transform-site initial chunk", |p| {
            chunk_block(p, above).is_some()
        })
        .await;
    if chunk_block(&peer.history[chunk_index].packet, above)
        != Some(official_state("minecraft:air"))
    {
        set_block(peer, above, "minecraft:air").await;
    }

    hotbar_tool(peer, player, None, "minecraft:iron_pickaxe").await;
    set_block(peer, target, "minecraft:stone").await;
    let broken = mine_block(peer, target, 1, 2).await;
    // Fresh official iron pickaxe receives its first actual damage component
    // only after the committed, nonzero-hardness block break.
    await_inventory(
        peer,
        broken.since,
        "actual tool durability decrement",
        |slots| damage_of(slots, "minecraft:iron_pickaxe") == Some(1),
    )
    .await;
    let (drop, stack) = await_real_drop(peer, broken.since, target, "minecraft:cobblestone").await;
    pickup_real_drop(
        peer,
        drop,
        &stack,
        "minecraft:cobblestone",
        joined.position.yaw,
        joined.position.pitch,
    )
    .await;
    teleport(peer, player, origin).await;
    let before = inventory_snapshot(&peer.history).expect("actual post-break tool inventory");
    assert_eq!(damage_of(&before, "minecraft:iron_pickaxe"), Some(1));

    set_block(peer, target, "minecraft:stone").await;
    cancel_mining(peer, target, official_state("minecraft:stone"), 3, 4).await;
    let after_cancel =
        inventory_snapshot(&peer.history).expect("observed inventory after cancellation");
    assert_eq!(
        damage_of(&after_cancel, "minecraft:iron_pickaxe"),
        damage_of(&before, "minecraft:iron_pickaxe")
    );

    // Same block, tool, position and early-STOP tick mechanism. The only
    // changed condition is the actual effect. Measure actual AIR arrivals.
    // Pinned official 26.3 mob-effect IDs: haste=2, mining_fatigue=3.
    give_effect(peer, player, joined.entity_id, "minecraft:haste", 2, 30, 1).await;
    let haste = mine_block(peer, target, 5, 6).await;
    clear_effect(peer, player, joined.entity_id, "minecraft:haste", 2).await;
    set_block(peer, target, "minecraft:stone").await;
    give_effect(
        peer,
        player,
        joined.entity_id,
        "minecraft:mining_fatigue",
        3,
        30,
        0,
    )
    .await;
    let fatigue = mine_block(peer, target, 7, 8).await;
    assert!(
        fatigue.elapsed > haste.elapsed + Duration::from_millis(100),
        "actual TCP break completion did not slow: Haste {:?}, Mining Fatigue {:?}",
        haste.elapsed,
        fatigue.elapsed
    );
    clear_effect(
        peer,
        player,
        joined.entity_id,
        "minecraft:mining_fatigue",
        3,
    )
    .await;

    hotbar_tool(
        peer,
        player,
        Some("minecraft:iron_pickaxe"),
        "minecraft:iron_axe",
    )
    .await;
    set_block(peer, target, "minecraft:oak_log").await;
    transform(peer, target, "minecraft:stripped_oak_log", 9).await;
    hotbar_tool(
        peer,
        player,
        Some("minecraft:iron_axe"),
        "minecraft:iron_hoe",
    )
    .await;
    set_block(peer, target, "minecraft:dirt").await;
    transform(peer, target, "minecraft:farmland", 10).await;
    hotbar_tool(
        peer,
        player,
        Some("minecraft:iron_hoe"),
        "minecraft:iron_shovel",
    )
    .await;
    set_block(peer, target, "minecraft:grass_block").await;
    transform(peer, target, "minecraft:dirt_path", 11).await;
}

// W12 R225: values are supplied by its independently recorded trusted
// integrated build. Never derive the *expected* digest from the binary under
// test, choose a random target/debug binary, or skip a missing environment.
struct BuildInputs {
    identity: EngineIdentity,
    expected_sha: String,
    expected_head: String,
    expected_tree: String,
    expected_source_patch: Option<(String, String)>,
    generated_dir: PathBuf,
    reports_dir: PathBuf,
    probe: ProbeBinary,
}

fn required_env(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|error| panic!("required W12 T3 environment {name}: {error}"))
}

fn required_absolute(name: &str) -> PathBuf {
    let value = PathBuf::from(
        std::env::var_os(name).unwrap_or_else(|| panic!("required W12 T3 path {name}")),
    );
    assert!(value.is_absolute(), "{name} must be an absolute path");
    value
        .canonicalize()
        .unwrap_or_else(|error| panic!("cannot canonicalize {name}: {error}"))
}

fn exact_hex(value: &str, length: usize, name: &str) {
    assert_eq!(value.len(), length, "invalid {name} length");
    assert!(
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "{name} must be lowercase hex"
    );
}

fn sha256_file(path: &Path) -> String {
    let mut file =
        File::open(path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    assert!(
        file.metadata().expect("artifact metadata").is_file(),
        "not a regular artifact file: {}",
        path.display()
    );
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).expect("read artifact for SHA256");
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    hex::encode(digest.finalize())
}

fn receipt_text<'a>(receipt: &'a serde_json::Value, key: &str) -> &'a str {
    receipt
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("required trusted build receipt field {key}"))
}

fn receipt_argv<'a>(receipt: &'a serde_json::Value, key: &str) -> Vec<&'a str> {
    let args = receipt
        .get(key)
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("required trusted build receipt argv {key}"));
    assert!(!args.is_empty(), "empty recorded build argv {key}");
    let args: Vec<&str> = args
        .iter()
        .map(|argument| {
            argument
                .as_str()
                .unwrap_or_else(|| panic!("non-string recorded build argument in {key}"))
        })
        .collect();
    assert!(
        !args[0].trim().is_empty(),
        "empty recorded build executable in {key}"
    );
    args
}

/// The immutable receipt's tree and, when supplied, canonical patch digest
/// must match the actual source checkout that compiled this harness. Read Git
/// only; never create a commit or derive an expected digest from the subject.
fn verify_source_receipt(
    expected_head: &str,
    expected_tree: &str,
    source_patch: Option<&(String, String)>,
) {
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("read actual integration checkout");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    let head = git(&["rev-parse", "--verify", "HEAD"]);
    assert_eq!(
        std::str::from_utf8(&head)
            .expect("actual HEAD UTF-8")
            .trim(),
        expected_head
    );
    let tree = git(&["rev-parse", "--verify", "HEAD^{tree}"]);
    assert_eq!(
        std::str::from_utf8(&tree)
            .expect("actual tree SHA UTF-8")
            .trim(),
        expected_tree
    );
    assert!(
        git(&["status", "--porcelain", "--untracked-files=all"]).is_empty(),
        "the verified build requires an immutable clean checkout, not dirty source"
    );
    if let Some((base, expected_patch)) = source_patch {
        let base_commit = git(&["rev-parse", "--verify", &format!("{base}^{{commit}}")]);
        assert_eq!(
            std::str::from_utf8(&base_commit)
                .expect("actual base SHA UTF-8")
                .trim(),
            base.as_str()
        );
        let raw_patch = git(&[
            "diff",
            "--binary",
            "--no-ext-diff",
            "--full-index",
            base,
            expected_head,
        ]);
        assert!(
            !raw_patch.is_empty(),
            "receipt declares a source patch but actual diff is empty"
        );
        assert_eq!(
            hex::encode(Sha256::digest(&raw_patch)),
            expected_patch.as_str(),
            "actual canonical combined source patch differs from build receipt"
        );
    }
}

impl BuildInputs {
    fn checked() -> Self {
        let binary = required_absolute("ARROW_T3_SERVER_BIN");
        let expected_sha = required_env("ARROW_T3_SERVER_SHA256");
        let expected_head = required_env("ARROW_T3_BUILD_GIT_SHA");
        exact_hex(&expected_sha, 64, "W12 expected binary SHA256");
        exact_hex(&expected_head, 40, "W12 integrated source HEAD");
        let receipt_path = required_absolute("ARROW_T3_BUILD_RECEIPT");
        let receipt: serde_json::Value = serde_json::from_slice(
            &fs::read(&receipt_path).expect("read actual W12 build receipt"),
        )
        .expect("parse actual W12 build receipt");
        assert_eq!(receipt_text(&receipt, "engine_id"), "arrow-engine");
        assert_eq!(receipt_text(&receipt, "binary_sha256"), expected_sha);
        assert_eq!(receipt_text(&receipt, "git_commit"), expected_head);
        let receipt_binary = PathBuf::from(receipt_text(&receipt, "binary_path"));
        assert!(receipt_binary.is_absolute());
        assert_eq!(
            receipt_binary, binary,
            "receipt path must name the actual canonical executable"
        );

        // R298: the W12 receipt must include *observed* build provenance,
        // even though these metadata fields cannot by themselves prove that a
        // binary was built from a particular source. The trusted independent
        // SHA and immutable commit above are mandatory, never self-derived.
        let build_command = receipt_argv(&receipt, "build_command");
        assert!(
            build_command.contains(&"build")
                && build_command.contains(&"--locked")
                && build_command
                    .windows(2)
                    .any(|args| args == ["-p", "arrow-server"]),
            "R344 server receipt must record the authorized locked arrow-server build"
        );
        assert!(
            !receipt_text(&receipt, "profile").trim().is_empty(),
            "empty cargo profile"
        );
        let features = receipt
            .get("features")
            .and_then(serde_json::Value::as_array)
            .expect("required trusted build receipt features");
        assert!(
            features.iter().all(|feature| feature
                .as_str()
                .is_some_and(|value| !value.trim().is_empty())),
            "invalid recorded feature selection"
        );
        let default_features = receipt
            .get("default_features")
            .and_then(serde_json::Value::as_bool)
            .expect("required trusted build receipt default_features");
        assert_eq!(
            default_features,
            !build_command.contains(&"--no-default-features"),
            "receipt default feature flag disagrees with actual build argv"
        );
        assert!(
            !receipt_text(&receipt, "rustc_version").trim().is_empty(),
            "empty rustc version"
        );
        // A clean merged-main receipt may omit both patch fields, but a
        // receipt claiming a patch must supply both valid digests. Never
        // silently treat an inconsistent or malformed pair as a clean build.
        let expected_source_patch = match (
            receipt.get("base_git_commit"),
            receipt.get("combined_source_patch_sha256"),
        ) {
            (None | Some(serde_json::Value::Null), None | Some(serde_json::Value::Null)) => None,
            (Some(serde_json::Value::String(base)), Some(serde_json::Value::String(patch))) => {
                exact_hex(base, 40, "build receipt base git commit");
                exact_hex(patch, 64, "build receipt combined source patch SHA256");
                Some((base.clone(), patch.clone()))
            }
            _ => panic!(
                "build receipt base_git_commit and combined_source_patch_sha256 must both be present or both absent/null"
            ),
        };
        let expected_tree = receipt_text(&receipt, "git_tree_sha").to_owned();
        exact_hex(&expected_tree, 40, "R344 integrated source tree SHA");
        verify_source_receipt(
            &expected_head,
            &expected_tree,
            expected_source_patch.as_ref(),
        );
        let probe = ProbeBinary::checked(&receipt);

        let generated_dir = required_absolute("ARROW_OFFICIAL_GENERATED");
        let reports_dir = required_absolute("ARROW_REPORTS_DIR");
        assert_eq!(
            generated_dir
                .join("reports")
                .canonicalize()
                .expect("actual reports beside official JAR"),
            reports_dir
        );
        let official_sha = receipt_text(&receipt, "official_jar_sha256");
        exact_hex(official_sha, 64, "official JAR SHA256");
        assert_eq!(
            official_sha, "d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64",
            "not the W12 pinned 26.3 JAR"
        );
        assert_eq!(sha256_file(&generated_dir.join("server.jar")), official_sha);
        let identity = verify_server_identity(&binary, "arrow-engine")
            .expect("real --engine-id, binary digest and harness git HEAD");
        assert_eq!(identity.engine_id, "arrow-engine");
        assert_eq!(identity.expected_engine, "arrow-engine");
        assert_eq!(identity.binary_path, binary);
        assert_eq!(identity.binary_sha256, expected_sha);
        assert_eq!(identity.git_commit, expected_head);
        Self {
            identity,
            expected_sha,
            expected_head,
            expected_tree,
            expected_source_patch,
            generated_dir,
            reports_dir,
            probe,
        }
    }

    fn reverify(&self) {
        let actual = verify_server_identity(&self.identity.binary_path, "arrow-engine")
            .expect("reverify actual binary identity");
        assert_eq!(actual.engine_id, "arrow-engine");
        assert_eq!(actual.expected_engine, "arrow-engine");
        assert_eq!(actual.binary_path, self.identity.binary_path);
        assert_eq!(actual.binary_sha256, self.expected_sha);
        assert_eq!(actual.git_commit, self.expected_head);
        verify_source_receipt(
            &self.expected_head,
            &self.expected_tree,
            self.expected_source_patch.as_ref(),
        );
        self.probe.reverify();
        assert_eq!(
            self.generated_dir
                .join("reports")
                .canonicalize()
                .expect("actual official reports directory"),
            self.reports_dir
        );
        assert_eq!(
            sha256_file(&self.generated_dir.join("server.jar")),
            "d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64",
            "official 26.3 input changed between real server processes"
        );
    }
}

/// One isolated process case's data paths. Only the restart scenario may
/// reuse this case's world path; R271 Pre and Post each require a fresh case.
/// The caller must reap the real server before any cleanup of these paths.
struct CasePaths {
    root: PathBuf,
    world: PathBuf,
    plugins: PathBuf,
    manifest: PathBuf,
    transcript: PathBuf,
}

impl CasePaths {
    fn fresh() -> Self {
        let temp = std::env::temp_dir()
            .canonicalize()
            .expect("canonical temporary case parent");
        let root = temp.join(format!("arrow-t3-{}", Uuid::new_v4()));
        fs::create_dir(&root).expect("exclusive fresh T3 case directory");
        let plugins = root.join("plugins");
        fs::create_dir(&plugins).expect("fresh isolated plugin directory");
        Self {
            world: root.join("world"),
            manifest: root.join("trusted-native-plugin.json"),
            transcript: root.join("block-break-observed.log"),
            plugins,
            root,
        }
    }
}

impl BuildInputs {
    /// Actual W9 checkpoint732 CLI (R308, current 263d084). Do not grant an online operator
    /// identity or inherit an administrator config. This sets one explicit,
    /// restricted loopback-only offline UUID for the authorized case.
    /// Process readiness and graceful drain/metrics are a separate owner
    /// contract; constructing this command does not establish server readiness.
    fn server_command(&self, paths: &CasePaths, operator: Option<&str>) -> Command {
        self.reverify();
        let mut command = Command::new(&self.identity.binary_path);
        command.current_dir(&paths.root).kill_on_drop(true);
        // W9 loads and validates environment before CLI overrides. Remove
        // every actual inherited config override except the verified assets.
        for key in [
            "ARROW_BIND",
            "ARROW_WORLD",
            "ARROW_SEED",
            "ARROW_PLUGINS_DIR",
            "ARROW_TICK_RATE_HZ",
            "ARROW_VIEW_DISTANCE",
            "ARROW_MAX_PLAYERS",
            "ARROW_OFFLINE_LOGIN",
            "ARROW_PROBE_BLOCK_BREAK_PHASE",
            "ARROW_PROBE_CANCEL_POS",
            "ARROW_PROBE_LOG_PATH",
        ] {
            command.env_remove(key);
        }
        command
            .env("ARROW_OFFICIAL_GENERATED", &self.generated_dir)
            .env("ARROW_REPORTS_DIR", &self.reports_dir)
            .arg("--bind")
            .arg("127.0.0.1:0")
            .arg("--data-dir")
            .arg(&paths.world)
            .arg("--seed")
            .arg("0")
            .arg("--plugins-dir")
            .arg(&paths.plugins)
            .arg("--generated-dir")
            .arg(&self.generated_dir)
            .arg("--offline-login");
        if let Some(username) = operator {
            // TestClient uses the exact protocol offline UUID function.
            // This identity is not authenticated; R308 restricts this policy
            // to an opt-in loopback test server and an actual loopback peer.
            command
                .arg("--loopback-offline-op-uuid")
                .arg(arrow_protocol::offline_player_uuid(username).to_string());
        }
        command
    }
}

struct ProbeBinary {
    path: PathBuf,
    expected_sha: String,
}

impl ProbeBinary {
    fn checked(receipt: &serde_json::Value) -> Self {
        let path = required_absolute("ARROW_T3_PLUGIN_PATH");
        let expected_sha = required_env("ARROW_T3_PLUGIN_SHA256");
        exact_hex(&expected_sha, 64, "trusted probe cdylib SHA256");
        let receipt_path = PathBuf::from(receipt_text(receipt, "plugin_path"));
        assert!(receipt_path.is_absolute());
        assert_eq!(
            receipt_path, path,
            "R344 receipt path must name the actual canonical native probe"
        );
        assert_eq!(
            receipt_text(receipt, "plugin_sha256"),
            expected_sha,
            "R344 independent native probe receipt/env digest mismatch"
        );
        // R344 records actual argv when W12 builds from the detached commit.
        // Require that receipt field, not a predicted invocation or old artifact.
        let plugin_command = receipt_argv(receipt, "plugin_build_command");
        assert!(
            plugin_command.contains(&"build")
                && plugin_command.contains(&"--locked")
                && plugin_command
                    .windows(2)
                    .any(|args| args == ["-p", "arrow-sdk"])
                && plugin_command
                    .windows(2)
                    .any(|args| args == ["--example", "probe_plugin"]),
            "R344 native probe receipt must record the authorized locked example build"
        );
        // R327: W12 builds the merged probe source from the same immutable
        // integrated detachment as arrow-server. The prior cff8fbd R299
        // fixture digest is historical, not the expected digest for this
        // build. The mandatory independent W12 value is still checked
        // against the actual file, never generated from the subject here.
        assert_eq!(
            sha256_file(&path),
            expected_sha,
            "probe fixture digest mismatch"
        );
        Self { path, expected_sha }
    }

    fn reverify(&self) {
        assert_eq!(
            self.path
                .canonicalize()
                .expect("actual native probe canonical path"),
            self.path,
            "native probe path changed between real server processes"
        );
        assert_eq!(
            sha256_file(&self.path),
            self.expected_sha,
            "probe fixture changed between Pre/Post processes"
        );
    }

    /// W9's real current singular manifest flag consumes one typed object,
    /// not the older plural array. Only the R327 independently built merged
    /// R299 probe fixture and BlockBreak opcode are authorized here.
    fn configure_case(&self, command: &mut Command, paths: &CasePaths, post: bool) {
        self.reverify();
        assert!(
            !paths.world.exists() && !paths.transcript.exists(),
            "each probe phase requires a fresh isolated world and transcript"
        );
        let manifest = serde_json::json!({
            "absolute_path": &self.path,
            "expected_sha256": &self.expected_sha,
            "subscriptions": {"only": [arrow_sdk::abi::opcode::BLOCK_BREAK_EVENT]}
        });
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&paths.manifest)
            .expect("exclusive trusted native manifest");
        serde_json::to_writer(&mut file, &manifest).expect("write actual trusted plugin manifest");
        file.sync_all()
            .expect("complete trusted manifest before spawning child");
        command.arg("--trusted-native-plugin").arg(&paths.manifest);
        configure_probe_child(
            command,
            if post {
                ProbePhase::Post {
                    log_path: &paths.transcript,
                }
            } else {
                ProbePhase::Pre
            },
        );
    }
}

const PROBE_TARGET: BlockPos = BlockPos::new(10, 64, 10);

/// R271: the native probe's event policy is selected once in its constructor.
/// Each child process owns one immutable mode; never change process-global
/// environment, toggle a plugin instance, or reuse either case's world/log.
enum ProbePhase<'a> {
    Pre,
    Post { log_path: &'a Path },
}

fn configure_probe_child(command: &mut Command, phase: ProbePhase<'_>) {
    command
        .env_remove("ARROW_PROBE_BLOCK_BREAK_PHASE")
        .env_remove("ARROW_PROBE_CANCEL_POS")
        .env_remove("ARROW_PROBE_LOG_PATH");
    match phase {
        ProbePhase::Pre => {
            command
                .env("ARROW_PROBE_BLOCK_BREAK_PHASE", "pre")
                .env("ARROW_PROBE_CANCEL_POS", "10,64,10");
        }
        ProbePhase::Post { log_path } => {
            assert!(
                log_path.is_absolute() && !log_path.exists(),
                "post callback log must be a fresh isolated path"
            );
            command
                .env("ARROW_PROBE_BLOCK_BREAK_PHASE", "post")
                .env("ARROW_PROBE_LOG_PATH", log_path);
        }
    }
}

fn login_gamemode(packet: &RawPacket) -> Option<i32> {
    if packet.id != play::clientbound::LOGIN {
        return None;
    }
    // Exact merged W12 PlayLogin decoder order. Its full validation already
    // took place in TestClient; read the actual game mode for scenario setup.
    let mut r = PacketReader::new(&packet.payload);
    r.read_i32().expect("entity ID");
    r.read_bool().expect("hardcore");
    r.read_vec(1024, |reader| reader.read_identifier())
        .expect("dimensions");
    for _ in 0..3 {
        r.read_varint().expect("player/view/simulation count");
    }
    for _ in 0..3 {
        r.read_bool().expect("PlayLogin boolean");
    }
    r.read_varint().expect("dimension type");
    r.read_identifier().expect("dimension name");
    r.read_i64().expect("hashed seed");
    Some(r.read_varint().expect("actual login game mode"))
}

async fn ensure_survival(peer: &mut Peer, player: &str) {
    let login = peer
        .history
        .iter()
        .find_map(|entry| login_gamemode(&entry.packet))
        .expect("real initial game mode");
    if login != 0 {
        gamemode(peer, player, "survival", false).await;
    } else {
        peer.wait_for(0, "actual initial survival abilities", |packet| {
            abilities(packet).is_some_and(|flags| {
                !flags.intersects(
                    PlayerAbilityFlags::FLYING
                        | PlayerAbilityFlags::ALLOW_FLYING
                        | PlayerAbilityFlags::INVULNERABLE
                        | PlayerAbilityFlags::CREATIVE_MODE,
                )
            })
        })
        .await;
    }
}

async fn probe_setup(peer: &mut Peer, player: &str) -> BTreeMap<i16, ItemStack> {
    let before = await_inventory(peer, 0, "real initial probe-case inventory", |_| true).await;
    if before
        .values()
        .any(|stack| !matches!(stack, ItemStack::Empty))
    {
        let cursor = peer.cursor();
        peer.client
            .send_command(&format!("clear {player}"))
            .await
            .expect("real clear before probe case");
        await_inventory(peer, cursor, "real empty probe-case inventory", |slots| {
            slots
                .values()
                .all(|stack| matches!(stack, ItemStack::Empty))
        })
        .await;
    }
    ensure_survival(peer, player).await;
    // Actual W9 courtyard: y64 is the floor and z13 is the barrier
    // perimeter. Stand on loaded, accessible interior terrain within the
    // official survival reach of the fixed R271 block, not inside the curb.
    teleport(peer, player, DVec3::new(10.5, 65.0, 12.5)).await;
    let index = peer
        .wait_for(0, "actual loaded R271 test-block chunk", |packet| {
            chunk_block(packet, PROBE_TARGET).is_some()
        })
        .await;
    if chunk_block(&peer.history[index].packet, PROBE_TARGET)
        == Some(official_state("minecraft:stone"))
    {
        set_block(peer, PROBE_TARGET, "minecraft:dirt").await;
    }
    set_block(peer, PROBE_TARGET, "minecraft:stone").await;
    hotbar_tool(peer, player, None, "minecraft:iron_pickaxe").await;
    let equipped =
        inventory_snapshot(&peer.history).expect("actual equipped tool before probe break");
    assert_eq!(total_item(&equipped, "minecraft:iron_pickaxe"), 1);
    equipped
}

/// Pre process: a real survival break request races through the actual SDK
/// pre hook. The post process below repeats the same setup and proves that
/// an actual break succeeds in the same binary when cancellation is absent.
async fn probe_pre_scenario(peer: &mut Peer, player: &str) {
    let before = probe_setup(peer, player).await;
    let since = peer.cursor();
    peer.client
        .send_dig_start(PROBE_TARGET, BlockFace::Up, 1)
        .await
        .expect("real R271 pre-case START");
    peer.client
        .send_dig_finish(PROBE_TARGET, BlockFace::Up, 2)
        .await
        .expect("real R271 pre-case STOP");
    peer.wait_for(since, "actual pre-case finish ACK", |packet| {
        ack(packet) == Some(2)
    })
    .await;
    peer.wait_for(
        since,
        "cancelled break block resync retains original stone",
        |packet| {
            block_update(packet).is_some_and(|update| {
                update.pos == PROBE_TARGET
                    && update.block_state_id == official_state("minecraft:stone")
            })
        },
    )
    .await;
    // Observe well beyond an ordinary iron-pickaxe stone break delay while
    // still reading its actual socket. No fabricated zero wear or drop count.
    peer.observe_for(Duration::from_secs(2)).await;
    let center = DVec3::new(10.5, 64.5, 10.5);
    assert!(
        !peer.history[since..]
            .iter()
            .any(|entry| block_update(&entry.packet).is_some_and(|update| {
                update.pos == PROBE_TARGET
                    && update.block_state_id == official_state("minecraft:air")
            })),
        "PreCommit plugin failed to prevent actual block break"
    );
    assert!(
        !peer.history[since..]
            .iter()
            .any(|entry| spawned_entity(&entry.packet).is_some_and(|spawn| {
                spawn.kind == registries::entity_type::ITEM
                    && spawn.position.distance_squared(center) < 4.0
            })),
        "cancelled break spawned a ground drop"
    );
    let after = inventory_snapshot(&peer.history).expect("actual inventory after pre cancellation");
    assert_eq!(
        after, before,
        "pre-cancelled break changed inventory or tool durability"
    );
}

async fn observe_probe_log(path: &Path, player: &str) {
    let expected = format!(
        "BLOCK_BREAK_OBSERVED x=10 y=64 z=10 player={}\n",
        arrow_protocol::offline_player_uuid(player)
    );
    let deadline = Instant::now() + WIRE_TIMEOUT;
    loop {
        match fs::read_to_string(path) {
            Ok(contents) if contents == expected => return,
            Ok(contents) if expected.starts_with(contents.as_str()) => {} // callback may still be writing
            Ok(contents) => panic!("unexpected or duplicated post-commit transcript: {contents:?}"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("read actual probe transcript: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "missing actual native BlockBreak PostCommit transcript"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn probe_post_scenario(peer: &mut Peer, player: &str, log_path: &Path) {
    assert!(
        !log_path.exists(),
        "post transcript must not exist before this case's real block commit"
    );
    let before = probe_setup(peer, player).await;
    assert_eq!(total_item(&before, "minecraft:iron_pickaxe"), 1);
    assert!(
        damage_of(&before, "minecraft:iron_pickaxe").is_none_or(|damage| damage == 0),
        "fresh tool before post case already shows wear"
    );
    assert!(
        !log_path.exists(),
        "probe setup unexpectedly produced a preexisting BlockBreak transcript"
    );
    // Same authentic inputs as Pre case, but separate real process and probe
    // immutable PostCommit policy. Require actual wire mutations and event log.
    let broken = mine_block(peer, PROBE_TARGET, 1, 2).await;
    let after = await_inventory(peer, broken.since, "post-commit real tool wear", |slots| {
        damage_of(slots, "minecraft:iron_pickaxe") == Some(1)
    })
    .await;
    assert_eq!(
        total_item(&after, "minecraft:iron_pickaxe"),
        total_item(&before, "minecraft:iron_pickaxe")
    );
    await_real_drop(peer, broken.since, PROBE_TARGET, "minecraft:cobblestone").await;
    observe_probe_log(log_path, player).await;
}

// The following process boundary uses the actual W9 seq307 lifecycle. The
// marker is necessary but not sufficient: every scenario then negotiates
// Protocol 777 and asserts genuine wire state through the real TestClient.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const SCENARIO_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(35);
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
enum StopSignal {
    Interrupt,
    Terminate,
}

impl StopSignal {
    fn argument(self) -> &'static str {
        match self {
            Self::Interrupt => "-INT",
            Self::Terminate => "-TERM",
        }
    }
}

struct StopEvidence {
    written: u64,
}

fn read_process_log(path: &Path) -> Result<String, String> {
    let length = fs::metadata(path)
        .map_err(|error| format!("log metadata {}: {error}", path.display()))?
        .len();
    if length > MAX_LOG_BYTES {
        return Err(format!(
            "actual process log exceeded bound: {}",
            path.display()
        ));
    }
    let bytes = fs::read(path).map_err(|error| format!("read log {}: {error}", path.display()))?;
    if u64::try_from(bytes.len()).map_err(|error| error.to_string())? > MAX_LOG_BYTES {
        return Err(format!(
            "actual process log exceeded bound during read: {}",
            path.display()
        ));
    }
    String::from_utf8(bytes)
        .map_err(|error| format!("non-UTF8 process log {}: {error}", path.display()))
}

fn complete_lines(text: &str) -> impl Iterator<Item = &str> {
    // Ignore an in-flight partial last line while the real child writes it.
    text.split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n'))
}

fn ready_address(stdout: &str) -> Result<Option<SocketAddr>, String> {
    let mut observed = None;
    for line in complete_lines(stdout).filter(|line| line.starts_with("ARROW_READY")) {
        let value = line
            .strip_prefix("ARROW_READY ")
            .ok_or_else(|| format!("malformed actual readiness line {line:?}"))?;
        let address: SocketAddr = value
            .parse()
            .map_err(|error| format!("invalid actual bound address {value:?}: {error}"))?;
        if address.ip() != std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            || address.port() == 0
        {
            return Err(format!(
                "unexpected kernel-assigned loopback address {address}"
            ));
        }
        if observed.replace(address).is_some() {
            return Err("multiple readiness markers from one child".to_owned());
        }
    }
    Ok(observed)
}

fn stop_evidence(stdout: &str) -> Result<StopEvidence, String> {
    let mut lines = complete_lines(stdout).filter(|line| line.starts_with("ARROW_STOP"));
    let line = lines
        .next()
        .ok_or_else(|| "missing actual graceful ARROW_STOP receipt".to_owned())?;
    if lines.next().is_some() {
        return Err("duplicate ARROW_STOP receipt from one child".to_owned());
    }
    let fields = line
        .strip_prefix("ARROW_STOP ")
        .ok_or_else(|| format!("malformed actual stop receipt {line:?}"))?;
    let keys = [
        "pending_saves",
        "unresolved_failed_saves",
        "critical_overflows",
        "sdk_snapshot_overflows",
        "sdk_command_overflows",
        "sdk_callback_faults",
        "closed_unsent_frames",
        "written",
    ];
    let mut values = [0u64; 8];
    let mut fields = fields.split(' ');
    for (key, value) in keys.iter().zip(values.iter_mut()) {
        let field = fields
            .next()
            .ok_or_else(|| format!("missing stop metric {key}"))?;
        let (actual_key, decimal) = field
            .split_once('=')
            .ok_or_else(|| format!("malformed stop metric {field:?}"))?;
        if actual_key != *key
            || decimal.is_empty()
            || !decimal.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(format!(
                "expected actual ordered stop metric {key}, found {field:?}"
            ));
        }
        *value = decimal
            .parse()
            .map_err(|error| format!("invalid stop metric {field:?}: {error}"))?;
    }
    if fields.next().is_some() {
        return Err(format!("unexpected field in actual stop receipt {line:?}"));
    }
    for (key, value) in keys[..7].iter().zip(&values[..7]) {
        if *value != 0 {
            return Err(format!(
                "actual unhealthy shutdown metric {key}={value}; complete receipt: {line}"
            ));
        }
    }
    Ok(StopEvidence { written: values[7] })
}

/// Every launch has exclusive stdout/stderr paths, even when the restart
/// test reuses its durable world. This prevents a stale readiness/stop line
/// from passing and preserves actual child evidence for W12 on failure.
struct ServerProcess {
    child: tokio::process::Child,
    address: SocketAddr,
    stdout: PathBuf,
    stderr: PathBuf,
}

fn process_diagnostics(stdout: &Path, stderr: &Path) -> String {
    let tail = |path: &Path| match read_process_log(path) {
        Ok(text) => text
            .chars()
            .rev()
            .take(4000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>(),
        Err(error) => error,
    };
    format!(
        "stdout {}:\n{}\nstderr {}:\n{}",
        stdout.display(),
        tail(stdout),
        stderr.display(),
        tail(stderr)
    )
}

/// Failure cleanup is deliberately not a graceful-stop receipt. Reap only
/// the exact owned child, and never count a forced kill as a passing case.
async fn reap_failed_child(child: &mut tokio::process::Child) -> String {
    let inspected = match child.try_wait() {
        Ok(Some(status)) => return format!("already reaped child: {status}"),
        other => other,
    };
    let kill = child.start_kill();
    match tokio::time::timeout(STOP_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => format!(
            "forced cleanup of failed case: {status} (inspect={inspected:?}, kill={kill:?})"
        ),
        other => {
            format!("failed to reap owned child: {other:?} (inspect={inspected:?}, kill={kill:?})")
        }
    }
}

async fn wait_ready(
    child: &mut tokio::process::Child,
    stdout: &Path,
) -> Result<SocketAddr, String> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("inspect real server child: {error}"))?
        {
            return Err(format!("server exited before actual readiness: {status}"));
        }
        let output = read_process_log(stdout)?;
        if let Some(address) = ready_address(&output)? {
            if complete_lines(&output).any(|line| line.starts_with("ARROW_STOP")) {
                return Err("child emitted a stop receipt before test readiness".to_owned());
            }
            return Ok(address);
        }
        if Instant::now() >= deadline {
            return Err("timed out awaiting W9 actual ARROW_READY".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

impl ServerProcess {
    async fn launch(mut command: Command, paths: &CasePaths) -> Result<Self, String> {
        let instance = Uuid::new_v4();
        let stdout = paths.root.join(format!("server-{instance}.stdout"));
        let stderr = paths.root.join(format!("server-{instance}.stderr"));
        let stdout_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stdout)
            .map_err(|error| format!("create actual child stdout: {error}"))?;
        let stderr_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stderr)
            .map_err(|error| format!("create actual child stderr: {error}"))?;
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(stdout_file))
            .stderr(std::process::Stdio::from(stderr_file));
        let mut child = command
            .spawn()
            .map_err(|error| format!("spawn actual arrow-server: {error}"))?;
        match wait_ready(&mut child, &stdout).await {
            Ok(address) => Ok(Self {
                child,
                address,
                stdout,
                stderr,
            }),
            Err(error) => {
                let cleanup = reap_failed_child(&mut child).await;
                Err(format!(
                    "{error}; {cleanup}\n{}",
                    process_diagnostics(&stdout, &stderr)
                ))
            }
        }
    }

    async fn stop(mut self, signal: StopSignal) -> Result<StopEvidence, String> {
        let result = self.signal_and_wait(signal).await;
        let status = match result {
            Ok(status) => status,
            Err(error) => {
                let cleanup = reap_failed_child(&mut self.child).await;
                return Err(format!(
                    "{error}; {cleanup}\n{}",
                    process_diagnostics(&self.stdout, &self.stderr)
                ));
            }
        };
        let output = read_process_log(&self.stdout)?;
        if !status.success() {
            return Err(format!(
                "server did not gracefully exit: {status}\n{}",
                process_diagnostics(&self.stdout, &self.stderr)
            ));
        }
        if ready_address(&output)? != Some(self.address) {
            return Err("actual readiness identity changed before shutdown".to_owned());
        }
        // The successful process exit alone is not a SaveGen/overflow
        // receipt. Require W9's exact final report from this actual child.
        let report = stop_evidence(&output).map_err(|error| {
            format!(
                "{error}\n{}",
                process_diagnostics(&self.stdout, &self.stderr)
            )
        })?;
        println!(
            "T3 actual child stdout: {}\n{}",
            self.stdout.display(),
            output
        );
        Ok(report)
    }

    async fn signal_and_wait(
        &mut self,
        signal: StopSignal,
    ) -> Result<std::process::ExitStatus, String> {
        if let Some(status) = self
            .child
            .try_wait()
            .map_err(|error| format!("inspect owned child before stop: {error}"))?
        {
            return Err(format!(
                "server exited before requested graceful stop: {status}"
            ));
        }
        let pid = self
            .child
            .id()
            .filter(|pid| *pid > 1)
            .ok_or_else(|| "no live owned server PID".to_owned())?;
        // W12's Linux verification host has /bin/kill. No unsafe code or
        // arbitrary PID discovery; send SIGINT/SIGTERM only to this child.
        let mut command = Command::new("/bin/kill");
        command
            .arg(signal.argument())
            .arg("--")
            .arg(pid.to_string())
            .kill_on_drop(true);
        let sent = tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .map_err(|_| "timed out sending graceful signal".to_owned())?
            .map_err(|error| format!("send graceful signal to owned child {pid}: {error}"))?;
        if !sent.status.success() {
            return Err(format!(
                "graceful signal failed: {} {}",
                sent.status,
                String::from_utf8_lossy(&sent.stderr)
            ));
        }
        tokio::time::timeout(STOP_TIMEOUT, self.child.wait())
            .await
            .map_err(|_| "server exceeded graceful-stop deadline".to_owned())?
            .map_err(|error| format!("reap actual server child: {error}"))
    }
}

/// Keep the scenario in a separate real task so an assertion panic or
/// timeout cannot bypass explicit shutdown/reap. On success the returned
/// peers remain alive until after the owned child has gracefully stopped.
async fn run_case<T, F, Fut>(
    command: Command,
    paths: &CasePaths,
    signal: StopSignal,
    scenario: F,
) -> (T, StopEvidence)
where
    T: Send + 'static,
    F: FnOnce(SocketAddr) -> Fut,
    Fut: std::future::Future<Output = T> + Send + 'static,
{
    let server = ServerProcess::launch(command, paths)
        .await
        .unwrap_or_else(|error| panic!("real server launch failed: {error}"));
    let mut task = tokio::spawn(scenario(server.address));
    let result = match tokio::time::timeout(SCENARIO_TIMEOUT, &mut task).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(format!("real TCP scenario task failed: {error}")),
        Err(_) => {
            task.abort();
            let _ = task.await;
            Err("real TCP scenario exceeded deadline".to_owned())
        }
    };
    let stopped = server.stop(signal).await;
    match (result, stopped) {
        (Ok(value), Ok(report)) => (value, report),
        (Err(case), Ok(_)) => panic!("{case}; actual server was gracefully stopped"),
        (Ok(_), Err(stop)) => panic!("actual graceful server stop failed: {stop}"),
        (Err(case), Err(stop)) => panic!("{case}; actual server cleanup/stop also failed: {stop}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_engine_identity_and_n1_walking_server_visibility_chat() {
    let inputs = BuildInputs::checked();
    let paths = CasePaths::fresh();
    let command = inputs.server_command(&paths, None);
    let ((alice, bob), _) = run_case(
        command,
        &paths,
        StopSignal::Interrupt,
        |address| async move {
            let mut alice = Peer::connect(address, "Alice").await;
            let alice_joined = join_ready(&mut alice).await;
            let mut bob = Peer::connect(address, "Bob").await;
            let bob_joined = join_ready(&mut bob).await;
            visibility_chat_scenario(&mut alice, &mut bob, &alice_joined, &bob_joined).await;
            alice.observe_for(Duration::from_millis(200)).await;
            bob.observe_for(Duration::from_millis(200)).await;
            (alice, bob)
        },
    )
    .await;
    drop((alice, bob));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_n1_n2_restart_persistence_player_world_drops() {
    const PLAYER: &str = "PersistAlice";
    let inputs = BuildInputs::checked();
    let paths = CasePaths::fresh();
    let first = inputs.server_command(&paths, Some(PLAYER));
    let ((peer, expected), saved) =
        run_case(first, &paths, StopSignal::Terminate, |address| async move {
            let mut peer = Peer::connect(address, PLAYER).await;
            let joined = join_ready(&mut peer).await;
            let expected = persistence_before(&mut peer, &joined, PLAYER).await;
            (peer, expected)
        })
        .await;
    drop(peer);
    assert!(
        saved.written > 0,
        "actual graceful shutdown wrote no persistence records"
    );
    assert!(
        paths.world.is_dir(),
        "actual durable world directory was not created"
    );
    // Same exact data path and independently verified binary, new child
    // and exclusive new readiness/stop logs. No hand-written save fixture.
    let restarted = inputs.server_command(&paths, Some(PLAYER));
    let (peer, _) = run_case(
        restarted,
        &paths,
        StopSignal::Terminate,
        move |address| async move {
            let mut peer = Peer::connect(address, PLAYER).await;
            let joined = join_ready(&mut peer).await;
            persistence_after(&mut peer, &joined, &expected).await;
            peer.observe_for(Duration::from_millis(200)).await;
            peer
        },
    )
    .await;
    drop(peer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_n2_mining_drops_durability_effects_and_tool_transforms() {
    const PLAYER: &str = "MinerAlice";
    let inputs = BuildInputs::checked();
    let paths = CasePaths::fresh();
    let command = inputs.server_command(&paths, Some(PLAYER));
    let (peer, _) = run_case(
        command,
        &paths,
        StopSignal::Terminate,
        |address| async move {
            let mut peer = Peer::connect(address, PLAYER).await;
            let joined = join_ready(&mut peer).await;
            mining_scenario(&mut peer, &joined, PLAYER).await;
            peer.observe_for(Duration::from_millis(200)).await;
            peer
        },
    )
    .await;
    drop(peer);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_n2_flight_toggle_and_all_six_real_commands() {
    const OPERATOR: &str = "OperatorAlice";
    const NON_OPERATOR: &str = "NonOperatorBob";
    let inputs = BuildInputs::checked();
    let paths = CasePaths::fresh();
    let command = inputs.server_command(&paths, Some(OPERATOR));
    let ((operator, non_operator), _) = run_case(
        command,
        &paths,
        StopSignal::Interrupt,
        |address| async move {
            let mut operator = Peer::connect(address, OPERATOR).await;
            let operator_joined = join_ready(&mut operator).await;
            let mut non_operator = Peer::connect(address, NON_OPERATOR).await;
            join_ready(&mut non_operator).await;
            flight_commands_scenario(
                &mut operator,
                &operator_joined,
                OPERATOR,
                &mut non_operator,
                NON_OPERATOR,
            )
            .await;
            operator.observe_for(Duration::from_millis(200)).await;
            non_operator.observe_for(Duration::from_millis(200)).await;
            (operator, non_operator)
        },
    )
    .await;
    drop((operator, non_operator));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t3_n2_sdk_block_break_cancel_and_observe() {
    const PLAYER: &str = "ProbeAlice";
    let inputs = BuildInputs::checked();
    let pre = CasePaths::fresh();
    let mut pre_command = inputs.server_command(&pre, Some(PLAYER));
    inputs.probe.configure_case(&mut pre_command, &pre, false);
    let (peer, _) = run_case(
        pre_command,
        &pre,
        StopSignal::Terminate,
        |address| async move {
            let mut peer = Peer::connect(address, PLAYER).await;
            join_ready(&mut peer).await;
            probe_pre_scenario(&mut peer, PLAYER).await;
            peer
        },
    )
    .await;
    drop(peer);
    assert!(
        !pre.transcript.exists(),
        "cancel-only process must not leave post-commit evidence"
    );

    // Same independently verified binaries, a distinct real process and
    // world, a new manifest and previously nonexistent callback transcript.
    let post = CasePaths::fresh();
    assert_ne!(pre.root, post.root);
    assert_ne!(pre.world, post.world);
    assert_ne!(pre.transcript, post.transcript);
    let mut post_command = inputs.server_command(&post, Some(PLAYER));
    inputs.probe.configure_case(&mut post_command, &post, true);
    let transcript = post.transcript.clone();
    let (peer, _) = run_case(
        post_command,
        &post,
        StopSignal::Terminate,
        move |address| async move {
            let mut peer = Peer::connect(address, PLAYER).await;
            join_ready(&mut peer).await;
            probe_post_scenario(&mut peer, PLAYER, &transcript).await;
            peer.observe_for(Duration::from_millis(200)).await;
            peer
        },
    )
    .await;
    drop(peer);
    let observed = fs::read_to_string(&post.transcript)
        .expect("actual native post-commit transcript after child stop");
    assert_eq!(
        observed,
        format!(
            "BLOCK_BREAK_OBSERVED x=10 y=64 z=10 player={}\n",
            arrow_protocol::offline_player_uuid(PLAYER)
        )
    );
}
