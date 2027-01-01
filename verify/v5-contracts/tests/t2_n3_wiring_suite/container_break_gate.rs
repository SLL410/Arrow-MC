//! Independent D-035 filled-container destruction/restart conservation gate. No standalone feature invocation
//! substitutes for the real tick, packet, receipt and durable owner path.
use super::common::{shared_official_arc, shared_official_data};
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::{ArrowEngine, EngineStopReport},
    official::OfficialData,
    persist::{
        ArwChunkDeltaRecord, CoupledSaveOp, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent,
        PersistHandle, PersistKey, PersistRecord, PersistedBlockEntity, PersistedContainer,
        PlayerSaveRecord, WorldStorageKey, region_store::ArwV2RegionStore,
    },
    state::world::WorldState,
};
use arrow_game::{
    item::{ComponentPatchEntry, ItemComponents, ItemStack},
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
        display::{EntityDataValue, SetEntityDataTyped},
        inventory::{
            ChangedSlot, ClickType, ContainerClickC2S, ContainerCloseC2S, ContainerCloseS2C,
            ContainerSetContent, ContainerSetSlot, DataComponent, DataComponentPatch, HashedStack,
            ItemStack as WireStack, OpenScreen,
        },
        play::{
            BlockChangedAck, BlockFace, BlockUpdate, InteractionHand, PlayerPositionFlags,
            UseItemOn,
        },
        play_ext::entity_metadata_index,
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
const CHILD_WORLD: &str = "ARROW_N3_CONTAINER_BREAK_CHILD_WORLD";
const CASE: &str = "container_break_gate::t2_live_filled_container_break_and_restart_conservation";
const CHEST: BlockPos = BlockPos::new(2, 65, 2);
const OTHER_HALF: BlockPos = BlockPos::new(3, 65, 2);
const FURNACE: BlockPos = BlockPos::new(2, 65, 4);
const HOPPER: BlockPos = BlockPos::new(3, 65, 4);
const BROKEN: [BlockPos; 3] = [CHEST, FURNACE, HOPPER];
const C: ChunkPos = ChunkPos::new(0, 0);
const A: &str = "BreakActor";
const B: &str = "BreakViewer";
const A_POS: Vec3d = Vec3d::new(0.5, 65.0, 3.5);
const B_POS: Vec3d = Vec3d::new(1.0, 65.0, 3.0);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-container-gate-{}", Uuid::new_v4()));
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
        max_players: 4,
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
fn seed(root: &Path, entries: &[Entry], clear: &[BlockPos], players: &[PlayerSaveRecord]) {
    let mut blocks = BTreeMap::new();
    let mut block_entities = BTreeMap::new();
    for (pos, state, be) in entries {
        assert_eq!(pos.chunk_pos(), C);
        let local = pos.local_pos().unwrap();
        assert!(blocks.insert(local, *state).is_none());
        assert!(block_entities.insert(local, Some(be.clone())).is_none());
    }
    for pos in clear {
        assert_eq!(pos.chunk_pos(), C);
        assert!(
            blocks
                .insert(pos.local_pos().unwrap(), BlockStateId::AIR)
                .is_none()
        );
    }
    let record = ArwChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: C,
        save_gen: SaveGen(1),
        blocks,
        block_entities,
    };
    let mut ops = vec![CoupledSaveOp::ArwChunk {
        world: world_key(),
        record,
    }];
    ops.extend(players.iter().cloned().map(CoupledSaveOp::Player));
    let mut expected = BTreeSet::from([(
        PersistKey::Chunk {
            world: world_key(),
            chunk: C,
        },
        SaveGen(1),
    )]);
    expected.extend(
        players
            .iter()
            .map(|p| (PersistKey::Player(p.uuid), p.save_gen)),
    );
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::SaveCoupled { tx_id: 1, ops })
        .unwrap();
    let drained = clean_persist(&mut handle);
    let [
        PersistEvent::CoupledSaved {
            tx_id: 1,
            generations,
        },
    ] = drained.events.as_slice()
    else {
        panic!("seed not durably coupled: {:?}", drained.events);
    };
    assert_eq!(
        generations.iter().cloned().collect::<BTreeSet<_>>(),
        expected
    );
    assert_eq!(generations.len(), expected.len());
    assert!(drained.metrics.written > 0);
}

