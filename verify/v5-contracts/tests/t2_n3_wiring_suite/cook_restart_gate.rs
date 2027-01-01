//! Independent D-035 ARW cooking interruption, legacy burning and filled
//! container break/restart witnesses. No implementation-specific mutation.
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
    state::world::{BlockEntityData, WorldState},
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
            ContainerCloseC2S, ContainerCloseS2C, ContainerSetContent, ContainerSetSlot,
            DataComponent, DataComponentPatch, ItemStack as WireStack, OpenScreen,
            SetCarriedItemC2S,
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
    nbt::{TypedNbtCompound, TypedNbtValue},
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
const CHILD_WORLD: &str = "ARROW_N3_COOK_RESTART_BREAK_CHILD";
const CASE: &str = "cook_restart_gate::t2_live_filled_fast_furnaces_and_barrel_break_restart";
const C: ChunkPos = ChunkPos::new(0, 0);
const COOK: BlockPos = BlockPos::new(2, 65, 2);
const COOK_GEN: u64 = 81;
const BLAST: BlockPos = BlockPos::new(2, 65, 2);
const SMOKER: BlockPos = BlockPos::new(2, 65, 4);
const BARREL: BlockPos = BlockPos::new(3, 65, 4);
const BROKEN: [BlockPos; 3] = [BLAST, SMOKER, BARREL];
const A: &str = "CookBreakActor";
const B: &str = "CookBreakViewer";
const A_POS: Vec3d = Vec3d::new(0.5, 65.0, 3.5);
const B_POS: Vec3d = Vec3d::new(1.0, 65.0, 3.0);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-cook-restart-{}", Uuid::new_v4()));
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

