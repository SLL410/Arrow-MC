//! Independent D-035 obstruction witness through live TCP and durable ARW owners.
use super::common::{shared_official_arc, shared_official_data};
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::ArrowEngine,
    official::OfficialData,
    persist::{
        ArwChunkDeltaRecord, CoupledSaveOp, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent,
        PersistHandle, PersistKey, PersistRecord, PersistedBlockEntity, PersistedContainer,
        PlayerSaveRecord, WorldStorageKey, region_store::ArwV2RegionStore,
    },
    state::world::WorldState,
};
use arrow_game::{
    item::ItemStack,
    types::{
        BlockEntityGen, BlockPos, BlockStateId, ChunkPos, GameMode, ItemId, ItemRead, Rotation,
        SaveGen, Vec3d,
    },
};
use arrow_protocol::{
    ClientboundPacket, PacketReader, RawPacket, ServerboundPacket,
    generated::{blocks, packet_ids::play, registries::menu},
    offline_player_uuid,
    packets::{
        chunk::{
            DEFAULT_MIN_Y, DEFAULT_SECTION_COUNT, MAX_CHUNK_SECTION_BUFFER_BYTES,
            block_section_index, global_block_state_bits,
        },
        inventory::{
            ContainerCloseC2S, ContainerCloseS2C, ContainerSetContent, ItemStack as WireStack,
            OpenScreen,
        },
        play::{BlockChangedAck, BlockFace, BlockUpdate, InteractionHand, UseItemOn},
        play_s2c_items_trade_map::{SetCursorItemS2C, StackSummary},
        play_s2c_world_blocks::{
            LightProfile, LightUpdateData, PaletteRules, PalettedPayload,
            read_combined_chunk_coords,
        },
    },
};
use arrow_world::{
    arw::{
        v2::{
            ArwV2ArchiveInput, ArwV2ChunkInput, BucketGrid, CompactSection, GlobalPalettes,
            RegionCoord, ZlibCompressor,
        },
        wal::{StdDirectorySync, WalSchemaBinding},
    },
    nbt::TypedNbtCompound,
    types::{BIOME_SECTION_VOLUME, DATA_VERSION_26_3},
};
use bytes::BytesMut;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;
use v5_contracts::TestClient;

const WAIT: Duration = Duration::from_secs(30);
const CHILD_WORLD: &str = "ARROW_N3_CHEST_OBSTRUCTION_CHILD_WORLD";
const CASE: &str =
    "chest_obstruction_gate::t2_live_chest_obstruction_preserves_inventory_and_reopens";
