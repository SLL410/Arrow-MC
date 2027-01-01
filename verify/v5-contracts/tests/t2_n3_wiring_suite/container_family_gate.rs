//! Independent D-035 trapped chest, barrel and fast cooking contracts.
//! All interactions use the real TCP/lifecycle or public engine tick owners.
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
const CHILD_WORLD: &str = "ARROW_N3_CONTAINER_FAMILY_CHILD_WORLD";
const C: ChunkPos = ChunkPos::new(0, 0);
const A: &str = "FamilyGateActor";
const STORAGE: BlockPos = BlockPos::new(2, 65, 2);
const NEIGHBOR: BlockPos = BlockPos::new(3, 65, 2);
const TRAPPED_CASE: &str =
    "container_family_gate::t2_live_trapped_chest_isolated_inventory_and_restart";
const BARREL_CASE: &str = "container_family_gate::t2_live_barrel_menu_transfer_and_restart";
const BLAST_CASE: &str =
    "container_family_gate::t2_live_blast_furnace_menu_recipe_speed_hoppers_restart";
const SMOKER_CASE: &str = "container_family_gate::t2_live_smoker_menu_recipe_speed_hoppers_restart";

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("arrow-container-family-{}", Uuid::new_v4()));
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
        let marker = format!("family-screen-fence-{sequence}");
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

async fn storage_case(case: &str, state: &str, mixed_neighbor: bool) {
    let official = shared_official_data();
    let stone = official.item_by_name("minecraft:stone").unwrap();
    let root = Scratch::new();
    let mut entries = vec![entry(
        STORAGE,
        state,
        81,
        27,
        BTreeMap::from([(0, ItemStack::new(stone, 7))]),
        TypedNbtCompound::new(),
    )];
    if mixed_neighbor {
        // Both are genuine single states: a normal chest must never be
        // combined with the adjacent trapped chest's inventory.
        entries.push(entry(
            NEIGHBOR,
            "minecraft:chest[facing=north,type=single]",
            82,
            27,
            BTreeMap::from([(0, ItemStack::new(stone, 3))]),
            TypedNbtCompound::new(),
        ));
    }
    let clear = entries
        .iter()
        .map(|(pos, _, _)| pos.offset(0, 1, 0).unwrap())
        .collect::<Vec<_>>();
    seed(&root.0, &entries, &clear);
    let (live, addr) = Live::start(&root.0, case).await;
    let mut peer = Peer::join(addr, A, &entries).await;
    let initial = peer.open(STORAGE, "minecraft:generic_9x3", 27).await;
    exact_content(&initial, 27, &[(0, wire(stone, 7))], &WireStack::Empty);
    let from = peer
        .click(
            initial.container_id,
            initial.state_id,
            0,
            0,
            HashedStack::Empty,
            hash(stone, 7),
        )
        .await;
    let picked = peer.content(from, initial.container_id).await;
    assert_eq!(picked.state_id, (initial.state_id + 1) & 0x7fff);
    exact_content(&picked, 27, &[], &wire(stone, 7));
    let from = peer
        .click(
            initial.container_id,
            picked.state_id,
            27,
            0,
            hash(stone, 7),
            HashedStack::Empty,
        )
        .await;
    let placed = peer.content(from, initial.container_id).await;
    assert_eq!(placed.state_id, (picked.state_id + 1) & 0x7fff);
    exact_content(&placed, 27, &[(27, wire(stone, 7))], &WireStack::Empty);
    peer.close(initial.container_id).await;

    if mixed_neighbor {
        let neighbor = peer.open(NEIGHBOR, "minecraft:generic_9x3", 27).await;
        exact_content(
            &neighbor,
            27,
            &[(0, wire(stone, 3)), (27, wire(stone, 7))],
            &WireStack::Empty,
        );
        peer.close(neighbor.container_id).await;
    }
    drop(peer);
    live.stop().await;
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
        panic!("actual durable player inventory absent");
    };
    assert_eq!(*key, PersistKey::Player(offline_player_uuid(A)));
    assert!(player.save_gen.0 > 0);
    assert_eq!(player.slots.len(), 1);
    assert!(
        player
            .slots
            .values()
            .all(|stack| *stack == ItemStack::new(stone, 7))
    );
    assert!(player.cursor_item.is_none());

    let (reboot, addr) = Live::start(&root.0, case).await;
    let mut peer = Peer::join(addr, A, &entries).await;
    let restored = peer.open(STORAGE, "minecraft:generic_9x3", 27).await;
    exact_content(&restored, 27, &[(27, wire(stone, 7))], &WireStack::Empty);
    peer.close(restored.container_id).await;
    if mixed_neighbor {
        let neighbor = peer.open(NEIGHBOR, "minecraft:generic_9x3", 27).await;
        exact_content(
            &neighbor,
            27,
            &[(0, wire(stone, 3)), (27, wire(stone, 7))],
            &WireStack::Empty,
        );
        peer.close(neighbor.container_id).await;
    }
    drop(peer);
    reboot.stop().await;
    arw_only(&root.0);
    let durable = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(durable.persistence_arw_only());
    assert_eq!(durable.world_block_state(STORAGE), Some(entries[0].1));
    assert!(slots(be(&durable, STORAGE, 81)).is_empty());
    if mixed_neighbor {
        assert_eq!(durable.world_block_state(NEIGHBOR), Some(entries[1].1));
        assert_eq!(
            slots(be(&durable, NEIGHBOR, 82)),
            BTreeMap::from([(0, ItemStack::new(stone, 3))])
        );
    }
    stop_report(durable.shutdown().await.unwrap(), false);
}