fn nbt_int(be: &BlockEntityData, key: &str) -> i32 {
    match be.nbt.get(key) {
        Some(TypedNbtValue::Int(n)) => *n,
        None => 0,
        v => panic!("invalid {key}: {v:?}"),
    }
}
fn be(engine: &ArrowEngine, pos: BlockPos, generation: u64) -> &BlockEntityData {
    let b = engine.world_block_entity(pos).unwrap();
    assert_eq!(b.r#gen, BlockEntityGen(generation));
    b
}
fn slots(b: &BlockEntityData) -> BTreeMap<usize, ItemStack> {
    b.container()
        .unwrap()
        .iter()
        .map(|(i, s)| (i, s.clone()))
        .collect()
}
#[derive(Clone, Copy)]
struct CookSpec {
    block: &'static str,
    input: &'static str,
    result: &'static str,
    fast: bool,
}

const NORMAL_COOK: CookSpec = CookSpec {
    block: "minecraft:furnace",
    input: "minecraft:iron_ore",
    result: "minecraft:iron_ingot",
    fast: false,
};
const BLAST_COOK: CookSpec = CookSpec {
    block: "minecraft:blast_furnace",
    input: "minecraft:iron_ore",
    result: "minecraft:iron_ingot",
    fast: true,
};
const SMOKER_COOK: CookSpec = CookSpec {
    block: "minecraft:smoker",
    input: "minecraft:potato",
    result: "minecraft:baked_potato",
    fast: true,
};

struct CookItems {
    input: ItemId,
    result: ItemId,
    fuel: ItemId,
    duration: u32,
    burn: u32,
}

fn cooking_facts(spec: CookSpec) -> CookItems {
    let o = shared_official_data();
    let input = o.item_by_name(spec.input).unwrap();
    let result = o.item_by_name(spec.result).unwrap();
    let fuel = o.item_by_name("minecraft:coal").unwrap();
    // Pinned 26.3 recipes iron_ingot_from_smelting_iron_ore,
    // iron_ingot_from_blasting_iron_ore and baked_potato_from_smoking:
    // nominal cookingtime=200, result count=1. Coal's context provider
    // speed_default=1/2 and time_coal=1600/800 for normal/fast blocks.
    let recipe = o.smelting_recipe_for(input).unwrap();
    assert_eq!(
        (recipe.cooking_ticks, recipe.result, recipe.result_count),
        (200, result, 1)
    );
    let coal = o.cooking_fuel(fuel).unwrap();
    assert_eq!((coal.burn_ticks_normal, coal.burn_ticks_fast), (1600, 800));
    assert_eq!(
        (coal.speed_multiplier_normal, coal.speed_multiplier_fast),
        (1.0, 2.0)
    );
    assert!(coal.crafting_remainder.is_none());
    let (duration, burn) = if spec.fast { (100, 800) } else { (200, 1600) };
    CookItems {
        input,
        result,
        fuel,
        duration,
        burn,
    }
}

fn machine_state(spec: CookSpec, lit: bool) -> BlockStateId {
    shared_official_data()
        .block_state_by_name(&format!("{}[lit={lit}]", spec.block))
        .unwrap()
}

fn input_items(items: &CookItems) -> BTreeMap<usize, ItemStack> {
    BTreeMap::from([(0, ItemStack::new(items.input, 1))])
}

fn output_items(items: &CookItems) -> BTreeMap<usize, ItemStack> {
    BTreeMap::from([(2, ItemStack::new(items.result, 1))])
}

fn machine_entry(
    spec: CookSpec,
    lit: bool,
    slots: BTreeMap<usize, ItemStack>,
    nbt: TypedNbtCompound,
) -> Entry {
    entry(
        COOK,
        &format!("{}[lit={lit}]", spec.block),
        COOK_GEN,
        3,
        slots,
        nbt,
    )
}

async fn boot_machine(root: &Path) -> ArrowEngine {
    let engine = ArrowEngine::boot(config(root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    engine
}

fn assert_machine(
    engine: &ArrowEngine,
    spec: CookSpec,
    lit: bool,
    items: &BTreeMap<usize, ItemStack>,
) {
    assert_eq!(
        engine.world_block_state(COOK),
        Some(machine_state(spec, lit))
    );
    assert_eq!(&slots(be(engine, COOK, COOK_GEN)), items);
}

async fn assert_restart_postimage(
    root: &Path,
    spec: CookSpec,
    items: &CookItems,
    expected: &BlockEntityData,
    state: BlockStateId,
) {
    let final_boot = boot_machine(root).await;
    assert_eq!(final_boot.world_block_state(COOK), Some(state));
    assert_eq!(final_boot.world_block_entity(COOK), Some(expected));
    assert_machine(&final_boot, spec, true, &output_items(items));
    stop_report(final_boot.shutdown().await.unwrap(), false);
    arw_only(root);
}

async fn mid_cook(spec: CookSpec) {
    let items = cooking_facts(spec);
    let root = Scratch::new();
    let mut initial = input_items(&items);
    assert!(initial.insert(1, ItemStack::new(items.fuel, 1)).is_none());
    let entries = [machine_entry(
        spec,
        false,
        initial.clone(),
        TypedNbtCompound::new(),
    )];
    seed(&root.0, &entries, &[], &[]);
    let mut engine = boot_machine(&root.0).await;
    assert_machine(&engine, spec, false, &initial);

    let cutoff = items.duration / 2;
    for tick in 1..=cutoff {
        let actual = engine.step_one_tick().unwrap();
        assert_eq!(actual.tick_index, u64::from(tick));
        assert_machine(&engine, spec, true, &input_items(&items));
        let owner = be(&engine, COOK, COOK_GEN);
        assert_eq!(
            nbt_int(owner, "cooking_time_spent"),
            i32::try_from(tick).unwrap()
        );
        assert_eq!(
            nbt_int(owner, "cooking_total_time"),
            i32::try_from(items.duration).unwrap()
        );
        assert_eq!(
            nbt_int(owner, "lit_time_remaining"),
            i32::try_from(items.burn + 1 - tick).unwrap()
        );
        assert_eq!(
            nbt_int(owner, "lit_total_time"),
            i32::try_from(items.burn).unwrap()
        );
        tokio::task::yield_now().await;
    }
    let before_stop = be(&engine, COOK, COOK_GEN).clone();
    let lit_state = engine.world_block_state(COOK).unwrap();
    stop_report(engine.shutdown().await.unwrap(), true);
    arw_only(&root.0);

    // Real durable boot, no additional simulated ticks or reconstructed NBT.
    let mut reopened = boot_machine(&root.0).await;
    assert_eq!(reopened.world_block_state(COOK), Some(lit_state));
    assert_eq!(reopened.world_block_entity(COOK), Some(&before_stop));
    let retained = be(&reopened, COOK, COOK_GEN);
    let remaining = u32::try_from(
        nbt_int(retained, "cooking_total_time") - nbt_int(retained, "cooking_time_spent"),
    )
    .unwrap();
    assert_eq!(remaining, items.duration - cutoff);
    for tick in 1..=remaining {
        let actual = reopened.step_one_tick().unwrap();
        assert_eq!(actual.tick_index, u64::from(tick));
        let expected = if tick < remaining {
            input_items(&items)
        } else {
            output_items(&items)
        };
        assert_machine(&reopened, spec, true, &expected);
        let owner = be(&reopened, COOK, COOK_GEN);
        let progress = if tick < remaining { cutoff + tick } else { 0 };
        assert_eq!(
            nbt_int(owner, "cooking_time_spent"),
            i32::try_from(progress).unwrap()
        );
        assert_eq!(
            nbt_int(owner, "lit_time_remaining"),
            i32::try_from(items.burn + 1 - cutoff - tick).unwrap()
        );
        tokio::task::yield_now().await;
    }
    // An already consumed input must not produce a second output.
    reopened.step_one_tick().unwrap();
    assert_machine(&reopened, spec, true, &output_items(&items));
    let finished = be(&reopened, COOK, COOK_GEN).clone();
    let finished_state = reopened.world_block_state(COOK).unwrap();
    stop_report(reopened.shutdown().await.unwrap(), true);
    arw_only(&root.0);
    assert_restart_postimage(&root.0, spec, &items, &finished, finished_state).await;
}

async fn old_burning(spec: CookSpec) {
    let items = cooking_facts(spec);
    let root = Scratch::new();
    let mut legacy = TypedNbtCompound::new();
    legacy.insert("lit_time_remaining", TypedNbtValue::Int(100));
    legacy.insert("lit_total_time", TypedNbtValue::Int(100));
    legacy.insert("cooking_time_spent", TypedNbtValue::Int(0));
    assert!(legacy.get("cooking_total_time").is_none() && legacy.get("speed_multiplier").is_none());
    // Old burning save: the fuel was already consumed. Vanilla 26.3
    // loadAdditional defaults missing cooking total to 0 and speed to 1.
    // serverTick's already-lit branch increments progress, compares the
    // saved total (0), completes once, and recomputes nominal total200.
    let entries = [machine_entry(spec, true, input_items(&items), legacy)];
    seed(&root.0, &entries, &[], &[]);
    let mut engine = boot_machine(&root.0).await;
    assert_machine(&engine, spec, true, &input_items(&items));
    assert_eq!(
        nbt_int(be(&engine, COOK, COOK_GEN), "lit_time_remaining"),
        100
    );
    assert_eq!(engine.step_one_tick().unwrap().tick_index, 1);
    let owner = be(&engine, COOK, COOK_GEN);
    assert_eq!(
        (
            nbt_int(owner, "lit_time_remaining"),
            nbt_int(owner, "cooking_total_time"),
            slots(owner)
        ),
        (99, 200, output_items(&items)),
        "legacy burning {} must finish first eligible tick; actual total={:?}, speed={:?}",
        spec.block,
        owner.nbt.get("cooking_total_time"),
        owner.nbt.get("speed_multiplier"),
    );
    assert_eq!(nbt_int(owner, "cooking_time_spent"), 0);
    assert_eq!(engine.step_one_tick().unwrap().tick_index, 2);
    assert_machine(&engine, spec, true, &output_items(&items));
    let finished = be(&engine, COOK, COOK_GEN).clone();
    assert_eq!(nbt_int(&finished, "lit_time_remaining"), 98);
    let state = engine.world_block_state(COOK).unwrap();
    stop_report(engine.shutdown().await.unwrap(), true);
    arw_only(&root.0);
    assert_restart_postimage(&root.0, spec, &items, &finished, state).await;
}

#[tokio::test]
async fn t2_arw_furnace_mid_cook_exact_remaining_ticks() {
    mid_cook(NORMAL_COOK).await;
}
#[tokio::test]
async fn t2_arw_blast_furnace_mid_cook_exact_remaining_ticks() {
    mid_cook(BLAST_COOK).await;
}
#[tokio::test]
async fn t2_arw_smoker_mid_cook_exact_remaining_ticks() {
    mid_cook(SMOKER_COOK).await;
}
#[tokio::test]
async fn t2_arw_furnace_legacy_burning_missing_total_and_speed() {
    old_burning(NORMAL_COOK).await;
}
#[tokio::test]
async fn t2_arw_blast_furnace_legacy_burning_missing_total_and_speed() {
    old_burning(BLAST_COOK).await;
}
#[tokio::test]
async fn t2_arw_smoker_legacy_burning_missing_total_and_speed() {
    old_burning(SMOKER_COOK).await;
}

fn stack(name: &str, count: u16) -> ItemStack {
    ItemStack::new(shared_official_data().item_by_name(name).unwrap(), count)
}

fn unbreakable_tool(name: &str) -> ItemStack {
    let mut tool = stack(name, 1);
    tool.components.unbreakable = ComponentPatchEntry::Add(true);
    tool
}

fn filled_entries() -> Vec<Entry> {
    let mut sword = stack("minecraft:diamond_sword", 1);
    sword.set_damage(7);
    // No valid fuel or active recipe: all original contents survive until
    // the real survival break, including its block's one native loot drop.
    vec![
        entry(
            BLAST,
            "minecraft:blast_furnace[lit=false]",
            91,
            3,
            BTreeMap::from([
                (0, stack("minecraft:diamond", 5)),
                (1, stack("minecraft:emerald", 2)),
                (2, stack("minecraft:iron_ingot", 6)),
            ]),
            TypedNbtCompound::new(),
        ),
        entry(
            SMOKER,
            "minecraft:smoker[lit=false]",
            92,
            3,
            BTreeMap::from([
                (0, stack("minecraft:gold_ingot", 3)),
                (1, stack("minecraft:stone", 4)),
                (2, stack("minecraft:iron_ingot", 7)),
            ]),
            TypedNbtCompound::new(),
        ),
        entry(
            BARREL,
            "minecraft:barrel[facing=north,open=false]",
            93,
            27,
            BTreeMap::from([
                (0, sword),
                (5, stack("minecraft:emerald", 11)),
                (26, stack("minecraft:lapis_lazuli", 9)),
            ]),
            TypedNbtCompound::new(),
        ),
    ]
}

fn break_players() -> [PlayerSaveRecord; 2] {
    let filler = stack("minecraft:cobblestone", 64);
    let mut actor = player_seed(
        A,
        A_POS,
        Some(unbreakable_tool("minecraft:iron_pickaxe")),
        filler.clone(),
    );
    assert!(
        actor
            .slots
            .insert(1, unbreakable_tool("minecraft:iron_axe"))
            .is_some()
    );
    [actor, player_seed(B, B_POS, None, filler)]
}

async fn select_axe(client: &mut TestClient) {
    let mut buf = BytesMut::new();
    SetCarriedItemC2S { slot: 1 }.encode_body(&mut buf).unwrap();
    client
        .send_packet(SetCarriedItemC2S::PACKET_ID, &buf)
        .await
        .unwrap();
}

fn assert_inventories(a: &Peer, b: &Peer, players: &[PlayerSaveRecord; 2]) {
    assert_eq!(
        inventory_totals(a),
        expected_totals(&player_stacks(&players[0]))
    );
    assert_eq!(
        inventory_totals(b),
        expected_totals(&player_stacks(&players[1]))
    );
}

fn expected_break_drops(entries: &[Entry]) -> Vec<ItemStack> {
    let mut drops = entries.iter().flat_map(entry_stacks).collect::<Vec<_>>();
    // Actual 26.3 loot_table/blocks/{blast_furnace,smoker,barrel}.json
    // each has one item of its own kind on a non-explosion survival break.
    drops.extend([
        stack("minecraft:blast_furnace", 1),
        stack("minecraft:smoker", 1),
        stack("minecraft:barrel", 1),
    ]);
    drops
}

async fn break_over_tcp(root: &Path, entries: &[Entry], players: &[PlayerSaveRecord; 2]) {
    let (live, addr) = Live::start(root).await;
    let mut a = Peer::join(addr, A, entries, &[], A_POS).await;
    let mut b = Peer::join(addr, B, entries, &[], B_POS).await;
    a.content(0, 0).await;
    b.content(0, 0).await;
    assert_inventories(&a, &b, players);
    assert_eq!(drop_totals(&a), Some(Totals::new()));
    assert_eq!(drop_totals(&b), Some(Totals::new()));

    let kinds = [
        ("minecraft:blast_furnace", 3, "minecraft:blast_furnace"),
        ("minecraft:smoker", 3, "minecraft:smoker"),
        ("minecraft:generic_9x3", 27, "minecraft:barrel"),
    ];
    let mut observed_expected = Vec::new();
    for (index, ((pos, _, _), (menu, capacity, loot))) in entries.iter().zip(kinds).enumerate() {
        let slot_stacks = entry_stacks(&entries[index]);
        let c = b
            .open(*pos, i32::try_from(index + 1).unwrap(), menu, capacity)
            .await;
        menu_totals(&c, capacity, &slot_stacks, &players[1]);
        b.close(c.container_id).await;
        if *pos == BARREL {
            // The pinned mineable/axe tag selects axe for barrel; the other
            // two use the already selected unbreakable iron pickaxe.
            select_axe(&mut a.client).await;
        }
        let before_b = b.history.len();
        mine(&mut a, *pos, 10 + 2 * i32::try_from(index).unwrap()).await;
        await_state(&mut b, before_b, *pos, BlockStateId::AIR).await;
        observed_expected.extend(slot_stacks);
        observed_expected.push(stack(loot, 1));
        let expected = expected_totals(&observed_expected);
        assert_eq!(wait_drops(&mut a, &expected).await, expected);
        assert_eq!(wait_drops(&mut b, &expected).await, expected);
        assert_inventories(&a, &b, players);
    }
    assert_eq!(
        durable_totals(&observed_expected),
        durable_totals(&expected_break_drops(entries))
    );
    live.stop(true).await;
    drop(a);
    drop(b);
    arw_only(root);
}

async fn assert_broken_restart(root: &Path, players: &[PlayerSaveRecord; 2], drops: &[ItemStack]) {
    let expected = expected_totals(drops);
    let saved = durable_records(root, players, drops);
    let all = [
        player_stacks(&players[0]),
        player_stacks(&players[1]),
        drops.to_vec(),
    ]
    .concat();
    assert_eq!(saved, durable_totals(&all));

    let (live, addr) = Live::start(root).await;
    let mut a = Peer::join(addr, A, &[], &BROKEN, A_POS).await;
    let mut b = Peer::join(addr, B, &[], &BROKEN, B_POS).await;
    a.content(0, 0).await;
    b.content(0, 0).await;
    assert_eq!(wait_drops(&mut a, &expected).await, expected);
    assert_eq!(wait_drops(&mut b, &expected).await, expected);
    assert_inventories(&a, &b, players);
    // Component-bearing block and storage drops exist exactly once across
    // both actual inventories and the ground owner, not summed per viewer.
    assert_eq!(
        combined([inventory_totals(&a), inventory_totals(&b), expected]),
        expected_totals(&all)
    );
    live.stop(false).await;
    drop(a);
    drop(b);
    arw_only(root);

    let restored = boot_machine(root).await;
    for pos in BROKEN {
        assert_eq!(restored.world_block_state(pos), Some(BlockStateId::AIR));
        assert!(restored.world_block_entity(pos).is_none());
    }
    stop_report(restored.shutdown().await.unwrap(), false);
    assert_eq!(durable_records(root, players, drops), saved);
    arw_only(root);
}

#[tokio::test]
async fn t2_live_filled_fast_furnaces_and_barrel_break_restart() {
    if let Some(root) = std::env::var_os(CHILD_WORLD) {
        let root = PathBuf::from(root);
        assert!(root.is_absolute() && root.is_dir());
        boot_machine(&root).await.run_until_signal().await.unwrap();
        return;
    }
    let root = Scratch::new();
    let entries = filled_entries();
    let players = break_players();
    let clear = BROKEN.map(|pos| pos.offset(0, 1, 0).unwrap());
    seed(&root.0, &entries, &clear, &players);
    arw_only(&root.0);
    let drops = expected_break_drops(&entries);
    break_over_tcp(&root.0, &entries, &players).await;
    assert_broken_restart(&root.0, &players, &drops).await;
}
