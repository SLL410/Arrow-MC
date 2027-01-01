//! VAN-CONTAINER-HOPPER_UI: independent real TCP storage/menu contracts.
//! A genuine ARW durable seed is required before joining. A base that cannot
//! persist a supported-menu BE must fail; no synthetic or in-memory fallback.
//! Dropper/dispenser activation and redstone are intentionally not in this gate.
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
            ContainerSetContent, HashedStack, ItemStack as WireStack, OpenScreen,
        },
        play::{BlockChangedAck, BlockFace, InteractionHand, PlayerPositionFlags, UseItemOn},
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
const CHILD_WORLD: &str = "ARROW_N3_SMALL_MENU_CHILD_WORLD";
const C: ChunkPos = ChunkPos::new(0, 0);
const A: &str = "SmallMenuActor";
const STORAGE: BlockPos = BlockPos::new(2, 65, 2);
const HOPPER_CASE: &str =
    "small_menu_gate::t2_live_hopper_menu_pickup_quick_move_stale_close_restart";
const DISPENSER_CASE: &str =
    "small_menu_gate::t2_live_dispenser_menu_pickup_quick_move_stale_close_restart";
const DROPPER_CASE: &str =
    "small_menu_gate::t2_live_dropper_menu_pickup_quick_move_stale_close_restart";

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-small-menu-{}", Uuid::new_v4()));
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
    let drained = handle
        .shutdown_and_drain(WAIT)
        .expect("actual ARW small-menu fixture save refused");
    assert_eq!(
        (
            drained.metrics.pending_commands,
            drained.metrics.pending_saves,
            drained.metrics.unresolved_failed_saves,
            drained.metrics.failed
        ),
        (0, 0, 0, 0)
    );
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
            eprintln!(
                "small-menu interrupted child: {}",
                fs::read_to_string(&self.log).unwrap_or_default()
            );
        }
    }
}
impl Live {
    async fn start(root: &Path, case: &str) -> (Self, SocketAddr) {
        let log = root
            .parent()
            .unwrap()
            .join(format!("{}.out", Uuid::new_v4()));
        let out = fs::File::create_new(&log).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", case, "--nocapture", "--test-threads=1"])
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
        println!("small-menu actual child output:\n{text}");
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
    async fn join(addr: SocketAddr, name: &str, entries: &[Entry]) -> Self {
        let mut p = Self {
            client: TestClient::connect_and_login(addr, name).await.unwrap(),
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
    async fn open(&mut self, pos: BlockPos, kind: &str, slots: usize) -> ContainerSetContent {
        let from = self.history.len();
        let sequence = self.next_sequence;
        self.next_sequence = sequence.checked_add(1).unwrap();
        let mut buf = BytesMut::new();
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
        self.wait(from, |raw| {
            decode(raw, BlockChangedAck::PACKET_ID, BlockChangedAck::decode)
                .filter(|ack| ack.sequence == sequence)
        })
        .await;
        // A known later positive packet on this same ordered connection,
        // without opening a second menu or relying on a negative timeout.
        let marker = format!("small-menu-screen-fence-{sequence}");
        let later = self.history.len();
        self.client.send_chat(&marker).await.unwrap();
        self.wait(later, |raw| {
            (raw.id == play::clientbound::SYSTEM_CHAT
                && raw
                    .payload
                    .windows(marker.len())
                    .any(|bytes| bytes == marker.as_bytes()))
            .then_some(())
        })
        .await;
        let screens = self.history[from..]
            .iter()
            .filter_map(|raw| decode(raw, OpenScreen::PACKET_ID, OpenScreen::decode_body))
            .collect::<Vec<_>>();
        assert_eq!(
            screens.len(),
            1,
            "expected {kind} menu for {pos:?}: actual action ACK and later chat fence observed, but screen missing or duplicated"
        );
        let screen = &screens[0];
        assert!((1..=100).contains(&screen.container_id));
        assert_eq!(
            screen.menu_type,
            menu::by_name(kind).unwrap(),
            "wrong actual menu for {pos:?}"
        );
        let content = self.history[from..]
            .iter()
            .filter_map(|raw| {
                decode(
                    raw,
                    ContainerSetContent::PACKET_ID,
                    ContainerSetContent::decode_body,
                )
            })
            .find(|content| content.container_id == screen.container_id)
            .expect("actual screen content before later positive fence");
        assert_eq!(content.items.len(), slots + 36);
        content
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
        menu: &ContainerSetContent,
        slot: i16,
        click_type: ClickType,
        changed: Vec<(i16, HashedStack)>,
        carried: HashedStack,
    ) -> ContainerSetContent {
        let from = self.history.len();
        let mut body = BytesMut::new();
        ContainerClickC2S {
            container_id: menu.container_id,
            state_id: menu.state_id,
            slot,
            button: 0,
            click_type,
            changed_slots: changed
                .into_iter()
                .map(|(slot, stack)| ChangedSlot { slot, stack })
                .collect(),
            carried_item: carried,
        }
        .encode_body(&mut body)
        .unwrap();
        self.client
            .send_packet(ContainerClickC2S::PACKET_ID, &body)
            .await
            .unwrap();
        self.content(from, menu.container_id).await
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
async fn child() -> bool {
    let Some(root) = std::env::var_os(CHILD_WORLD) else {
        return false;
    };
    let root = PathBuf::from(root);
    assert!(root.is_absolute() && root.is_dir());
    let engine = ArrowEngine::boot(config(&root)).await.unwrap();
    assert!(engine.persistence_arw_only());
    engine.run_until_signal().await.unwrap();
    true
}

fn exact_content(
    content: &ContainerSetContent,
    slots: usize,
    expected: &[(usize, WireStack)],
    cursor: &WireStack,
) {
    assert_eq!(content.items.len(), slots + 36);
    assert_eq!(&content.carried_item, cursor);
    for (index, actual) in content.items.iter().enumerate() {
        let expected = expected
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, stack)| stack)
            .unwrap_or(&WireStack::Empty);
        assert_eq!(actual, expected, "actual menu slot {index}");
    }
}

struct MenuCase {
    test: &'static str,
    state: &'static str,
    menu_type: &'static str,
    slots: usize,
}

fn assert_changed(before: &ContainerSetContent, after: &ContainerSetContent) {
    assert_eq!(after.container_id, before.container_id);
    assert_eq!(after.state_id, (before.state_id + 1) & 0x7fff);
}

async fn exercise_menu(
    peer: &mut Peer,
    initial: ContainerSetContent,
    capacity: usize,
    stone: ItemId,
    dirt: ItemId,
) {
    let last = capacity - 1;
    // Vehicle-free ordinary storage: one movable stack plus a different item
    // in the final storage slot. No synthetic count/opaque slot assumptions.
    let sentinel = (last, wire(dirt, 3));
    let last_hotbar = i16::try_from(capacity + 35).unwrap();
    exact_content(
        &initial,
        capacity,
        &[(0, wire(stone, 7)), sentinel.clone()],
        &WireStack::Empty,
    );
    let picked = peer
        .click(
            &initial,
            0,
            ClickType::Pickup,
            vec![(0, HashedStack::Empty)],
            hash(stone, 7),
        )
        .await;
    assert_changed(&initial, &picked);
    exact_content(
        &picked,
        capacity,
        std::slice::from_ref(&sentinel),
        &wire(stone, 7),
    );

    let placed = peer
        .click(
            &picked,
            1,
            ClickType::Pickup,
            vec![(1, hash(stone, 7))],
            HashedStack::Empty,
        )
        .await;
    assert_changed(&picked, &placed);
    exact_content(
        &placed,
        capacity,
        &[(1, wire(stone, 7)), sentinel.clone()],
        &WireStack::Empty,
    );

    // A stale, otherwise well-formed click would take the actual stone stack
    // if admitted. Require the unchanged state ID AND exact redelivered content.
    let stale = peer
        .click(
            &picked,
            1,
            ClickType::Pickup,
            vec![(1, HashedStack::Empty)],
            hash(stone, 7),
        )
        .await;
    assert_eq!(
        stale, placed,
        "stale click was not refused with its authoritative resync"
    );

    let to_player = peer
        .click(
            &placed,
            1,
            ClickType::QuickMove,
            vec![(1, HashedStack::Empty), (last_hotbar, hash(stone, 7))],
            HashedStack::Empty,
        )
        .await;
    assert_changed(&placed, &to_player);
    exact_content(
        &to_player,
        capacity,
        &[sentinel.clone(), (capacity + 35, wire(stone, 7))],
        &WireStack::Empty,
    );
    let back = peer
        .click(
            &to_player,
            last_hotbar,
            ClickType::QuickMove,
            vec![(last_hotbar, HashedStack::Empty), (0, hash(stone, 7))],
            HashedStack::Empty,
        )
        .await;
    assert_changed(&to_player, &back);
    exact_content(
        &back,
        capacity,
        &[(0, wire(stone, 7)), sentinel.clone()],
        &WireStack::Empty,
    );
    let carried = peer
        .click(
            &back,
            0,
            ClickType::Pickup,
            vec![(0, HashedStack::Empty)],
            hash(stone, 7),
        )
        .await;
    assert_changed(&back, &carried);
    exact_content(&carried, capacity, &[sentinel], &wire(stone, 7));
    // Still holding 7 stones while closing. Actual owner must return them;
    // reopening will observe empty cursor and exact hotbar slot, not a guess.
    peer.close(carried.container_id).await;
}

fn assert_returned(content: &ContainerSetContent, capacity: usize, stone: ItemId, dirt: ItemId) {
    // Empty player inventory + ordinary give's first empty storage slot 0 =
    // first hotbar position in the nonzero menu (capacity + 27).
    exact_content(
        content,
        capacity,
        &[
            (capacity - 1, wire(dirt, 3)),
            (capacity + 27, wire(stone, 7)),
        ],
        &WireStack::Empty,
    );
}

fn verify_player_disk(root: &Path, stone: ItemId) {
    let mut handle = persist(root);
    handle
        .try_submit(PersistCommand::Load(PersistKey::Player(
            offline_player_uuid(A),
        )))
        .unwrap();
    let report = clean_persist(&mut handle);
    let [
        PersistEvent::Loaded {
            key,
            record: Some(PersistRecord::Player(player)),
        },
    ] = report.events.as_slice()
    else {
        panic!("actual durable player inventory missing");
    };
    assert_eq!(*key, PersistKey::Player(offline_player_uuid(A)));
    assert!(player.save_gen.0 > 0);
    assert_eq!(
        player.slots,
        BTreeMap::from([(0, ItemStack::new(stone, 7))])
    );
    assert!(player.cursor_item.is_none());
}

async fn run_case(case: &MenuCase) {
    let official = shared_official_data();
    let stone = official.item_by_name("minecraft:stone").unwrap();
    let dirt = official.item_by_name("minecraft:dirt").unwrap();
    let root = Scratch::new();
    let entries = [entry(
        STORAGE,
        case.state,
        81,
        case.slots,
        BTreeMap::from([
            (0, ItemStack::new(stone, 7)),
            (case.slots - 1, ItemStack::new(dirt, 3)),
        ]),
        TypedNbtCompound::new(),
    )];
    // No machinery is activated. The hopper is explicitly disabled; no
    // adjacent inventory is seeded for any of the three storage cases.
    seed(&root.0, &entries, &[STORAGE.offset(0, 1, 0).unwrap()]);
    arw_only(&root.0);
    println!("small-menu durable seed succeeded {}", case.test);
    let (live, addr) = Live::start(&root.0, case.test).await;
    let mut peer = Peer::join(addr, A, &entries).await;
    let initial = peer.open(STORAGE, case.menu_type, case.slots).await;
    exercise_menu(&mut peer, initial, case.slots, stone, dirt).await;
    let reopened = peer.open(STORAGE, case.menu_type, case.slots).await;
    assert_returned(&reopened, case.slots, stone, dirt);
    peer.close(reopened.container_id).await;
    drop(peer);
    live.stop().await;
    arw_only(&root.0);
    verify_player_disk(&root.0, stone);

    let (reboot, addr) = Live::start(&root.0, case.test).await;
    let mut peer = Peer::join(addr, A, &entries).await;
    let restored = peer.open(STORAGE, case.menu_type, case.slots).await;
    assert_returned(&restored, case.slots, stone, dirt);
    peer.close(restored.container_id).await;
    drop(peer);
    reboot.stop().await;
    arw_only(&root.0);
    verify_player_disk(&root.0, stone);

    let engine = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(engine.persistence_arw_only());
    assert_eq!(engine.world_block_state(STORAGE), Some(entries[0].1));
    let be = be(&engine, STORAGE, 81);
    assert_eq!(be.kind, entries[0].2.kind);
    assert_eq!(be.container().unwrap().capacity(), case.slots);
    assert_eq!(
        slots(be),
        BTreeMap::from([(case.slots - 1, ItemStack::new(dirt, 3))])
    );
    stop_report(engine.shutdown().await.unwrap(), false);
    println!("small-menu verified full TCP and ARW restart {}", case.test);
}

#[tokio::test]
async fn t2_live_hopper_menu_pickup_quick_move_stale_close_restart() {
    if child().await {
        return;
    }
    run_case(&MenuCase {
        test: HOPPER_CASE,
        state: "minecraft:hopper[facing=down,enabled=false]",
        menu_type: "minecraft:hopper",
        slots: 5,
    })
    .await;
}

#[tokio::test]
async fn t2_live_dispenser_menu_pickup_quick_move_stale_close_restart() {
    if child().await {
        return;
    }
    run_case(&MenuCase {
        test: DISPENSER_CASE,
        state: "minecraft:dispenser[facing=north,triggered=false]",
        menu_type: "minecraft:generic_3x3",
        slots: 9,
    })
    .await;
}

#[tokio::test]
async fn t2_live_dropper_menu_pickup_quick_move_stale_close_restart() {
    if child().await {
        return;
    }
    run_case(&MenuCase {
        test: DROPPER_CASE,
        state: "minecraft:dropper[facing=north,triggered=false]",
        menu_type: "minecraft:generic_3x3",
        slots: 9,
    })
    .await;
}