#[tokio::test]
async fn t2_live_trapped_chest_isolated_inventory_and_restart() {
    if child().await {
        return;
    }
    storage_case(
        TRAPPED_CASE,
        "minecraft:trapped_chest[facing=north,type=single]",
        true,
    )
    .await;
}

#[tokio::test]
async fn t2_live_barrel_menu_transfer_and_restart() {
    if child().await {
        return;
    }
    storage_case(
        BARREL_CASE,
        "minecraft:barrel[facing=north,open=false]",
        false,
    )
    .await;
}

const FAST: BlockPos = BlockPos::new(2, 65, 2);
const NORMAL: BlockPos = BlockPos::new(4, 65, 2);
const REJECT: BlockPos = BlockPos::new(6, 65, 2);
const NORMAL_OTHER: BlockPos = BlockPos::new(8, 65, 2);
const PIPE: BlockPos = BlockPos::new(8, 65, 4);
const TOP: BlockPos = BlockPos::new(8, 66, 4);
const BOTTOM: BlockPos = BlockPos::new(8, 64, 4);
const DEST: BlockPos = BlockPos::new(9, 64, 4);

struct CookingCase {
    test: &'static str,
    state: &'static str,
    menu: &'static str,
    input: &'static str,
    result: &'static str,
    rejected_input: &'static str,
    rejected_normal_result: &'static str,
}

async fn cooking_menu(case: &CookingCase) {
    // Empty independent fixture prevents real child wall time altering the
    // separately measured, exact tick-count cooking witness.
    let root = Scratch::new();
    let entries = vec![entry(
        FAST,
        case.state,
        91,
        3,
        BTreeMap::new(),
        TypedNbtCompound::new(),
    )];
    seed(&root.0, &entries, &[]);
    let (live, addr) = Live::start(&root.0, case.test).await;
    let mut peer = Peer::join(addr, A, &entries).await;
    let menu = peer.open(FAST, case.menu, 3).await;
    exact_content(&menu, 3, &[], &WireStack::Empty);
    peer.close(menu.container_id).await;
    drop(peer);
    live.stop().await;
    arw_only(&root.0);
}

fn furnace_seed(input: ItemId, coal: ItemId) -> BTreeMap<usize, ItemStack> {
    BTreeMap::from([(0, ItemStack::new(input, 1)), (1, ItemStack::new(coal, 1))])
}

fn cooked_at(
    tick: u32,
    duration: u32,
    input: ItemId,
    result: ItemId,
) -> BTreeMap<usize, ItemStack> {
    // One fuel unit is consumed at ignition; no other item may be invented.
    if tick < duration {
        BTreeMap::from([(0, ItemStack::new(input, 1))])
    } else {
        BTreeMap::from([(2, ItemStack::new(result, 1))])
    }
}