const C: ChunkPos = ChunkPos::new(0, 0);
const A: &str = "ChestGateActor";
const SINGLE: BlockPos = BlockPos::new(2, 65, 1);
const LEFT: BlockPos = BlockPos::new(1, 65, 3);
const RIGHT: BlockPos = BlockPos::new(2, 65, 3);
const FURNACE: BlockPos = BlockPos::new(3, 65, 1);
const HOPPER: BlockPos = BlockPos::new(4, 65, 1);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-chest-obstruction-{}", Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        let world = p.join("world");
        fs::create_dir(&world).unwrap();
        Self(world)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(self.0.parent().unwrap()) {
            eprintln!("scratch cleanup: {e}");
        }
    }
}
fn config(root: &Path) -> EngineConfig {
    EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: root.to_owned(),
        plugins_dir: root.join("plugins"),
        max_players: 2,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(A)]),
        view_distance: 2,
        storage_format: WorldStorageFormat::ArwV2Wal,
        generated_dir: std::env::var_os("ARROW_OFFICIAL_GENERATED")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated")),
        ..EngineConfig::default()
    }
}
fn state_name(o: &OfficialData, id: u32) -> String {
    let s = BlockStateId(id);
    let name = o.block_name(o.block_id(s).unwrap()).unwrap();
    let props = o.block_state_properties(s).unwrap();
    if props.is_empty() {
        name.to_owned()
    } else {
        format!(
            "{name}[{}]",
            props
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}
type RegionInputs = BTreeMap<(WorldStorageKey, RegionCoord), ArwV2ArchiveInput>;
fn world_key() -> WorldStorageKey {
    WorldStorageKey::new("minecraft:overworld").unwrap()
}
fn courtyard_baseline(o: &OfficialData) -> RegionInputs {
    // Match the real boot's canonical courtyard: the durable marker includes
    // exact global section state data, not merely a matching region name.
    let mut world = WorldState::new(64);
    let biome = o.biome_id("minecraft:plains").unwrap();
    assert!(world.ensure_courtyard_chunks(o, biome).unwrap() > 0);
    let positions = world.loaded_chunk_positions();
    let mut ids = BTreeSet::from([BlockStateId::AIR.0]);
    for &pos in &positions {
        let chunk = world.chunk(pos).unwrap();
        assert_eq!(chunk.uniform_biome_registry_id(), Some(biome));
        let section_count = (0usize..)
            .take_while(|&n| chunk.section(n).is_some())
            .count();
        for n in 0..section_count {
            ids.extend(chunk.section(n).unwrap().to_dense_u32());
        }
    }
    let names = ids.iter().map(|&id| state_name(o, id)).collect::<Vec<_>>();
    let local = ids
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, u32::try_from(i).unwrap()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(local[&BlockStateId::AIR.0], 0);
    let mut regions = RegionInputs::new();
    for pos in positions {
        let chunk = world.chunk(pos).unwrap();
        let region = RegionCoord::from_chunk(pos.x, pos.z);
        let section_count = (0usize..)
            .take_while(|&n| chunk.section(n).is_some())
            .count();
        assert_eq!(section_count, 24);
        let sections = (0..section_count)
            .map(|n| {
                let section = chunk.section(n).unwrap();
                Arc::new(if let Some(id) = section.is_uniform() {
                    CompactSection::Uniform(local[&id.0])
                } else {
                    CompactSection::Dense(Box::new(section.to_dense_u32().map(|id| local[&id])))
                })
            })
            .collect();
        regions
            .entry((world_key(), region))
            .or_insert_with(|| ArwV2ArchiveInput {
                region,
                grid: BucketGrid::Grid4x4,
                data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
                section_min_y: -4,
                section_count: 24,
                palettes: GlobalPalettes {
                    blocks: names.clone(),
                    biomes: vec!["minecraft:plains".to_owned()],
                },
                chunks: Vec::new(),
            })
            .chunks
            .push(ArwV2ChunkInput {
                cx: pos.x,
                cz: pos.z,
                block_sections: sections,
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: Vec::new(),
                wire_cache: None,
            });
    }
    regions
}
fn persist(root: &Path) -> PersistHandle {
    let official = shared_official_arc();
    let schema = WalSchemaBinding {
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        palette_hash: official.blocks_report_sha256(),
    };
    let baseline = courtyard_baseline(&official);
    let store = Arc::new(
        ArwV2RegionStore::new(official, schema, Arc::new(ZlibCompressor::default())).unwrap(),
    );
    let handle = PersistHandle::open_or_bootstrap_arw_v2(
        root,
        16,
        schema,
        store,
        Arc::new(StdDirectorySync),
        baseline,
    )
    .unwrap();
    assert!(handle.arw_only());
    handle
}
type Entry = (BlockPos, BlockStateId, PersistedBlockEntity);
fn entry(
    pos: BlockPos,
    name: &str,
    generation: u64,
    capacity: usize,
    slots: BTreeMap<usize, ItemStack>,
    nbt: TypedNbtCompound,
) -> Entry {
    let o = shared_official_data();
    let state = o.block_state_by_name(name).unwrap();
    let kind = o
        .block_entity_type_name(o.block_entity_type_for_state(state).unwrap())
        .unwrap()
        .to_owned();
    (
        pos,
        state,
        PersistedBlockEntity {
            kind,
            generation: BlockEntityGen(generation),
            nbt,
            container: Some(PersistedContainer {
                capacity,
                revision: 0,
                slots,
            }),
            container_rev: 0,
        },
    )
}
fn clean_persist(handle: &mut PersistHandle) -> arrow_engine::persist::ShutdownReport {
    let r = handle.shutdown_and_drain(WAIT).unwrap();
    assert_eq!(
        (
            r.metrics.pending_commands,
            r.metrics.pending_saves,
            r.metrics.unresolved_failed_saves,
            r.metrics.failed
        ),
        (0, 0, 0, 0)
    );
    r
}
fn seed(
    root: &Path,
    entries: &[Entry],
    overlays: &[(BlockPos, BlockStateId)],
    item: ItemId,
) -> PlayerSaveRecord {
    let mut blocks = BTreeMap::new();
    let mut block_entities = BTreeMap::new();
    for (pos, state, be) in entries {
        assert_eq!(pos.chunk_pos(), C);
        let local = pos.local_pos().unwrap();
        assert!(blocks.insert(local, *state).is_none());
        assert!(block_entities.insert(local, Some(be.clone())).is_none());
    }
    for &(pos, state) in overlays {
        assert_eq!(pos.chunk_pos(), C);
        assert!(blocks.insert(pos.local_pos().unwrap(), state).is_none());
    }
    let record = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: C,
        save_gen: SaveGen(1),
        blocks,
        block_entities,
    };
    // A nonempty main inventory, empty selected hand and empty cursor make
    // conservation observable instead of comparing only two empty inventories.
    let player = PlayerSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid: offline_player_uuid(A),
        save_gen: SaveGen(1),
        pos: Vec3d::new(0.5, 65.0, 0.5),
        rot: Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        gamemode: GameMode::Survival,
        allow_flight: false,
        flying: false,
        held_slot: 0,
        slots: BTreeMap::from([(9, ItemStack::new(item, 5))]),
        effects: Vec::new(),
        cursor_item: None,
    };
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 1,
            ops: vec![
                CoupledSaveOp::ArwChunk {
                    world: world_key(),
                    record,
                },
                CoupledSaveOp::Player(player.clone()),
            ],
        })
        .unwrap();
    let drained = clean_persist(&mut handle);
    let expected = vec![
        (
            PersistKey::Chunk {
                world: world_key(),
                chunk: C,
            },
            SaveGen(1),
        ),
        (PersistKey::Player(player.uuid), SaveGen(1)),
    ];
    assert!(matches!(drained.events.as_slice(),
        [PersistEvent::CoupledSaved { tx_id: 1, generations }] if *generations == expected));
    player
}
struct Live {
    child: Child,
    log: PathBuf,
}
impl Drop for Live {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
impl Live {
    async fn start(root: &Path) -> (Self, SocketAddr) {
        let log = root
            .parent()
            .unwrap()
            .join(format!("{}.out", Uuid::new_v4()));
        let out = fs::File::create_new(&log).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CASE, "--nocapture", "--test-threads=1"])
            .env(CHILD_WORLD, root)
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        let mut live = Self { child, log };
        let deadline = Instant::now() + WAIT;
        loop {
            let text = fs::read_to_string(&live.log).unwrap();
            assert!(live.child.try_wait().unwrap().is_none(), "{text}");
            if let Some(addr) = text
                .lines()
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, s)| s))
            {
                let addr: SocketAddr = addr.trim().parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                return (live, addr);
            }
            assert!(Instant::now() < deadline, "ready timeout: {text}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn stop(mut self) {
        assert!(self.child.try_wait().unwrap().is_none());
        assert!(
            Command::new("/bin/kill")
                .args(["-INT", "--", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                assert!(s.success(), "{}", fs::read_to_string(&self.log).unwrap());
                break;
            }
            assert!(Instant::now() < deadline, "stop timeout");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let text = fs::read_to_string(&self.log).unwrap();
        assert_eq!(text.matches("ARROW_READY ").count(), 1);
        let stops = text
            .lines()
            .filter_map(|l| l.split_once("ARROW_STOP ").map(|(_, s)| s))
            .collect::<Vec<_>>();
        assert_eq!(stops.len(), 1);
        let fields = stops[0]
            .split_whitespace()
            .map(|p| p.split_once('=').unwrap())
            .collect::<BTreeMap<_, _>>();
        assert_eq!(fields.len(), 8);
        for name in [
            "pending_saves",
            "unresolved_failed_saves",
            "critical_overflows",
            "sdk_snapshot_overflows",
            "sdk_command_overflows",
            "sdk_callback_faults",
            "closed_unsent_frames",
        ] {
            assert_eq!(fields[name], "0", "{name}: {text}");
        }
        assert!(fields["written"].parse::<u64>().unwrap() > 0);
    }
}
struct Peer {
    client: TestClient,
    history: Vec<RawPacket>,
    bytes: usize,
    next_sequence: i32,
}
impl Peer {
    async fn receive(&mut self, wait: Duration) {
        if let Some(p) = self.client.recv_packet_timeout(wait).await.unwrap() {
            assert_ne!(p.id, play::clientbound::DISCONNECT);
            self.bytes += p.payload.len();
            assert!(self.bytes <= 128 * 1024 * 1024 && self.history.len() < 32768);
            self.history.push(p);
        }
    }
    async fn wait<T>(
        &mut self,
        mut from: usize,
        mut parse: impl FnMut(&RawPacket) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            for p in &self.history[from..] {
                if let Some(v) = parse(p) {
                    return v;
                }
            }
            from = self.history.len();
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "missing live packet after {from} packets"
            );
            self.receive(remaining.min(Duration::from_millis(250)))
                .await;
        }
    }
    async fn join(
        addr: SocketAddr,
        entries: &[Entry],
        states: &[(BlockPos, BlockStateId)],
    ) -> Self {
        let mut p = Self {
            client: TestClient::connect_and_login(addr, A).await.unwrap(),
            history: Vec::new(),
            bytes: 0,
            next_sequence: 1,
        };
        p.wait(0, |raw| {
            if raw.id != play::clientbound::PLAYER_POSITION {
                return None;
            }
            let mut r = PacketReader::new(&raw.payload);
            assert!(r.read_varint().unwrap() > 0);
            assert!(r.read_dvec3().unwrap().is_finite());
            assert!(r.read_dvec3().unwrap().is_finite());
            assert!(r.read_f32().unwrap().is_finite() && r.read_f32().unwrap().is_finite());
            assert_eq!(r.read_i32().unwrap(), 0);
            assert!(r.is_empty());
            Some(())
        })
        .await;
        p.wait(0, |raw| chunk_rows(raw, entries, states)).await;
        p.client.send_player_loaded().await.unwrap();
        p
    }

    async fn use_on(&mut self, pos: BlockPos) -> (usize, i32) {
        let from = self.history.len();
        let sequence = self.next_sequence;
        self.next_sequence = sequence.checked_add(1).unwrap();
        let mut buf = BytesMut::new();
        // Click the side, not the occluded top face.
        UseItemOn {
            hand: InteractionHand::MainHand,
            location: arrow_protocol::BlockPos::new(pos.x, pos.y, pos.z),
            face: BlockFace::North,
            cursor_x: 0.5,
            cursor_y: 0.5,
            cursor_z: 0.0,
            inside: false,
            world_border_hit: false,
            sequence,
        }
        .encode(&mut buf)
        .unwrap();
        self.client
            .send_packet(UseItemOn::PACKET_ID, &buf)
            .await
            .unwrap();
        (from, sequence)
    }

    async fn ack(&mut self, from: usize, sequence: i32) {
        self.wait(from, |raw| {
            decode(raw, BlockChangedAck::PACKET_ID, BlockChangedAck::decode)
                .filter(|ack| ack.sequence == sequence)
        })
        .await;
    }
    async fn open(&mut self, pos: BlockPos, kind: &str, slots: usize) -> ContainerSetContent {
        let (from, sequence) = self.use_on(pos).await;
        let screen = self
            .wait(from, |raw| {
                decode(raw, OpenScreen::PACKET_ID, OpenScreen::decode_body)
            })
            .await;
        assert!((1..=100).contains(&screen.container_id));
        assert_eq!(screen.menu_type, menu::by_name(kind).unwrap());
        let content = self.content(from, screen.container_id).await;
        assert_eq!(content.items.len(), slots + 36);
        self.ack(from, sequence).await;
        content
    }

    async fn blocked(&mut self, pos: BlockPos, inventory: &[WireStack]) {
        let (start, sequence) = self.use_on(pos).await;
        // A real sequenced action acknowledgement is mandatory, not a timeout.
        self.wait(start, |raw| {
            assert_ne!(
                raw.id,
                OpenScreen::PACKET_ID,
                "blocked chest opened at {pos:?}"
            );
            decode(raw, BlockChangedAck::PACKET_ID, BlockChangedAck::decode)
                .filter(|ack| ack.sequence == sequence)
        })
        .await;
        // A subsequent successful, independently typed furnace open proves
        // forward progress on this same FIFO, including the earlier ACK.
        let (from, barrier) = self.use_on(FURNACE).await;
        let control = self
            .wait(from, |raw| {
                decode(raw, OpenScreen::PACKET_ID, OpenScreen::decode_body)
            })
            .await;
        assert_eq!(
            control.menu_type,
            menu::by_name("minecraft:furnace").unwrap(),
            "blocked chest emitted a screen before the positive furnace barrier at {pos:?}"
        );
        assert!((1..=100).contains(&control.container_id));
        let content = self.content(from, control.container_id).await;
        self.ack(from, barrier).await;
        assert_eq!(content.items.len(), 39);
        assert_menu(&content, 3, &[], inventory);
        let mut screens = 0;
        for raw in &self.history[start..] {
            if let Some(screen) = decode(raw, OpenScreen::PACKET_ID, OpenScreen::decode_body) {
                screens += 1;
                assert_eq!(screen.container_id, control.container_id);
                assert_eq!(
                    screen.menu_type, control.menu_type,
                    "blocked chest opened at {pos:?}"
                );
            }
            if let Some(cursor) = decode(raw, SetCursorItemS2C::PACKET_ID, SetCursorItemS2C::decode)
            {
                assert_eq!(cursor.contents.summary(), StackSummary::Empty);
            }
            if let Some(content) = decode(
                raw,
                ContainerSetContent::PACKET_ID,
                ContainerSetContent::decode_body,
            ) {
                assert!(
                    content.container_id == 0 || content.container_id == control.container_id,
                    "unexpected blocked container content"
                );
                assert_eq!(content.carried_item, WireStack::Empty);
            }
        }
        assert_eq!(screens, 1, "blocked chest opened at {pos:?}");
        self.close(control.container_id).await;
    }

    async fn set_above(&mut self, pos: BlockPos, state_name: &str) {
        let above = pos.offset(0, 1, 0).unwrap();
        let state = shared_official_data()
            .block_state_by_name(state_name)
            .unwrap();
        let from = self.history.len();
        self.client
            .send_command(&format!(
                "setblock {} {} {} {state_name}",
                above.x, above.y, above.z
            ))
            .await
            .unwrap();
        self.wait(from, |raw| {
            decode(raw, BlockUpdate::PACKET_ID, BlockUpdate::decode).filter(|update| {
                update.pos == arrow_protocol::BlockPos::new(above.x, above.y, above.z)
                    && update.block_state_id == i32::try_from(state.0).unwrap()
            })
        })
        .await;
    }
    async fn content(&mut self, from: usize, window: i32) -> ContainerSetContent {
        self.wait(from, |raw| {
            decode(
                raw,
                ContainerSetContent::PACKET_ID,
                ContainerSetContent::decode_body,
            )
            .filter(|c| c.container_id == window)
        })
        .await
    }
    async fn close(&mut self, window: i32) {
        let from = self.history.len();
        let mut b = BytesMut::new();
        ContainerCloseC2S {
            container_id: window,
        }
        .encode_body(&mut b)
        .unwrap();
        self.client
            .send_packet(ContainerCloseC2S::PACKET_ID, &b)
            .await
            .unwrap();
        self.wait(from, |raw| {
            decode(
                raw,
                ContainerCloseS2C::PACKET_ID,
                ContainerCloseS2C::decode_body,
            )
            .filter(|p| p.container_id == window)
        })
        .await;
    }
}
fn decode<T>(
    raw: &RawPacket,
    id: i32,
    read: impl FnOnce(&mut PacketReader<'_>) -> arrow_protocol::ProtocolResult<T>,
) -> Option<T> {
    if raw.id != id {
        return None;
    }
    let mut r = PacketReader::new(&raw.payload);
    let v = read(&mut r).unwrap();
    assert!(r.is_empty());
    Some(v)
}
fn bounded(v: i32, max: usize) -> usize {
    let n = usize::try_from(v).unwrap();
    assert!(n <= max);
    n
}
fn chunk_rows(
    raw: &RawPacket,
    entries: &[Entry],
    states: &[(BlockPos, BlockStateId)],
) -> Option<()> {
    if raw.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
        return None;
    }
    let mut r = PacketReader::new(&raw.payload);
    if read_combined_chunk_coords(&mut r).unwrap() != (C.x, C.z) {
        return None;
    }
    for _ in 0..bounded(r.read_varint().unwrap(), 64) {
        r.read_varint().unwrap();
        let n = bounded(r.read_varint().unwrap(), 4096);
        r.read_bytes(n * 8).unwrap();
    }
    let len = bounded(r.read_varint().unwrap(), MAX_CHUNK_SECTION_BUFFER_BYTES);
    let mut sections = PacketReader::new(r.read_bytes(len).unwrap());
    let rules = PaletteRules {
        cells: 4096,
        min_indirect: 4,
        max_indirect: 8,
        global_bits: global_block_state_bits(),
    };
    for sec in 0..DEFAULT_SECTION_COUNT {
        for _ in 0..2 {
            assert!((0..=4096).contains(&sections.read_i16().unwrap()));
        }
        let palette = PalettedPayload::read(&mut sections, rules, &|id| {
            blocks::block_state_info(id).is_some()
        })
        .unwrap();
        for (pos, expected) in states
            .iter()
            .filter(|(p, _)| usize::try_from((p.y - DEFAULT_MIN_Y).div_euclid(16)).unwrap() == sec)
        {
            let i = block_section_index(
                pos.x.rem_euclid(16) as usize,
                pos.y.rem_euclid(16) as usize,
                pos.z.rem_euclid(16) as usize,
            );
            let packed = |bits: u8, words: &[u64]| {
                let width = usize::from(bits);
                let n = 64 / width;
                ((words[i / n] >> ((i % n) * width)) & ((1u64 << bits) - 1)) as usize
            };
            let id = match &palette {
                PalettedPayload::Single(id) => *id,
                PalettedPayload::Indirect {
                    bits,
                    palette,
                    words,
                } => palette[packed(*bits, words)],
                PalettedPayload::Global { bits, words } => {
                    i32::try_from(packed(*bits, words)).unwrap()
                }
            };
            assert_eq!(BlockStateId(u32::try_from(id).unwrap()), *expected);
        }
        let bits = sections.read_u8().unwrap();
        assert!(bits <= 31);
        if bits == 0 {
            sections.read_varint().unwrap();
        } else {
            if bits <= 3 {
                let n = bounded(sections.read_varint().unwrap(), 1usize << bits);
                assert!(n > 0);
                for _ in 0..n {
                    sections.read_varint().unwrap();
                }
            }
            sections
                .read_bytes(64usize.div_ceil(64 / usize::from(bits)) * 8)
                .unwrap();
        }
    }
    assert!(sections.is_empty());
    let o = shared_official_data();
    let expected = entries
        .iter()
        .map(|(p, s, _)| {
            (
                (
                    p.x.rem_euclid(16) as u8,
                    i16::try_from(p.y).unwrap(),
                    p.z.rem_euclid(16) as u8,
                ),
                o.block_entity_type_for_state(*s).unwrap(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut found = BTreeMap::new();
    for _ in 0..bounded(r.read_varint().unwrap(), entries.len()) {
        let xz = r.read_u8().unwrap();
        let y = r.read_i16().unwrap();
        let kind = r.read_varint().unwrap();
        assert_eq!(
            r.read_u8().unwrap(),
            0,
            "public BE must have empty TAG_END, never private NBT"
        );
        assert!(found.insert((xz >> 4, y, xz & 15), kind).is_none());
    }
    assert_eq!(found, expected);
    let profile = LightProfile {
        section_min_y: -4,
        section_count: 24,
        has_sky: true,
    };
    LightUpdateData::read_data(&mut r, profile)
        .unwrap()
        .validate_initial_full(profile)
        .unwrap();
    assert!(r.is_empty());
    Some(())
}
fn wire(item: ItemId, n: i32) -> WireStack {
    if n == 0 {
        WireStack::Empty
    } else {
        WireStack::Present {
            item_id: i32::try_from(item.0).unwrap(),
            count: n,
            patch: Default::default(),
        }
    }
}
fn assert_menu(
    content: &ContainerSetContent,
    slots: usize,
    occupied: &[(usize, WireStack)],
    inventory: &[WireStack],
) {
    assert_eq!(content.items.len(), slots + 36);
    assert_eq!(
        &content.items[slots..],
        inventory,
        "player inventory changed"
    );
    assert_eq!(content.carried_item, WireStack::Empty);
    for (index, actual) in content.items[..slots].iter().enumerate() {
        let expected = occupied
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, item)| item)
            .unwrap_or(&WireStack::Empty);
        assert_eq!(actual, expected, "container slot {index} changed");
    }
}

#[tokio::test]
async fn t2_live_chest_obstruction_preserves_inventory_and_reopens() {
    if let Some(root) = std::env::var_os(CHILD_WORLD) {
        let root = PathBuf::from(root);
        assert!(root.is_absolute() && root.is_dir());
        let engine = ArrowEngine::boot(config(&root)).await.unwrap();
        assert!(engine.persistence_arw_only());
        engine.run_until_signal().await.unwrap();
        return;
    }
    let official = shared_official_data();
    let stone = official.item_by_name("minecraft:stone").unwrap();
    let solid = official.block_state_by_name("minecraft:stone").unwrap();
    let root = Scratch::new();
    let entries = vec![
        entry(
            SINGLE,
            "minecraft:chest[facing=north,type=single]",
            71,
            27,
            BTreeMap::from([(0, ItemStack::new(stone, 7))]),
            TypedNbtCompound::new(),
        ),
        entry(
            LEFT,
            "minecraft:chest[facing=north,type=left]",
            72,
            27,
            BTreeMap::from([(0, ItemStack::new(stone, 11))]),
            TypedNbtCompound::new(),
        ),
        entry(
            RIGHT,
            "minecraft:chest[facing=north,type=right]",
            73,
            27,
            BTreeMap::from([(0, ItemStack::new(stone, 13))]),
            TypedNbtCompound::new(),
        ),
        entry(
            FURNACE,
            "minecraft:furnace[lit=false]",
            74,
            3,
            BTreeMap::new(),
            TypedNbtCompound::new(),
        ),
        entry(
            HOPPER,
            "minecraft:hopper[facing=east,enabled=false]",
            75,
            5,
            BTreeMap::new(),
            TypedNbtCompound::new(),
        ),
    ];
    let overlays = [
        (SINGLE.offset(0, 1, 0).unwrap(), solid),
        (LEFT.offset(0, 1, 0).unwrap(), solid),
        (RIGHT.offset(0, 1, 0).unwrap(), BlockStateId::AIR),
        (FURNACE.offset(0, 1, 0).unwrap(), solid),
        (HOPPER.offset(0, 1, 0).unwrap(), solid),
    ];
    let states = entries
        .iter()
        .map(|(pos, state, _)| (*pos, *state))
        .chain(overlays.iter().copied())
        .collect::<Vec<_>>();
    let seeded_player = seed(&root.0, &entries, &overlays, stone);
    let (live, addr) = Live::start(&root.0).await;
    let mut peer = Peer::join(addr, &entries, &states).await;

    // Controls under conducting blocks still open; seed the independent
    // inventory witness before the first blocked interaction.
    let initial = peer.open(FURNACE, "minecraft:furnace", 3).await;
    let inventory = initial.items[3..].to_vec();
    assert_eq!(
        inventory.iter().filter(|s| **s == wire(stone, 5)).count(),
        1
    );
    assert_eq!(
        inventory.iter().filter(|s| **s != WireStack::Empty).count(),
        1
    );
    assert_menu(&initial, 3, &[], &inventory);
    peer.close(initial.container_id).await;
    let hopper = peer.open(HOPPER, "minecraft:hopper", 5).await;
    assert_menu(&hopper, 5, &[], &inventory);
    peer.close(hopper.container_id).await;

    // MC 26.3 ChestBlock uses isRedstoneConductor(above), not non-air.
    peer.blocked(SINGLE, &inventory).await;
    peer.set_above(SINGLE, "minecraft:air").await;
    let opened = peer.open(SINGLE, "minecraft:generic_9x3", 27).await;
    assert_menu(&opened, 27, &[(0, wire(stone, 7))], &inventory);
    peer.close(opened.container_id).await;
    peer.set_above(SINGLE, "minecraft:glass").await;
    let glass = peer.open(SINGLE, "minecraft:generic_9x3", 27).await;
    assert_menu(&glass, 27, &[(0, wire(stone, 7))], &inventory);
    peer.close(glass.container_id).await;

    // Facing north, left half connects clockwise (east). Vanilla combines
    // the RIGHT/FIRST inventory before LEFT/SECOND, regardless of clicked half.
    let double = [(0, wire(stone, 13)), (27, wire(stone, 11))];
    peer.blocked(LEFT, &inventory).await;
    peer.blocked(RIGHT, &inventory).await;
    peer.set_above(LEFT, "minecraft:air").await;
    for pos in [LEFT, RIGHT] {
        let opened = peer.open(pos, "minecraft:generic_9x6", 54).await;
        assert_menu(&opened, 54, &double, &inventory);
        peer.close(opened.container_id).await;
    }
    peer.set_above(RIGHT, "minecraft:stone").await;
    peer.blocked(LEFT, &inventory).await;
    peer.blocked(RIGHT, &inventory).await;
    peer.set_above(RIGHT, "minecraft:air").await;
    for pos in [RIGHT, LEFT] {
        let opened = peer.open(pos, "minecraft:generic_9x6", 54).await;
        assert_menu(&opened, 54, &double, &inventory);
        peer.close(opened.container_id).await;
    }
    drop(peer);
    live.stop().await;

    let mut handle = persist(&root.0);
    handle
        .try_submit(PersistCommand::Load(PersistKey::Player(seeded_player.uuid)))
        .unwrap();
    let saved = clean_persist(&mut handle);
    let [
        PersistEvent::Loaded {
            key,
            record: Some(PersistRecord::Player(player)),
        },
    ] = saved.events.as_slice()
    else {
        panic!("actual final durable player snapshot absent");
    };
    assert_eq!(*key, PersistKey::Player(seeded_player.uuid));
    assert!(player.save_gen.0 > seeded_player.save_gen.0);
    assert_eq!(player.slots, seeded_player.slots);
    assert_eq!(player.held_slot, seeded_player.held_slot);
    assert!(player.cursor_item.is_none());

    let reboot = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    for (pos, state, be) in &entries {
        assert_eq!(reboot.world_block_state(*pos), Some(*state));
        let actual = reboot.world_block_entity(*pos).unwrap();
        assert_eq!(actual.r#gen, be.generation);
        let expected = be.container.as_ref().unwrap();
        let slots = actual
            .container()
            .unwrap()
            .iter()
            .map(|(i, stack)| (i, stack.clone()))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(slots, expected.slots);
    }
    assert_eq!(
        reboot.world_block_state(SINGLE.offset(0, 1, 0).unwrap()),
        official.block_state_by_name("minecraft:glass")
    );
    for pos in [LEFT, RIGHT] {
        assert_eq!(
            reboot.world_block_state(pos.offset(0, 1, 0).unwrap()),
            Some(BlockStateId::AIR)
        );
    }
    let stop = reboot.shutdown().await.unwrap();
    assert_eq!(stop.persistence.metrics.unresolved_failed_saves, 0);
}
