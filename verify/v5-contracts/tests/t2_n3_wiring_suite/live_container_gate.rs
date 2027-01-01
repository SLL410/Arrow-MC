//! Independent D-035 live container gates. No standalone feature invocation
//! substitutes for the real tick, packet, receipt and durable owner path.
use super::common::{shared_official_arc, shared_official_data};
use arrow_engine::{
    config::{EngineConfig, WorldStorageFormat},
    engine::{ArrowEngine, EngineStopReport},
    official::OfficialData,
    persist::{
        ArwChunkDeltaRecord, CoupledSaveOp, PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent,
        PersistHandle, PersistKey, PersistRecord, PersistedBlockEntity, PersistedContainer,
        WorldStorageKey, region_store::ArwV2RegionStore,
    },
    state::world::{BlockEntityData, WorldState},
};
use arrow_game::{
    item::ItemStack,
    types::{BlockEntityGen, BlockPos, BlockStateId, ChunkPos, ItemId, ItemRead, SaveGen},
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
            ChangedSlot, ClickType, ContainerClickC2S, ContainerCloseC2S, ContainerCloseS2C,
            ContainerSetContent, ContainerSetSlot, HashedStack, ItemStack as WireStack, OpenScreen,
        },
        play::{BlockFace, InteractionHand, PlayerPositionFlags, UseItemOn},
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
const CHILD_WORLD: &str = "ARROW_N3_CONTAINER_GATE_CHILD_WORLD";
const CASE: &str = "live_container_gate::t2_live_container_menu_cursor_and_viewer_conservation";
const CHEST: BlockPos = BlockPos::new(2, 65, 2);
const FURNACE: BlockPos = BlockPos::new(4, 65, 2);
const HOPPER: BlockPos = BlockPos::new(6, 65, 2);
const TARGET: BlockPos = BlockPos::new(7, 65, 2);
const ABOVE: BlockPos = BlockPos::new(6, 66, 2);
const C: ChunkPos = ChunkPos::new(0, 0);
const A: &str = "ContainerActor";
const B: &str = "ContainerViewer";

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
fn seed(root: &Path, entries: &[Entry], clear: &[BlockPos]) {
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
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::SaveCoupled {
            tx_id: 1,
            ops: vec![CoupledSaveOp::ArwChunk {
                world: world_key(),
                record,
            }],
        })
        .unwrap();
    let drained = clean_persist(&mut handle);
    let expected = vec![(
        PersistKey::Chunk {
            world: world_key(),
            chunk: C,
        },
        SaveGen(1),
    )];
    assert!(
        matches!(drained.events.as_slice(), [PersistEvent::CoupledSaved { tx_id: 1, generations }] if *generations == expected)
    );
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
    async fn join(addr: SocketAddr, name: &str, entries: &[Entry]) -> Self {
        let mut p = Self {
            client: TestClient::connect_and_login(addr, name).await.unwrap(),
            history: Vec::new(),
            bytes: 0,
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
            assert!(
                PlayerPositionFlags::from_bits(r.read_i32().unwrap())
                    .unwrap()
                    .is_empty()
                    && r.is_empty()
            );
            Some(())
        })
        .await;
        p.wait(0, |raw| chunk_rows(raw, entries)).await;
        p.client.send_player_loaded().await.unwrap();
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
fn chunk_rows(raw: &RawPacket, entries: &[Entry]) -> Option<()> {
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
        for (pos, expected, _) in entries.iter().filter(|(p, _, _)| {
            usize::try_from((p.y - DEFAULT_MIN_Y).div_euclid(16)).unwrap() == sec
        }) {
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
fn plain_count(s: &WireStack, item: ItemId) -> i32 {
    match s {
        WireStack::Empty => 0,
        WireStack::Present { count, .. } => {
            assert_eq!(*s, wire(item, *count));
            *count
        }
    }
}
fn total(c: &ContainerSetContent, item: ItemId) -> i32 {
    c.items
        .iter()
        .chain(std::iter::once(&c.carried_item))
        .map(|s| plain_count(s, item))
        .sum()
}
fn no_cursor_leak(p: &Peer, from: usize) {
    for raw in &p.history[from..] {
        if raw.id == SetCursorItemS2C::PACKET_ID {
            let c = SetCursorItemS2C::decode(&mut PacketReader::new(&raw.payload)).unwrap();
            assert_eq!(c.contents.summary(), StackSummary::Empty);
        }
    }
}
async fn viewer_empty(p: &mut Peer, from: usize, b: &ContainerSetContent, stone: ItemId) {
    p.wait(from, |raw| {
        if let Some(c) = decode(
            raw,
            ContainerSetContent::PACKET_ID,
            ContainerSetContent::decode_body,
        )
        .filter(|c| c.container_id == b.container_id)
        {
            assert_eq!(c.state_id, (b.state_id + 1) & 0x7fff);
            assert_eq!(c.items.len(), 63);
            assert_eq!(total(&c, stone), 0);
            return Some(());
        }
        if let Some(s) = decode(
            raw,
            ContainerSetSlot::PACKET_ID,
            ContainerSetSlot::decode_body,
        )
        .filter(|s| s.container_id == b.container_id && s.slot == 0)
        {
            assert_eq!(s.state_id, (b.state_id + 1) & 0x7fff);
            assert_eq!(s.item, WireStack::Empty);
            return Some(());
        }
        None
    })
    .await;
    p.observe().await;
    no_cursor_leak(p, from);
}
#[tokio::test]
async fn t2_live_container_menu_cursor_and_viewer_conservation() {
    if let Some(root) = std::env::var_os(CHILD_WORLD) {
        let root = PathBuf::from(root);
        assert!(root.is_absolute() && root.is_dir());
        let engine = ArrowEngine::boot(config(&root)).await.unwrap();
        assert!(engine.persistence_arw_only());
        engine.run_until_signal().await.unwrap();
        return;
    }
    let o = shared_official_data();
    let stone = o.item_by_name("minecraft:stone").unwrap();
    let root = Scratch::new();
    let entries = vec![
        entry(
            CHEST,
            "minecraft:chest[facing=north,type=single]",
            41,
            27,
            BTreeMap::from([(0, ItemStack::new(stone, 7))]),
            TypedNbtCompound::new(),
        ),
        entry(
            FURNACE,
            "minecraft:furnace[lit=false]",
            42,
            3,
            BTreeMap::new(),
            TypedNbtCompound::new(),
        ),
        entry(
            HOPPER,
            "minecraft:hopper[facing=east,enabled=false]",
            43,
            5,
            BTreeMap::new(),
            TypedNbtCompound::new(),
        ),
    ];
    seed(&root.0, &entries, &[CHEST.offset(0, 1, 0).unwrap()]);
    let (live, addr) = Live::start(&root.0).await;
    let mut a = Peer::join(addr, A, &entries).await;
    let mut b = Peer::join(addr, B, &entries).await;
    let first = b.open(FURNACE, 1, "minecraft:furnace", 3).await;
    assert_eq!(total(&first, stone), 0);
    b.close(first.container_id).await;
    let hopper = b.open(HOPPER, 2, "minecraft:hopper", 5).await;
    assert_eq!(total(&hopper, stone), 0);
    b.close(hopper.container_id).await;
    let initial = a.open(CHEST, 1, "minecraft:generic_9x3", 27).await;
    let viewer = b.open(CHEST, 3, "minecraft:generic_9x3", 27).await;
    assert_ne!(initial.container_id, viewer.container_id);
    for c in [&initial, &viewer] {
        assert_eq!(c.items[0], wire(stone, 7));
        assert_eq!(c.carried_item, WireStack::Empty);
        assert_eq!(total(c, stone), 7);
    }
    let w = initial.container_id;
    let bfrom = b.history.len();
    // R524: forged valid predictions do not create items; the real pickup is still applied.
    let from = a
        .click(w, initial.state_id, 0, 0, hash(stone, 8), hash(stone, 99))
        .await;
    let picked = a.content(from, w).await;
    assert_eq!(picked.state_id, (initial.state_id + 1) & 0x7fff);
    assert_eq!(picked.items[0], WireStack::Empty);
    assert_eq!(picked.carried_item, wire(stone, 7));
    assert_eq!(total(&picked, stone), 7);
    viewer_empty(&mut b, bfrom, &viewer, stone).await;
    for (window, state) in [
        (w, initial.state_id),
        (viewer.container_id, picked.state_id),
    ] {
        let from = a
            .click(window, state, 27, 0, hash(stone, 99), HashedStack::Empty)
            .await;
        assert_eq!(
            a.content(from, w).await,
            picked,
            "stale/wrong window must resync unchanged"
        );
    }
    let from = a
        .click(
            w,
            picked.state_id,
            27,
            0,
            hash(stone, 7),
            HashedStack::Empty,
        )
        .await;
    let placed = a.content(from, w).await;
    assert_eq!(placed.items[27], wire(stone, 7));
    assert_eq!(placed.carried_item, WireStack::Empty);
    assert_eq!(total(&placed, stone), 7);
    b.close(viewer.container_id).await;
    let closed = b.history.len();
    let from = a
        .click(
            w,
            placed.state_id,
            27,
            0,
            HashedStack::Empty,
            hash(stone, 7),
        )
        .await;
    let carry = a.content(from, w).await;
    assert_eq!(carry.carried_item, wire(stone, 7));
    assert_eq!(total(&carry, stone), 7);
    let from = a
        .click(w, carry.state_id, 0, 0, hash(stone, 7), HashedStack::Empty)
        .await;
    let chest = a.content(from, w).await;
    assert_eq!(chest.items[0], wire(stone, 7));
    assert_eq!(total(&chest, stone), 7);
    b.observe().await;
    for p in &b.history[closed..] {
        assert!(
            !decode(
                p,
                ContainerSetContent::PACKET_ID,
                ContainerSetContent::decode_body
            )
            .is_some_and(|c| c.container_id == viewer.container_id)
        );
        assert!(
            !decode(
                p,
                ContainerSetSlot::PACKET_ID,
                ContainerSetSlot::decode_body
            )
            .is_some_and(|c| c.container_id == viewer.container_id)
        );
    }
    no_cursor_leak(&b, closed);
    let from = a
        .click(w, chest.state_id, 0, 0, HashedStack::Empty, hash(stone, 7))
        .await;
    let carry = a.content(from, w).await;
    assert_eq!(carry.carried_item, wire(stone, 7));
    assert_eq!(total(&carry, stone), 7);
    a.close(w).await;
    let reopened = a.open(CHEST, 2, "minecraft:generic_9x3", 27).await;
    assert_eq!(reopened.carried_item, WireStack::Empty);
    assert!(reopened.items[..27].iter().all(|s| *s == WireStack::Empty));
    assert_eq!(total(&reopened, stone), 7);
    let slot = reopened
        .items
        .iter()
        .position(|s| *s == wire(stone, 7))
        .unwrap();
    assert!(slot >= 27);
    let w = reopened.container_id;
    let from = a
        .click(
            w,
            reopened.state_id,
            i16::try_from(slot).unwrap(),
            0,
            HashedStack::Empty,
            hash(stone, 7),
        )
        .await;
    let carry = a.content(from, w).await;
    assert_eq!(carry.carried_item, wire(stone, 7));
    assert_eq!(total(&carry, stone), 7);
    let from = a
        .click(w, carry.state_id, 0, 1, hash(stone, 1), hash(stone, 6))
        .await;
    let split = a.content(from, w).await;
    assert_eq!(split.items[0], wire(stone, 1));
    assert_eq!(split.carried_item, wire(stone, 6));
    assert_eq!(total(&split, stone), 7);
    drop(a);
    live.stop().await;
    drop(b);
    arw_only(&root.0);
    let mut handle = persist(&root.0);
    handle
        .try_submit(PersistCommand::Load(PersistKey::Player(
            offline_player_uuid(A),
        )))
        .unwrap();
    let saved = clean_persist(&mut handle);
    let [
        PersistEvent::Loaded {
            key,
            record: Some(PersistRecord::Player(player)),
        },
    ] = saved.events.as_slice()
    else {
        panic!("durable player record absent")
    };
    assert_eq!(*key, PersistKey::Player(offline_player_uuid(A)));
    assert!(player.save_gen.0 > 0);
    assert_eq!(player.slots.len(), 1);
    assert!(
        player
            .slots
            .values()
            .all(|s| *s == ItemStack::new(stone, 6))
    );
    let (reboot, addr) = Live::start(&root.0).await;
    let mut a = Peer::join(addr, A, &entries).await;
    let restored = a.open(CHEST, 1, "minecraft:generic_9x3", 27).await;
    assert_eq!(restored.items[0], wire(stone, 1));
    assert_eq!(restored.carried_item, WireStack::Empty);
    assert_eq!(total(&restored, stone), 7);
    assert_eq!(
        restored.items[27..]
            .iter()
            .map(|s| plain_count(s, stone))
            .sum::<i32>(),
        6
    );
    reboot.stop().await;
    drop(a);
    arw_only(&root.0);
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
fn amount(b: &BlockEntityData, item: ItemId) -> u16 {
    b.container()
        .unwrap()
        .iter()
        .map(|(_, s)| {
            assert_eq!(s.item, item);
            assert_eq!(*s, ItemStack::new(item, s.count));
            s.count
        })
        .sum()
}
#[tokio::test]
async fn t2_live_furnace_hopper_scheduled_commit_and_recovery() {
    let o = shared_official_data();
    let ore = o.item_by_name("minecraft:iron_ore").unwrap();
    let stone = o.item_by_name("minecraft:stone").unwrap();
    let recipe = o.smelting_recipe_for(ore).unwrap();
    assert_eq!(
        recipe.result,
        o.item_by_name("minecraft:iron_ingot").unwrap()
    );
    assert_eq!(recipe.result_count, 1);
    assert!(recipe.cooking_ticks > 0);
    let (fuel, burn) = ["minecraft:coal", "minecraft:oak_planks"]
        .into_iter()
        .filter_map(|name| {
            let id = o.item_by_name(name)?;
            let f = o.cooking_fuel(id)?;
            (f.speed_multiplier_normal == 1.0
                && f.crafting_remainder.is_none()
                && f.burn_ticks_normal >= recipe.cooking_ticks)
                .then_some((id, f.burn_ticks_normal))
        })
        .min_by_key(|(_, n)| *n)
        .unwrap();
    let mut nbt = TypedNbtCompound::new();
    nbt.insert("TransferCooldown", TypedNbtValue::Int(0));
    let entries = vec![
        entry(
            FURNACE,
            "minecraft:furnace[lit=false]",
            51,
            3,
            BTreeMap::from([(0, ItemStack::new(ore, 1)), (1, ItemStack::new(fuel, 1))]),
            TypedNbtCompound::new(),
        ),
        entry(
            HOPPER,
            "minecraft:hopper[facing=east,enabled=true]",
            52,
            5,
            BTreeMap::from([(0, ItemStack::new(stone, 1))]),
            nbt,
        ),
        entry(
            TARGET,
            "minecraft:chest[facing=north,type=single]",
            53,
            27,
            BTreeMap::new(),
            TypedNbtCompound::new(),
        ),
        entry(
            ABOVE,
            "minecraft:chest[facing=north,type=single]",
            54,
            27,
            BTreeMap::from([(0, ItemStack::new(stone, 2))]),
            TypedNbtCompound::new(),
        ),
    ];
    let root = Scratch::new();
    seed(&root.0, &entries, &[]);
    let mut engine = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(engine.persistence_arw_only());
    let initial = engine.world_block_state(FURNACE).unwrap();
    assert_eq!(initial, entries[0].1);
    assert_eq!(engine.world_be_gen_high_water(), 54);
    let mut props = o.block_state_properties(initial).unwrap().clone();
    props.insert("lit".into(), "true".into());
    let lit = o
        .block_state_by_properties(o.block_id(initial).unwrap(), &props)
        .unwrap();
    for tick in 1..=burn + 1 {
        let report = engine.step_one_tick().unwrap();
        assert_eq!(report.tick_index, u64::from(tick));
        let f = be(&engine, FURNACE, 51);
        assert_eq!(
            engine.world_block_state(FURNACE),
            Some(if tick <= burn { lit } else { initial })
        );
        assert_eq!(
            f.nbt.get("lit_time_remaining"),
            Some(&TypedNbtValue::Int(
                i32::try_from((burn + 1).saturating_sub(tick)).unwrap()
            ))
        );
        assert_eq!(nbt_int(f, "lit_total_time"), i32::try_from(burn).unwrap());
        assert_eq!(
            nbt_int(f, "cooking_total_time"),
            i32::try_from(recipe.cooking_ticks).unwrap()
        );
        assert_eq!(
            nbt_int(f, "cooking_time_spent"),
            if tick < recipe.cooking_ticks {
                i32::try_from(tick).unwrap()
            } else {
                0
            }
        );
        let expected = if tick < recipe.cooking_ticks {
            BTreeMap::from([(0, ItemStack::new(ore, 1))])
        } else {
            BTreeMap::from([(2, ItemStack::new(recipe.result, recipe.result_count))])
        };
        assert_eq!(slots(f), expected);
        if tick >= recipe.cooking_ticks {
            let Some(TypedNbtValue::Compound(recipes)) = f.nbt.get("RecipesUsed") else {
                panic!("actual recipe use missing")
            };
            assert_eq!(recipes.get(&recipe.recipe_id), Some(&TypedNbtValue::Int(1)));
            assert_eq!(recipes.iter().count(), 1);
        } else {
            assert!(f.nbt.get("RecipesUsed").is_none());
        }
        let h = be(&engine, HOPPER, 52);
        let t = be(&engine, TARGET, 53);
        let s = be(&engine, ABOVE, 54);
        let actual = (amount(h, stone), amount(t, stone), amount(s, stone));
        let expected = match tick {
            1..=8 => (0, 1, 2),
            9..=16 => (1, 1, 1),
            17..=24 => (0, 2, 1),
            25..=32 => (1, 2, 0),
            _ => (0, 3, 0),
        };
        assert_eq!(actual, expected);
        assert_eq!(actual.0 + actual.1 + actual.2, 3);
        let cooldown = if tick < 41 {
            8 - i32::try_from((tick - 1) % 8).unwrap()
        } else {
            0
        };
        assert_eq!(
            h.nbt.get("TransferCooldown"),
            Some(&TypedNbtValue::Int(cooldown))
        );
        tokio::task::yield_now().await;
    }
    let before = [(FURNACE, 51), (HOPPER, 52), (TARGET, 53), (ABOVE, 54)].map(|(p, g)| {
        (
            p,
            be(&engine, p, g).clone(),
            engine.world_block_state(p).unwrap(),
        )
    });
    let high = engine.world_be_gen_high_water();
    stop_report(engine.shutdown().await.unwrap(), true);
    arw_only(&root.0);
    let reboot = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    assert_eq!(reboot.world_be_gen_high_water(), high);
    for (p, old, state) in before {
        assert_eq!(reboot.world_block_state(p), Some(state));
        assert_eq!(reboot.world_block_entity(p), Some(&old));
    }
    stop_report(reboot.shutdown().await.unwrap(), false);
    arw_only(&root.0);
}

#[tokio::test]
async fn t2_live_lit_furnace_login_while_timer_runs() {
    let o = shared_official_data();
    let fuel = o.item_by_name("minecraft:coal_block").unwrap();
    let fuel_rule = o.cooking_fuel(fuel).unwrap();
    assert_eq!(fuel_rule.speed_multiplier_normal, 1.0);
    let burn = i32::try_from(fuel_rule.burn_ticks_normal).unwrap();
    assert!(burn > 1);

    // A previously ignited furnace whose input/fuel was removed is valid.
    // Empty slots and no clicks forbid re-ignition during this witness.
    let mut tags = TypedNbtCompound::new();
    tags.insert("lit_time_remaining", TypedNbtValue::Int(burn));
    tags.insert("lit_total_time", TypedNbtValue::Int(burn));
    tags.insert("cooking_time_spent", TypedNbtValue::Int(0));
    tags.insert("cooking_total_time", TypedNbtValue::Int(0));
    let entries = vec![entry(
        FURNACE,
        "minecraft:furnace[lit=true]",
        61,
        3,
        BTreeMap::new(),
        tags,
    )];
    let lit = entries[0].1;
    assert_eq!(
        o.block_state_properties(lit)
            .unwrap()
            .get("lit")
            .map(String::as_str),
        Some("true")
    );

    // Choose an actual adjacent loaded courtyard chunk from the same
    // canonical baseline used by seed(), not an invented cache entry.
    let baseline = courtyard_baseline(o);
    let neighbor = baseline
        .values()
        .flat_map(|region| region.chunks.iter())
        .map(|chunk| ChunkPos::new(chunk.cx, chunk.cz))
        .filter(|pos| *pos != C && pos.x.abs_diff(C.x) <= 1 && pos.z.abs_diff(C.z) <= 1)
        .min()
        .expect("actual loaded 3x3 courtyard neighbor");
    drop(baseline);

    let root = Scratch::new();
    seed(&root.0, &entries, &[]);
    arw_only(&root.0);
    let (live, addr) = Live::start(&root.0).await;

    // Peer::join waits for real TCP PLAYER_POSITION and uses chunk_rows
    // to validate lit block state, official BE type, empty public NBT and
    // full initial lighting before sending PlayerLoaded.
    let mut a = tokio::time::timeout(WAIT, Peer::join(addr, "FurnaceLoginA", &entries))
        .await
        .expect("first actual login stalled while furnace was burning");
    let neighbor_payload = |raw: &RawPacket| {
        if raw.id != play::clientbound::LEVEL_CHUNK_WITH_LIGHT {
            return None;
        }
        let mut r = PacketReader::new(&raw.payload);
        if read_combined_chunk_coords(&mut r).unwrap() == (neighbor.x, neighbor.z) {
            Some(raw.payload.clone())
        } else {
            None
        }
    };
    let initial_neighbor = a.wait(0, &neighbor_payload).await;
    let open = a.open(FURNACE, 1, "minecraft:furnace", 3).await;
    assert!(open.items[..3].iter().all(|s| s == &WireStack::Empty));
    assert_eq!(open.carried_item, WireStack::Empty);
    a.close(open.container_id).await;

    // Second real connection sees the same lit furnace and unchanged
    // neighboring wire image in the same real burning interval.
    let mut b = tokio::time::timeout(WAIT, Peer::join(addr, "FurnaceLoginB", &entries))
        .await
        .expect("second actual login stalled while furnace was burning");
    let next_neighbor = b.wait(0, &neighbor_payload).await;
    assert_eq!(
        next_neighbor, initial_neighbor,
        "unchanged adjacent chunk payload differs between real logins"
    );
    let open = b.open(FURNACE, 1, "minecraft:furnace", 3).await;
    assert!(open.items[..3].iter().all(|s| s == &WireStack::Empty));
    assert_eq!(open.carried_item, WireStack::Empty);
    b.close(open.container_id).await;
    drop(a);
    drop(b);

    // Real graceful child stop drains persistence. A subsequent real ARW
    // boot must witness a positive, decreased timer with no remaining fuel.
    // Since no client supplied fuel, the positive postimage proves it did
    // not extinguish/reignite between seed, both logins and shutdown.
    live.stop().await;
    arw_only(&root.0);
    let reboot = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    assert_eq!(reboot.world_block_state(FURNACE), Some(lit));
    let furnace = be(&reboot, FURNACE, 61);
    let remaining = nbt_int(furnace, "lit_time_remaining");
    assert!(
        (1..burn).contains(&remaining),
        "actual durable burn timer must progress but remain positive: {remaining}/{burn}"
    );
    assert_eq!(nbt_int(furnace, "lit_total_time"), burn);
    assert_eq!(nbt_int(furnace, "cooking_time_spent"), 0);
    assert!(slots(furnace).is_empty());
    stop_report(reboot.shutdown().await.unwrap(), false);
    arw_only(&root.0);
}