async fn cooking_schedule(case: &CookingCase) {
    let o = shared_official_data();
    let input = o.item_by_name(case.input).unwrap();
    let result = o.item_by_name(case.result).unwrap();
    let rejected = o.item_by_name(case.rejected_input).unwrap();
    let rejected_normal_result = o.item_by_name(case.rejected_normal_result).unwrap();
    let coal = o.item_by_name("minecraft:coal").unwrap();
    // Pinned JAR cooking recipes (smelting and blasting/smoking) all have
    // nominal cookingtime=200 for these inputs, result count=1. The JAR's
    // block/fast_cooking predicate selects smoker and blast_furnace;
    // speed_default resolves normal=1, fast=2; time_coal resolves 1600/800.
    // AbstractFurnaceBlockEntity.getTotalCookTime uses ceil(time/speed).
    let normal_recipe = o.smelting_recipe_for(input).unwrap();
    assert_eq!(
        (
            normal_recipe.cooking_ticks,
            normal_recipe.result,
            normal_recipe.result_count
        ),
        (200, result, 1)
    );
    let other_recipe = o.smelting_recipe_for(rejected).unwrap();
    assert_eq!(
        (
            other_recipe.cooking_ticks,
            other_recipe.result,
            other_recipe.result_count
        ),
        (200, rejected_normal_result, 1)
    );
    let fuel = o.cooking_fuel(coal).unwrap();
    assert_eq!((fuel.burn_ticks_normal, fuel.burn_ticks_fast), (1600, 800));
    assert_eq!(
        (fuel.speed_multiplier_normal, fuel.speed_multiplier_fast),
        (1.0, 2.0)
    );
    assert!(fuel.crafting_remainder.is_none());
    let root = Scratch::new();
    let entries = vec![
        entry(
            FAST,
            case.state,
            101,
            3,
            furnace_seed(input, coal),
            TypedNbtCompound::new(),
        ),
        entry(
            NORMAL,
            "minecraft:furnace[lit=false]",
            102,
            3,
            furnace_seed(input, coal),
            TypedNbtCompound::new(),
        ),
        entry(
            REJECT,
            case.state,
            103,
            3,
            furnace_seed(rejected, coal),
            TypedNbtCompound::new(),
        ),
        entry(
            NORMAL_OTHER,
            "minecraft:furnace[lit=false]",
            104,
            3,
            furnace_seed(rejected, coal),
            TypedNbtCompound::new(),
        ),
        entry(
            PIPE,
            case.state,
            105,
            3,
            BTreeMap::from([(1, ItemStack::new(coal, 1))]),
            TypedNbtCompound::new(),
        ),
        entry(
            TOP,
            "minecraft:hopper[facing=down,enabled=true]",
            106,
            5,
            BTreeMap::from([(0, ItemStack::new(input, 1))]),
            TypedNbtCompound::new(),
        ),
        entry(
            BOTTOM,
            "minecraft:hopper[facing=east,enabled=true]",
            107,
            5,
            BTreeMap::new(),
            TypedNbtCompound::new(),
        ),
        entry(
            DEST,
            "minecraft:chest[facing=north,type=single]",
            108,
            27,
            BTreeMap::new(),
            TypedNbtCompound::new(),
        ),
    ];
    seed(&root.0, &entries, &[]);
    let mut engine = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(engine.persistence_arw_only());
    for (pos, state, expected) in &entries {
        assert_eq!(engine.world_block_state(*pos), Some(*state));
        assert_eq!(
            slots(be(&engine, *pos, expected.generation.0)),
            expected.container.as_ref().unwrap().slots
        );
    }

    let mut saw_input_transfer = false;
    // 200 exact comparison ticks, plus bounded hopper cooldown allowance.
    for tick in 1..=224u32 {
        let report = engine.step_one_tick().unwrap();
        assert_eq!(report.tick_index, u64::from(tick));
        for (pos, generation, duration, recipe_input, recipe_result) in [
            (FAST, 101, 100, input, result),
            (NORMAL, 102, 200, input, result),
            (NORMAL_OTHER, 104, 200, rejected, rejected_normal_result),
        ] {
            let owner = be(&engine, pos, generation);
            assert_eq!(
                slots(owner),
                cooked_at(tick, duration, recipe_input, recipe_result),
                "actual recipe transition at {pos:?}, tick {tick}, expected cook ticks {duration}"
            );
            if tick == 1 {
                assert_eq!(
                    nbt_int(owner, "cooking_total_time"),
                    i32::try_from(duration).unwrap()
                );
                assert_eq!(
                    nbt_int(owner, "lit_total_time"),
                    if duration == 100 { 800 } else { 1600 }
                );
            }
        }
        let invalid = be(&engine, REJECT, 103);
        assert_eq!(
            slots(invalid),
            furnace_seed(rejected, coal),
            "invalid fast recipe consumed input/fuel"
        );
        assert_eq!(nbt_int(invalid, "cooking_time_spent"), 0);
        assert_eq!(nbt_int(invalid, "lit_time_remaining"), 0);

        let top = slots(be(&engine, TOP, 106));
        let pipe = slots(be(&engine, PIPE, 105));
        let bottom = slots(be(&engine, BOTTOM, 107));
        let dest = slots(be(&engine, DEST, 108));
        saw_input_transfer |= top.is_empty() && pipe.get(&0) == Some(&ItemStack::new(input, 1));
        // One actual source item must remain in this connected transfer
        // path, as input before cooking or as the output after cooking.
        let material = [&top, &pipe, &bottom, &dest]
            .into_iter()
            .flat_map(|s| s.values())
            .filter(|s| s.item == input || s.item == result)
            .map(|s| u32::from(s.count))
            .sum::<u32>();
        assert_eq!(
            material, 1,
            "hopper/furnace item loss or duplication at tick {tick}"
        );
        tokio::task::yield_now().await;
    }
    assert!(
        saw_input_transfer,
        "actual upper hopper never transferred input to fast furnace"
    );
    assert!(slots(be(&engine, TOP, 106)).is_empty());
    assert!(slots(be(&engine, PIPE, 105)).is_empty());
    assert!(slots(be(&engine, BOTTOM, 107)).is_empty());
    assert_eq!(
        slots(be(&engine, DEST, 108)),
        BTreeMap::from([(0, ItemStack::new(result, 1))]),
        "actual lower hopper did not extract and deliver cooked output"
    );

    let before = entries
        .iter()
        .map(|(pos, _, expected)| {
            (
                *pos,
                engine.world_block_state(*pos).unwrap(),
                be(&engine, *pos, expected.generation.0).clone(),
            )
        })
        .collect::<Vec<_>>();
    stop_report(engine.shutdown().await.unwrap(), true);
    arw_only(&root.0);
    let reboot = ArrowEngine::boot(config(&root.0)).await.unwrap();
    assert!(reboot.persistence_arw_only());
    for (pos, state, expected) in before {
        assert_eq!(reboot.world_block_state(pos), Some(state));
        assert_eq!(
            reboot.world_block_entity(pos),
            Some(&expected),
            "durable fast cooking/hopper state changed"
        );
    }
    stop_report(reboot.shutdown().await.unwrap(), false);
    arw_only(&root.0);
}