fn arw_only(root: &Path) {
    fn visit(dir: &Path, archives: &mut usize) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                visit(&p, archives);
            } else {
                assert!(
                    !(dir.file_name().is_some_and(|s| s == "chunks")
                        && p.extension().is_some_and(|s| s == "json"))
                );
                if p.extension().is_some_and(|s| s == "arw") {
                    *archives += 1;
                }
            }
        }
    }
    assert!(
        fs::read(root.join("arw_v2.mode"))
            .unwrap()
            .starts_with(b"ARWWLD02:durable-v1")
    );
    assert!(root.join("arw_v2.ready").is_file());
    let mut archives = 0;
    visit(root, &mut archives);
    assert!(archives > 0);
}
fn stop_report(r: EngineStopReport, wrote: bool) {
    assert_eq!(
        (
            r.critical_overflows,
            r.snapshot_overflows,
            r.sdk_command_overflows,
            r.sdk_callback_faults,
            r.closed_unsent_frames
        ),
        (0, 0, 0, 0, 0)
    );
    let m = r.persistence.metrics;
    assert_eq!(
        (
            m.pending_commands,
            m.pending_saves,
            m.unresolved_failed_saves,
            m.failed
        ),
        (0, 0, 0, 0)
    );
    if wrote {
        assert!(m.written > 0);
    }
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
    async fn stop(mut self, wrote: bool) {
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
        if wrote {
            assert!(fields["written"].parse::<u64>().unwrap() > 0);
        }
    }
}