#[tokio::test]
async fn t2_live_blast_furnace_menu_recipe_speed_hoppers_restart() {
    if child().await {
        return;
    }
    // JAR iron_ingot_from_blasting_iron_ore (blasting), no blasting potato recipe.
    let case = CookingCase {
        test: BLAST_CASE,
        state: "minecraft:blast_furnace[lit=false]",
        menu: "minecraft:blast_furnace",
        input: "minecraft:iron_ore",
        result: "minecraft:iron_ingot",
        rejected_input: "minecraft:potato",
        rejected_normal_result: "minecraft:baked_potato",
    };
    cooking_menu(&case).await;
    cooking_schedule(&case).await;
}

#[tokio::test]
async fn t2_live_smoker_menu_recipe_speed_hoppers_restart() {
    if child().await {
        return;
    }
    // JAR baked_potato_from_smoking (smoking), no smoking iron ore recipe.
    let case = CookingCase {
        test: SMOKER_CASE,
        state: "minecraft:smoker[lit=false]",
        menu: "minecraft:smoker",
        input: "minecraft:potato",
        result: "minecraft:baked_potato",
        rejected_input: "minecraft:iron_ore",
        rejected_normal_result: "minecraft:iron_ingot",
    };
    cooking_menu(&case).await;
    cooking_schedule(&case).await;
}