struct Peer {
    client: TestClient,
    history: Vec<RawPacket>,
    bytes: usize,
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
    async fn observe(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            self.receive(deadline.saturating_duration_since(Instant::now()))
                .await;
        }
    }
    async fn join(
        addr: SocketAddr,
        name: &str,
        entries: &[Entry],
        air: &[BlockPos],
        expected_pos: Vec3d,
    ) -> Self {
        let mut p = Self {
            client: TestClient::connect_and_login(addr, name).await.unwrap(),
            history: Vec::new(),
            bytes: 0,
        };
        let pose = p
            .wait(0, |raw| {
                if raw.id != play::clientbound::PLAYER_POSITION {
                    return None;
                }
                let mut r = PacketReader::new(&raw.payload);
                assert!(r.read_varint().unwrap() > 0);
                let pose = r.read_dvec3().unwrap();
                assert_eq!(
                    pose,
                    glam::DVec3::new(expected_pos.x, expected_pos.y, expected_pos.z)
                );
                assert!(r.read_dvec3().unwrap().is_finite());
                assert!(r.read_f32().unwrap().is_finite() && r.read_f32().unwrap().is_finite());
                assert!(
                    PlayerPositionFlags::from_bits(r.read_i32().unwrap())
                        .unwrap()
                        .is_empty()
                        && r.is_empty()
                );
                Some(pose)
            })
            .await;
        p.wait(0, |raw| chunk_rows(raw, entries, air)).await;
        p.client.send_player_loaded().await.unwrap();
        p.client.send_move(pose, 0.0, 0.0, true).await.unwrap();
        p
    }
    async fn open(
        &mut self,
        pos: BlockPos,
        sequence: i32,
        kind: &str,
        slots: usize,
    ) -> ContainerSetContent {
        let from = self.history.len();
        let mut buf = BytesMut::new();
        UseItemOn {
            hand: InteractionHand::MainHand,
            location: arrow_protocol::BlockPos::new(pos.x, pos.y, pos.z),
            face: BlockFace::Up,
            cursor_x: 0.5,
            cursor_y: 0.5,
            cursor_z: 0.5,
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
        let screen = self
            .wait(from, |raw| {
                decode(raw, OpenScreen::PACKET_ID, OpenScreen::decode_body)
            })
            .await;
        assert!((1..=100).contains(&screen.container_id));
        assert_eq!(screen.menu_type, menu::by_name(kind).unwrap());
        let c = self.content(from, screen.container_id).await;
        assert_eq!(c.items.len(), slots + 36);
        c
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
    async fn click(
        &mut self,
        window: i32,
        state: i32,
        slot: i16,
        button: i8,
        changed: HashedStack,
        carried: HashedStack,
    ) -> usize {
        let from = self.history.len();
        let mut b = BytesMut::new();
        ContainerClickC2S {
            container_id: window,
            state_id: state,
            slot,
            button,
            click_type: ClickType::Pickup,
            changed_slots: vec![ChangedSlot {
                slot,
                stack: changed,
            }],
            carried_item: carried,
        }
        .encode_body(&mut b)
        .unwrap();
        self.client
            .send_packet(ContainerClickC2S::PACKET_ID, &b)
            .await
            .unwrap();
        from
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
fn chunk_rows(raw: &RawPacket, entries: &[Entry], air: &[BlockPos]) -> Option<()> {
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
        for (pos, expected) in entries
            .iter()
            .map(|(p, s, _)| (p, *s))
            .chain(air.iter().map(|p| (p, BlockStateId::AIR)))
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
            assert_eq!(BlockStateId(u32::try_from(id).unwrap()), expected);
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
type Totals = BTreeMap<Vec<u8>, u64>;

fn expected_wire(stack: &ItemStack) -> WireStack {
    // Independent fixture oracle: only these explicitly seeded components
    // are allowed. Do not derive expected wire values from the engine adapter.
    let mut known = ItemComponents::default();
    let mut added = Vec::new();
    if let ComponentPatchEntry::Add(v) = &stack.components.damage {
        known.damage = ComponentPatchEntry::Add(*v);
        added.push(DataComponent::Damage(i32::try_from(*v).unwrap()));
    }
    if stack.components.unbreakable == ComponentPatchEntry::Add(true) {
        known.unbreakable = ComponentPatchEntry::Add(true);
        added.push(DataComponent::Unbreakable);
    }
    assert_eq!(stack.components, known);
    WireStack::Present {
        count: i32::from(stack.count),
        item_id: i32::try_from(stack.item.0).unwrap(),
        patch: DataComponentPatch {
            added,
            removed: Vec::new(),
        },
    }
}
fn wire_totals(stacks: impl IntoIterator<Item = WireStack>) -> Totals {
    let mut totals = Totals::new();
    for s in stacks {
        if let WireStack::Present {
            count,
            item_id,
            patch,
        } = s
        {
            assert!(count > 0);
            let mut key = BytesMut::new();
            WireStack::Present {
                count: 1,
                item_id,
                patch,
            }
            .write(&mut key)
            .unwrap();
            *totals.entry(key.to_vec()).or_default() += u64::try_from(count).unwrap();
        }
    }
    totals
}
fn expected_totals(stacks: &[ItemStack]) -> Totals {
    wire_totals(stacks.iter().map(expected_wire))
}
fn durable_totals(stacks: &[ItemStack]) -> Totals {
    // Serialize the entire native component patch, not its item ID, damage
    // alone, hash prediction, or component subset.
    let mut totals = Totals::new();
    for stack in stacks {
        assert!(stack.count > 0);
        let mut identity = stack.clone();
        identity.count = 1;
        *totals
            .entry(serde_json::to_vec(&identity).unwrap())
            .or_default() += u64::from(stack.count);
    }
    totals
}
fn combined(sets: impl IntoIterator<Item = Totals>) -> Totals {
    let mut out = Totals::new();
    for set in sets {
        for (key, count) in set {
            *out.entry(key).or_default() += count;
        }
    }
    out
}
fn player_seed(
    name: &str,
    pos: Vec3d,
    tool: Option<ItemStack>,
    filler: ItemStack,
) -> PlayerSaveRecord {
    // Full ordinary inventory prevents pickup from hiding duplicate/lost
    // ground drops; still verify BOTH actual inventories throughout.
    let mut slots = (0u8..36)
        .map(|slot| (slot, filler.clone()))
        .collect::<BTreeMap<_, _>>();
    if let Some(tool) = tool {
        slots.insert(0, tool);
    }
    PlayerSaveRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid: offline_player_uuid(name),
        save_gen: SaveGen(1),
        pos,
        rot: Rotation {
            yaw: 0.0,
            pitch: 0.0,
        },
        gamemode: GameMode::Survival,
        allow_flight: false,
        flying: false,
        held_slot: 0,
        slots,
        effects: Vec::new(),
        cursor_item: None,
    }
}
fn player_stacks(p: &PlayerSaveRecord) -> Vec<ItemStack> {
    assert!(p.cursor_item.is_none());
    p.slots.values().cloned().collect()
}
fn entry_stacks(e: &Entry) -> Vec<ItemStack> {
    e.2.container
        .as_ref()
        .unwrap()
        .slots
        .values()
        .cloned()
        .collect()
}
fn menu_totals(
    c: &ContainerSetContent,
    slots: usize,
    expected: &[ItemStack],
    player: &PlayerSaveRecord,
) -> (Totals, Totals) {
    assert_eq!(c.items.len(), slots + 36);
    assert_eq!(c.carried_item, WireStack::Empty);
    let top = wire_totals(c.items[..slots].iter().cloned());
    let inv = wire_totals(c.items[slots..].iter().cloned());
    assert_eq!(
        top,
        expected_totals(expected),
        "actual container component totals"
    );
    assert_eq!(
        inv,
        expected_totals(&player_stacks(player)),
        "actual player menu inventory"
    );
    (top, inv)
}
fn hash(item: ItemId, n: i32) -> HashedStack {
    if n == 0 {
        HashedStack::Empty
    } else {
        HashedStack::Present {
            item_id: i32::try_from(item.0).unwrap(),
            count: n,
            added_hashes: vec![],
            removed: vec![],
        }
    }
}
fn inventory_totals(peer: &Peer) -> Totals {
    let mut slots: Option<Vec<WireStack>> = None;
    let mut cursor = WireStack::Empty;
    for raw in &peer.history {
        if let Some(c) = decode(
            raw,
            ContainerSetContent::PACKET_ID,
            ContainerSetContent::decode_body,
        )
        .filter(|c| c.container_id == 0)
        {
            cursor = c.carried_item;
            assert_eq!(c.items.len(), 46);
            slots = Some(c.items);
        } else if let Some(delta) = decode(
            raw,
            ContainerSetSlot::PACKET_ID,
            ContainerSetSlot::decode_body,
        )
        .filter(|s| s.container_id == 0 && s.slot >= 0)
            && let Some(items) = slots.as_mut()
        {
            items[usize::try_from(delta.slot).unwrap()] = delta.item;
        } else if raw.id == play::clientbound::SET_PLAYER_INVENTORY {
            let mut r = PacketReader::new(&raw.payload);
            let slot = r.read_varint().unwrap();
            let value = WireStack::read(&mut r).unwrap();
            assert!(r.is_empty());
            let index = match slot {
                0..=8 => 36 + slot,
                9..=35 => slot,
                36..=39 => 44 - slot,
                40 => 45,
                _ => panic!("invalid player inventory slot: {slot}"),
            };
            if let Some(items) = slots.as_mut() {
                items[usize::try_from(index).unwrap()] = value;
            }
        }
    }
    assert_eq!(cursor, WireStack::Empty);
    wire_totals(slots.expect("actual full player inventory missing"))
}
fn drop_totals(peer: &Peer) -> Option<Totals> {
    let item_kind = i32::from(
        shared_official_data()
            .entity_by_name("minecraft:item")
            .unwrap()
            .0,
    );
    // A view of live entities by actual wire ID, not a sum of repeated
    // metadata snapshots or spawning events. RemoveEntities retires them.
    let mut items = BTreeMap::<i32, Option<WireStack>>::new();
    for raw in &peer.history {
        let mut r = PacketReader::new(&raw.payload);
        match raw.id {
            play::clientbound::ADD_ENTITY => {
                let id = r.read_varint().unwrap();
                let _uuid = r.read_uuid().unwrap();
                let kind = r.read_varint().unwrap();
                assert!(r.read_dvec3().unwrap().is_finite());
                assert!(r.read_lp_vec3().unwrap().is_finite());
                for _ in 0..3 {
                    r.read_angle().unwrap();
                }
                r.read_varint().unwrap();
                assert!(id > 0 && r.is_empty());
                if kind == item_kind {
                    assert!(
                        items.insert(id, None).is_none(),
                        "duplicated live entity ID"
                    );
                }
            }
            play::clientbound::SET_ENTITY_DATA => {
                let id = r.read_varint().unwrap();
                if let Some(slot) = items.get_mut(&id) {
                    let mut full = PacketReader::new(&raw.payload);
                    let value = SetEntityDataTyped::decode_body(&mut full).unwrap();
                    assert!(full.is_empty());
                    assert_eq!(value.entity_id, id);
                    for entry in value.entries {
                        if entry.index == entity_metadata_index::ITEM_ENTITY_STACK {
                            let EntityDataValue::ItemStack(stack) = entry.value else {
                                panic!("wrong serializer for actual item entity");
                            };
                            assert_ne!(stack, WireStack::Empty);
                            *slot = Some(stack);
                        }
                    }
                }
            }
            play::clientbound::REMOVE_ENTITIES => {
                for id in r.read_vec(4096, |r| r.read_varint()).unwrap() {
                    items.remove(&id);
                }
                assert!(r.is_empty());
            }
            _ => {}
        }
    }
    Some(wire_totals(
        items.into_values().collect::<Option<Vec<_>>>()?,
    ))
}
async fn wait_drops(peer: &mut Peer, expected: &Totals) -> Totals {
    let end = Instant::now() + WAIT;
    loop {
        if drop_totals(peer).as_ref() == Some(expected) {
            peer.observe().await;
            let actual =
                drop_totals(peer).expect("unresolved actual item metadata after observation");
            assert_eq!(
                &actual, expected,
                "later unexpected ground item count/component"
            );
            return actual;
        }
        let left = end.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "ground item conservation failed: expected {expected:?}, observed {:?}",
            drop_totals(peer)
        );
        peer.receive(left.min(Duration::from_millis(250))).await;
    }
}
async fn await_state(peer: &mut Peer, from: usize, pos: BlockPos, state: BlockStateId) {
    let target = arrow_protocol::BlockPos::new(pos.x, pos.y, pos.z);
    let mut states = Vec::new();
    let deadline = Instant::now() + WAIT;
    let mut cursor = from;
    loop {
        for raw in &peer.history[cursor..] {
            if let Some(update) =
                decode(raw, BlockUpdate::PACKET_ID, BlockUpdate::decode).filter(|p| p.pos == target)
            {
                states.push(update.block_state_id);
                if u32::try_from(update.block_state_id).unwrap() == state.0 {
                    return;
                }
            }
        }
        cursor = peer.history.len();
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "actual block did not reach {state:?} at {pos:?}; wire states {states:?}"
        );
        peer.receive(remaining.min(Duration::from_millis(250)))
            .await;
    }
}
async fn mine(a: &mut Peer, target: BlockPos, start: i32) -> usize {
    let from = a.history.len();
    let p = arrow_protocol::BlockPos::new(target.x, target.y, target.z);
    a.client
        .send_dig_start(p, BlockFace::Up, start)
        .await
        .unwrap();
    a.client
        .send_dig_finish(p, BlockFace::Up, start + 1)
        .await
        .unwrap();
    a.wait(from, |raw| {
        decode(raw, BlockChangedAck::PACKET_ID, BlockChangedAck::decode)
            .filter(|ack| ack.sequence == start + 1)
    })
    .await;
    // Existing real mining supports delayed destruction after early STOP.
    // Do not substitute an ACK for AIR or silently ignore an original-state resync.
    await_state(a, from, target, BlockStateId::AIR).await;
    from
}
async fn viewer_closed(b: &mut Peer, from: usize, window: i32) {
    // No C2S close from B: only the authoritative break may close this menu.
    b.wait(from, |raw| {
        decode(
            raw,
            ContainerCloseS2C::PACKET_ID,
            ContainerCloseS2C::decode_body,
        )
        .filter(|close| close.container_id == window)
    })
    .await;
}
async fn viewer_slot(
    b: &mut Peer,
    from: usize,
    window: i32,
    state: i32,
    slot: i16,
    expected: &WireStack,
) {
    b.wait(from, |raw| {
        if let Some(c) = decode(
            raw,
            ContainerSetContent::PACKET_ID,
            ContainerSetContent::decode_body,
        )
        .filter(|c| c.container_id == window)
        {
            assert_eq!(c.state_id, state);
            assert_eq!(&c.items[usize::try_from(slot).unwrap()], expected);
            assert_eq!(c.carried_item, WireStack::Empty);
            return Some(());
        }
        if let Some(s) = decode(
            raw,
            ContainerSetSlot::PACKET_ID,
            ContainerSetSlot::decode_body,
        )
        .filter(|s| s.container_id == window && s.slot == slot)
        {
            assert_eq!(s.state_id, state);
            assert_eq!(&s.item, expected);
            return Some(());
        }
        None
    })
    .await;
}
fn durable_records(root: &Path, player_seeds: &[PlayerSaveRecord], drops: &[ItemStack]) -> Totals {
    let mut handle = persist(root);
    let keys = [
        PersistKey::Player(player_seeds[0].uuid),
        PersistKey::Player(player_seeds[1].uuid),
        PersistKey::Drops { world: world_key() },
    ];
    for key in &keys {
        handle
            .try_submit(PersistCommand::Load(key.clone()))
            .unwrap();
    }
    let report = clean_persist(&mut handle);
    let mut records = BTreeMap::new();
    for event in report.events {
        let PersistEvent::Loaded {
            key,
            record: Some(record),
        } = event
        else {
            panic!("missing actual durable player/drop record");
        };
        assert!(records.insert(key, record).is_none());
    }
    assert_eq!(records.len(), keys.len());
    let mut all = Vec::new();
    for player in player_seeds {
        let PersistRecord::Player(actual) =
            records.remove(&PersistKey::Player(player.uuid)).unwrap()
        else {
            panic!("player record type");
        };
        assert_eq!(actual.uuid, player.uuid);
        assert!(actual.save_gen.0 >= player.save_gen.0);
        assert_eq!(actual.slots, player.slots);
        assert!(actual.cursor_item.is_none());
        all.extend(player_stacks(&actual));
    }
    let PersistRecord::Drops(actual) = records
        .remove(&PersistKey::Drops { world: world_key() })
        .unwrap()
    else {
        panic!("drop record type");
    };
    assert!(actual.save_gen.0 > 0);
    assert!(!actual.drops.is_empty());
    let mut ids = BTreeSet::new();
    for drop in &actual.drops {
        assert!(ids.insert(drop.entity.id));
        assert!(drop.pos.is_finite() && drop.velocity.is_finite());
    }
    let actual_drops = actual.drops.into_iter().map(|d| d.item).collect::<Vec<_>>();
    assert_eq!(
        durable_totals(&actual_drops),
        durable_totals(drops),
        "durable ground items incl all components"
    );
    all.extend(actual_drops);
    assert!(records.is_empty());
    durable_totals(&all)
}

#[tokio::test]
async fn t2_live_filled_container_break_and_restart_conservation() {
    if let Some(root) = std::env::var_os(CHILD_WORLD) {
        let root = PathBuf::from(root);
        assert!(root.is_absolute() && root.is_dir());
        let engine = ArrowEngine::boot(config(&root)).await.unwrap();
        assert!(engine.persistence_arw_only());
        engine.run_until_signal().await.unwrap();
        return;
    }
    let o = shared_official_data();
    let stack = |name: &str, count: u16| ItemStack::new(o.item_by_name(name).unwrap(), count);
    let mut damaged = stack("minecraft:diamond_sword", 1);
    damaged.set_damage(7);
    let mut tool = stack("minecraft:iron_pickaxe", 1);
    tool.components.unbreakable = ComponentPatchEntry::Add(true);
    let filler = stack("minecraft:cobblestone", 64);
    let players = [
        player_seed(A, A_POS, Some(tool), filler.clone()),
        player_seed(B, B_POS, None, filler),
    ];
    // 26.3 ChestBlock pair: LEFT points clockwise from north to east;
    // breaking the left half must leave the right half as SINGLE. The
    // pinned normal loot tables yield one chest/furnace/hopper on this
    // non-explosive survival break with the suitable unbreakable tool.
    let entries = vec![
        entry(
            CHEST,
            "minecraft:chest[facing=north,type=left]",
            71,
            27,
            BTreeMap::from([(0, damaged), (4, stack("minecraft:emerald", 7))]),
            TypedNbtCompound::new(),
        ),
        entry(
            OTHER_HALF,
            "minecraft:chest[facing=north,type=right]",
            72,
            27,
            BTreeMap::from([
                (3, stack("minecraft:diamond_sword", 1)),
                (9, stack("minecraft:emerald", 3)),
            ]),
            TypedNbtCompound::new(),
        ),
        entry(
            FURNACE,
            "minecraft:furnace[lit=false]",
            73,
            3,
            BTreeMap::from([
                (0, stack("minecraft:diamond", 5)),
                (2, stack("minecraft:iron_ingot", 6)),
            ]),
            TypedNbtCompound::new(),
        ),
        entry(
            HOPPER,
            "minecraft:hopper[facing=east,enabled=false]",
            74,
            5,
            BTreeMap::from([(0, stack("minecraft:gold_ingot", 11))]),
            TypedNbtCompound::new(),
        ),
    ];
    let root = Scratch::new();
    seed(
        &root.0,
        &entries,
        &[CHEST, OTHER_HALF, FURNACE, HOPPER].map(|p| p.offset(0, 1, 0).unwrap()),
        &players,
    );
    arw_only(&root.0);
    let (live, addr) = Live::start(&root.0).await;
    let mut a = Peer::join(addr, A, &entries, &[], A_POS).await;
    let mut b = Peer::join(addr, B, &entries, &[], B_POS).await;
    a.content(0, 0).await;
    b.content(0, 0).await;
    let a_before = inventory_totals(&a);
    let b_before = inventory_totals(&b);
    assert_eq!(a_before, expected_totals(&player_stacks(&players[0])));
    assert_eq!(b_before, expected_totals(&player_stacks(&players[1])));
    assert_eq!(drop_totals(&a), Some(Totals::new()));
    assert_eq!(drop_totals(&b), Some(Totals::new()));
    let left = entry_stacks(&entries[0]);
    let survivor = entry_stacks(&entries[1]);
    let furnace = entry_stacks(&entries[2]);
    let hopper = entry_stacks(&entries[3]);
    let mut double = left.clone();
    double.extend(survivor.iter().cloned());
    // Independent actual preimages for all three types; do not count a
    // double chest twice or both viewers of the same storage as two owners.
    let f = b.open(FURNACE, 1, "minecraft:furnace", 3).await;
    let (f_before, _) = menu_totals(&f, 3, &furnace, &players[1]);
    b.close(f.container_id).await;
    let h = b.open(HOPPER, 2, "minecraft:hopper", 5).await;
    let (h_before, _) = menu_totals(&h, 5, &hopper, &players[1]);
    b.close(h.container_id).await;
    let c = b.open(CHEST, 3, "minecraft:generic_9x6", 54).await;
    let (c_before, _) = menu_totals(&c, 54, &double, &players[1]);
    let expected_before = [
        player_stacks(&players[0]),
        player_stacks(&players[1]),
        double.clone(),
        furnace.clone(),
        hopper.clone(),
    ]
    .concat();
    assert_eq!(
        combined([a_before, b_before, f_before, h_before, c_before]),
        expected_totals(&expected_before)
    );

    let bfrom = b.history.len();
    let afrom = mine(&mut a, CHEST, 1).await;
    await_state(&mut b, bfrom, CHEST, BlockStateId::AIR).await;
    viewer_closed(&mut b, bfrom, c.container_id).await;
    let single = o
        .block_state_by_name("minecraft:chest[facing=north,type=single]")
        .unwrap();
    await_state(&mut a, afrom, OTHER_HALF, single).await;
    await_state(&mut b, bfrom, OTHER_HALF, single).await;
    let mut drops = left;
    drops.push(stack("minecraft:chest", 1));
    wait_drops(&mut a, &expected_totals(&drops)).await;
    wait_drops(&mut b, &expected_totals(&drops)).await;
    // Both actual viewers can reopen the surviving half as a single 27-slot
    // chest; its original slot stacks/components must be unchanged.
    let ca = a.open(OTHER_HALF, 3, "minecraft:generic_9x3", 27).await;
    menu_totals(&ca, 27, &survivor, &players[0]);
    let cb = b.open(OTHER_HALF, 4, "minecraft:generic_9x3", 27).await;
    menu_totals(&cb, 27, &survivor, &players[1]);
    let emerald = stack("minecraft:emerald", 3);
    let wire_emerald = expected_wire(&emerald);
    assert_eq!(ca.items[9], wire_emerald);
    assert_eq!(cb.items[9], wire_emerald);
    let from_b = b.history.len();
    let from_a = a
        .click(
            ca.container_id,
            ca.state_id,
            9,
            0,
            HashedStack::Empty,
            hash(emerald.item, 3),
        )
        .await;
    let picked = a.content(from_a, ca.container_id).await;
    assert_eq!(picked.state_id, (ca.state_id + 1) & 0x7fff);
    assert_eq!(picked.items[9], WireStack::Empty);
    assert_eq!(picked.carried_item, wire_emerald);
    let b_state = (cb.state_id + 1) & 0x7fff;
    viewer_slot(
        &mut b,
        from_b,
        cb.container_id,
        b_state,
        9,
        &WireStack::Empty,
    )
    .await;
    // Actual take-and-return proves continued mutation of the surviving
    // owner and publication to its second live viewer, not just opening UI.
    let from_b = b.history.len();
    let from_a = a
        .click(
            ca.container_id,
            picked.state_id,
            9,
            0,
            hash(emerald.item, 3),
            HashedStack::Empty,
        )
        .await;
    let returned = a.content(from_a, ca.container_id).await;
    assert_eq!(returned.state_id, (picked.state_id + 1) & 0x7fff);
    assert_eq!(returned.items[9], wire_emerald);
    menu_totals(&returned, 27, &survivor, &players[0]);
    viewer_slot(
        &mut b,
        from_b,
        cb.container_id,
        (b_state + 1) & 0x7fff,
        9,
        &wire_emerald,
    )
    .await;
    a.close(ca.container_id).await;
    b.close(cb.container_id).await;

    for (target, start, sequence, menu, size, contents, block_item) in [
        (
            FURNACE,
            4,
            5,
            "minecraft:furnace",
            3,
            furnace,
            "minecraft:furnace",
        ),
        (
            HOPPER,
            6,
            6,
            "minecraft:hopper",
            5,
            hopper,
            "minecraft:hopper",
        ),
    ] {
        let opened = b.open(target, sequence, menu, size).await;
        menu_totals(&opened, size, &contents, &players[1]);
        let from = b.history.len();
        mine(&mut a, target, start).await;
        await_state(&mut b, from, target, BlockStateId::AIR).await;
        viewer_closed(&mut b, from, opened.container_id).await;
        drops.extend(contents);
        drops.push(stack(block_item, 1));
        wait_drops(&mut a, &expected_totals(&drops)).await;
        wait_drops(&mut b, &expected_totals(&drops)).await;
    }
    let ca = a.open(OTHER_HALF, 8, "minecraft:generic_9x3", 27).await;
    let (remaining, inv_a) = menu_totals(&ca, 27, &survivor, &players[0]);
    let cb = b.open(OTHER_HALF, 7, "minecraft:generic_9x3", 27).await;
    let (_, inv_b) = menu_totals(&cb, 27, &survivor, &players[1]);
    let ground = wait_drops(&mut b, &expected_totals(&drops)).await;
    assert_eq!(wait_drops(&mut a, &expected_totals(&drops)).await, ground);
    assert_eq!(inventory_totals(&a), inv_a);
    assert_eq!(inventory_totals(&b), inv_b);
    let mut expected_after = expected_before;
    expected_after.extend([
        stack("minecraft:chest", 1),
        stack("minecraft:furnace", 1),
        stack("minecraft:hopper", 1),
    ]);
    assert_eq!(
        combined([remaining, inv_a, inv_b, ground]),
        expected_totals(&expected_after)
    );
    a.close(ca.container_id).await;
    b.close(cb.container_id).await;
    live.stop(true).await;
    drop(a);
    drop(b);
    arw_only(&root.0);

    let expected_durable = durable_totals(&expected_after);
    let saved = durable_records(&root.0, &players, &drops);
    assert_eq!(
        saved,
        durable_totals(
            &[
                player_stacks(&players[0]),
                player_stacks(&players[1]),
                drops.clone()
            ]
            .concat()
        )
    );
    // Truly independent reboot/login: exact AIR and only surviving BE in
    // the actual initial chunk, current ground metadata and actual menus.
    let mut remaining_entry = entries[1].clone();
    remaining_entry.1 = single;
    let remaining_entries = [remaining_entry];
    let (live2, addr2) = Live::start(&root.0).await;
    let mut a = Peer::join(addr2, A, &remaining_entries, &BROKEN, A_POS).await;
    let mut b = Peer::join(addr2, B, &remaining_entries, &BROKEN, B_POS).await;
    a.content(0, 0).await;
    b.content(0, 0).await;
    let ca = a.open(OTHER_HALF, 1, "minecraft:generic_9x3", 27).await;
    let cb = b.open(OTHER_HALF, 1, "minecraft:generic_9x3", 27).await;
    let (remaining, inv_a) = menu_totals(&ca, 27, &survivor, &players[0]);
    let (_, inv_b) = menu_totals(&cb, 27, &survivor, &players[1]);
    let ground = wait_drops(&mut b, &expected_totals(&drops)).await;
    assert_eq!(wait_drops(&mut a, &expected_totals(&drops)).await, ground);
    assert_eq!(inventory_totals(&a), inv_a);
    assert_eq!(inventory_totals(&b), inv_b);
    assert_eq!(
        combined([remaining, inv_a, inv_b, ground]),
        expected_totals(&expected_after)
    );
    a.close(ca.container_id).await;
    b.close(cb.container_id).await;
    live2.stop(false).await;
    drop(a);
    drop(b);
    arw_only(&root.0);
    let restored = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(restored.persistence_arw_only());
    for pos in BROKEN {
        assert_eq!(restored.world_block_state(pos), Some(BlockStateId::AIR));
        assert!(restored.world_block_entity(pos).is_none());
    }
    assert_eq!(restored.world_block_state(OTHER_HALF), Some(single));
    let other = restored.world_block_entity(OTHER_HALF).unwrap();
    assert_eq!(other.r#gen, remaining_entries[0].2.generation);
    let slots = other
        .container()
        .unwrap()
        .iter()
        .map(|(i, s)| (i, s.clone()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        slots,
        remaining_entries[0].2.container.as_ref().unwrap().slots
    );
    let real_remaining = slots.into_values().collect::<Vec<_>>();
    stop_report(restored.shutdown().await.unwrap(), false);
    let after_restart = durable_records(&root.0, &players, &drops);
    assert_eq!(
        combined([after_restart, durable_totals(&real_remaining)]),
        expected_durable
    );
    arw_only(&root.0);
}
