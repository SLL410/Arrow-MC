//! N3-0 independent contracts. A public ArrowEngine only binds at boot;
//! its listener is private and run_until_signal owns the real tick loop.
//! Re-execute this exact test in an isolated child for that loop and signal
//! only that owned process. TCP and the real persistence worker are witnesses,
//! not independent surrogate stores or synthetic success receipts.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use arrow_engine::{
    config::EngineConfig,
    engine::ArrowEngine,
    official::OfficialData,
    persist::{
        PERSIST_SCHEMA_VERSION, PersistCommand, PersistEvent, PersistHandle, PersistKey,
        PersistRecord, PlayerSaveRecord, SavedEffect, WorldStorageKey,
    },
};
use arrow_game::{
    item::ItemStack,
    types::{BlockPos, BlockStateId, ChunkPos, GameMode, ItemRead, Rotation, SaveGen, Vec3d},
};
use arrow_protocol::{
    NbtTag, PacketReader, RawPacket, ServerboundPacket,
    generated::packet_ids::play,
    offline_player_uuid,
    packets::{
        inventory::{
            ChangedSlot, ClickType, ContainerClickC2S, ContainerSetContent, HashedStack,
            ItemStack as WireStack, SetHeldSlot,
        },
        play::{BlockUpdate, PlayerPositionFlags},
        play_s2c_combat_effects::UpdateMobEffectS2C,
        play_s2c_items_trade_map::{SetCursorItemS2C, StackSummary},
        play_s2c_world_blocks::read_combined_chunk_coords,
    },
};
use bytes::BytesMut;
use glam::DVec3;
use uuid::Uuid;
use v5_contracts::TestClient;

const SPAWN: Vec3d = Vec3d::new(0.5, 65.0, 0.5);
const ZERO_ROT: Rotation = Rotation {
    yaw: 0.0,
    pitch: 0.0,
};
const TIMEOUT: Duration = Duration::from_secs(30);
const CHILD_CASE: &str = "ARROW_N3_HYGIENE_CHILD_CASE";
const CHILD_WORLD: &str = "ARROW_N3_HYGIENE_CHILD_WORLD";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("arrow-n3-contract-{}", Uuid::new_v4()));
        fs::create_dir(&path).expect("exclusive contract root");
        fs::create_dir(path.join("world")).expect("exclusive save root");
        Self(path)
    }
    fn world(&self) -> PathBuf {
        self.0.join("world")
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("contract scratch cleanup: {error}");
        }
    }
}

fn generated_dir() -> PathBuf {
    std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../generated"))
}

async fn run_child(case: &str, operator: &str) -> bool {
    let Some(actual) = std::env::var_os(CHILD_CASE) else {
        assert!(
            std::env::var_os(CHILD_WORLD).is_none(),
            "unpaired child world"
        );
        return false;
    };
    assert_eq!(actual.to_str(), Some(case));
    let world = PathBuf::from(std::env::var_os(CHILD_WORLD).expect("paired child world"));
    assert!(world.is_absolute() && world.is_dir());
    let config = EngineConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        offline_login: true,
        world_path: world.clone(),
        plugins_dir: world.join("plugins"),
        generated_dir: generated_dir(),
        max_players: 4,
        view_distance: 2,
        loopback_offline_operator_uuids: BTreeSet::from([offline_player_uuid(operator)]),
        ..EngineConfig::default()
    };
    ArrowEngine::boot(config)
        .await
        .expect("actual child startup")
        .run_until_signal()
        .await
        .expect("actual listener, ticks and graceful drain");
    true
}

struct LiveEngine {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Drop for LiveEngine {
    fn drop(&mut self) {
        // Failure cleanup only, never a success witness. Own exact process only.
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl LiveEngine {
    async fn start(storage: &Scratch, case: &str) -> (Self, SocketAddr) {
        let stem = Uuid::new_v4().to_string();
        let stdout = storage.0.join(format!("{stem}.out"));
        let stderr = storage.0.join(format!("{stem}.err"));
        let create = |path: &Path| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .unwrap()
        };
        let child =
            Command::new(std::env::current_exe().expect("exact integration-test executable"))
                .args([
                    "--exact",
                    &format!("hygiene_contracts::{case}"),
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD_CASE, case)
                .env(CHILD_WORLD, storage.world())
                .stdin(Stdio::null())
                .stdout(create(&stdout))
                .stderr(create(&stderr))
                .spawn()
                .expect("owned exact child test process");
        let mut live = Self {
            child,
            stdout,
            stderr,
        };
        let deadline = Instant::now() + TIMEOUT;
        loop {
            assert!(
                live.child.try_wait().unwrap().is_none(),
                "engine exited before readiness: {}",
                live.diagnostics()
            );
            let output = fs::read_to_string(&live.stdout).expect("read child stdout");
            if let Some(line) = output
                .lines()
                .find_map(|line| line.split_once("ARROW_READY ").map(|(_, value)| value))
            {
                let address: SocketAddr = line.trim().parse().expect("actual readiness address");
                assert!(address.ip().is_loopback() && address.port() != 0);
                return (live, address);
            }
            assert!(
                Instant::now() < deadline,
                "actual readiness timed out: {}",
                live.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn diagnostics(&self) -> String {
        format!(
            "stdout={} stderr={}",
            fs::read_to_string(&self.stdout).unwrap_or_default(),
            fs::read_to_string(&self.stderr).unwrap_or_default()
        )
    }

    async fn stop(mut self) -> u64 {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "engine already exited: {}",
            self.diagnostics()
        );
        // N3 contract lane is the Cloud Linux integration environment. No
        // broad signal or signal to this parallel parent test executable.
        let pid = self.child.id().to_string();
        let signal = Command::new("/bin/kill")
            .args(["-INT", "--", &pid])
            .status()
            .expect("send SIGINT to owned child only");
        assert!(signal.success(), "signal exact owned engine");
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "actual graceful stop timeout: {}",
                self.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(
            status.success(),
            "actual engine/test process failed: {}",
            self.diagnostics()
        );
        let output = fs::read_to_string(&self.stdout).unwrap();
        assert_eq!(output.matches("ARROW_READY ").count(), 1);
        let stops: Vec<_> = output
            .lines()
            .filter_map(|line| line.split_once("ARROW_STOP ").map(|(_, value)| value))
            .collect();
        assert_eq!(stops.len(), 1, "exactly one real stop receipt: {output}");
        let fields: Vec<_> = stops[0].split_whitespace().collect();
        let names = [
            "pending_saves",
            "unresolved_failed_saves",
            "critical_overflows",
            "sdk_snapshot_overflows",
            "sdk_command_overflows",
            "sdk_callback_faults",
            "closed_unsent_frames",
            "written",
        ];
        assert_eq!(fields.len(), names.len(), "stop receipt shape");
        let mut written = 0;
        for (field, name) in fields.iter().zip(names) {
            let (key, value) = field.split_once('=').expect("actual stop field");
            assert_eq!(key, name);
            let value: u64 = value.parse().expect("actual stop metric");
            if name == "written" {
                written = value;
            } else {
                assert_eq!(value, 0, "{name}");
            }
        }
        written
    }
}

struct Peer {
    client: TestClient,
    history: Vec<RawPacket>,
    bytes: usize,
}

impl Peer {
    async fn connect(address: SocketAddr, name: &str) -> Self {
        Self {
            client: TestClient::connect_and_login(address, name)
                .await
                .expect("real Protocol 777 admission"),
            history: Vec::new(),
            bytes: 0,
        }
    }
    async fn receive(&mut self, timeout: Duration) {
        if let Some(packet) = self
            .client
            .recv_packet_timeout(timeout)
            .await
            .expect("actual TCP packet/control reply")
        {
            assert_ne!(
                packet.id,
                play::clientbound::DISCONNECT,
                "unexpected disconnect: {:?}",
                packet.payload
            );
            self.bytes += packet.payload.len();
            assert!(self.bytes <= 128 * 1024 * 1024 && self.history.len() < 32768);
            self.history.push(packet);
        }
    }
    async fn wait<T>(
        &mut self,
        mut from: usize,
        what: &str,
        mut read: impl FnMut(&RawPacket) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            for packet in &self.history[from..] {
                if let Some(value) = read(packet) {
                    return value;
                }
            }
            from = self.history.len();
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "missing real {what}, {} packets",
                from
            );
            self.receive(remaining.min(Duration::from_millis(250)))
                .await;
        }
    }
    async fn command(&mut self, line: &str, expected: &str) {
        let from = self.history.len();
        self.client
            .send_command(line)
            .await
            .expect("actual C2S command");
        let text = self.wait(from, "command feedback", feedback).await;
        assert_eq!(text, expected, "{line}");
    }
    async fn set_block(&mut self, target: BlockPos, name: &str, state: BlockStateId) {
        let from = self.history.len();
        self.command(
            &format!("setblock {} {} {} {name}", target.x, target.y, target.z),
            "Command completed",
        )
        .await;
        self.wait(from, "committed block update", |packet| {
            if packet.id != play::clientbound::BLOCK_UPDATE {
                return None;
            }
            let mut r = PacketReader::new(&packet.payload);
            let update = BlockUpdate::decode(&mut r).expect("actual block update");
            assert!(r.is_empty());
            (update.pos == arrow_protocol::BlockPos::new(target.x, target.y, target.z)
                && u32::try_from(update.block_state_id).ok() == Some(state.0))
            .then_some(())
        })
        .await;
    }
}

fn feedback(packet: &RawPacket) -> Option<String> {
    if packet.id != play::clientbound::SYSTEM_CHAT {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let component = NbtTag::decode_network(&mut r).expect("actual SystemChat component");
    let overlay = r.read_bool().unwrap();
    assert!(r.is_empty());
    match component {
        NbtTag::String(text) if !overlay && text.starts_with("Command ") => Some(text),
        _ => None,
    }
}

fn position(packet: &RawPacket) -> Option<(DVec3, f32, f32)> {
    if packet.id != play::clientbound::PLAYER_POSITION {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    assert!(r.read_varint().unwrap() > 0);
    let pos = r.read_dvec3().unwrap();
    let motion = r.read_dvec3().unwrap();
    let yaw = r.read_f32().unwrap();
    let pitch = r.read_f32().unwrap();
    let flags = PlayerPositionFlags::from_bits(r.read_i32().unwrap()).unwrap();
    assert!(
        r.is_empty()
            && pos.is_finite()
            && motion.is_finite()
            && yaw.is_finite()
            && pitch.is_finite()
    );
    flags.is_empty().then_some((pos, yaw, pitch))
}

fn chunk_coords(packet: &RawPacket) -> Option<(i32, i32)> {
    (packet.id == play::clientbound::LEVEL_CHUNK_WITH_LIGHT).then(|| {
        read_combined_chunk_coords(&mut PacketReader::new(&packet.payload))
            .expect("actual chunk coordinates")
    })
}

fn content(packet: &RawPacket) -> Option<ContainerSetContent> {
    if packet.id != play::clientbound::CONTAINER_SET_CONTENT {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    let value = ContainerSetContent::decode_body(&mut r).expect("actual inventory content");
    assert!(r.is_empty());
    (value.container_id == 0).then_some(value)
}

fn wire_count(stack: &WireStack, id: i32) -> i32 {
    match stack {
        WireStack::Present { item_id, count, .. } if *item_id == id => *count,
        _ => 0,
    }
}

async fn join(peer: &mut Peer) -> (DVec3, f32, f32) {
    let pos = peer.wait(0, "initial absolute pose", position).await;
    let chunk = (
        (pos.0.x.floor() as i32).div_euclid(16),
        (pos.0.z.floor() as i32).div_euclid(16),
    );
    peer.wait(0, "actual initial terrain", |packet| {
        (chunk_coords(packet) == Some(chunk)).then_some(())
    })
    .await;
    peer.client
        .send_player_loaded()
        .await
        .expect("loaded only after actual terrain");
    pos
}

fn clean_drain(handle: &mut PersistHandle) -> arrow_engine::persist::ShutdownReport {
    let report = handle
        .shutdown_and_drain(TIMEOUT)
        .expect("real sole persistence worker drain");
    assert_eq!(report.metrics.pending_commands, 0);
    assert_eq!(report.metrics.pending_saves, 0);
    assert_eq!(report.metrics.unresolved_failed_saves, 0);
    assert_eq!(report.metrics.failed, 0);
    report
}

fn seed_player(storage: &Scratch, record: PlayerSaveRecord) {
    let uuid = record.uuid;
    let generation = record.save_gen;
    let mut handle = PersistHandle::start(storage.world(), 8).unwrap();
    handle
        .try_submit(PersistCommand::SavePlayer(record))
        .expect("real save submission");
    let report = clean_drain(&mut handle);
    assert_eq!(report.metrics.written, 1);
    assert!(
        matches!(report.events.as_slice(), [PersistEvent::Saved { key: PersistKey::Player(actual), generation: g }]
        if *actual == uuid && *g == generation)
    );
}

fn load(storage: &Scratch, key: PersistKey) -> PersistRecord {
    let mut handle =
        PersistHandle::start(storage.world(), 8).expect("fresh real persistence worker");
    handle
        .try_submit(PersistCommand::Load(key.clone()))
        .unwrap();
    let mut events = clean_drain(&mut handle).events.into_iter();
    let Some(PersistEvent::Loaded {
        key: actual,
        record: Some(record),
    }) = events.next()
    else {
        panic!("missing durable record for {key:?}");
    };
    assert_eq!(actual, key);
    assert!(events.next().is_none());
    record
}

fn player_record(name: &str, pos: Vec3d, rot: Rotation) -> PlayerSaveRecord {
    PlayerSaveRecord {
        cursor_item: None,
        schema_version: PERSIST_SCHEMA_VERSION,
        uuid: offline_player_uuid(name),
        save_gen: SaveGen(41),
        pos,
        rot,
        gamemode: GameMode::Survival,
        allow_flight: false,
        flying: false,
        held_slot: 3,
        slots: BTreeMap::new(),
        effects: Vec::new(),
    }
}

fn world_key() -> WorldStorageKey {
    WorldStorageKey::new("minecraft:overworld").unwrap()
}

#[tokio::test]
async fn t2_n3_cursor_return_unloaded_pose_fallback_preserves_item() {
    const CASE: &str = "t2_n3_cursor_return_unloaded_pose_fallback_preserves_item";
    const NAME: &str = "CursorOwner";
    if run_child(CASE, NAME).await {
        return;
    }
    let storage = Scratch::new();
    let official = OfficialData::load(generated_dir()).unwrap();
    let stone = official.item_by_name("minecraft:stone").unwrap();
    let diamond = official.item_by_name("minecraft:diamond").unwrap();
    assert_eq!(
        official.max_stack_size(stone),
        Some(64),
        "real full stack capacity"
    );
    let diamond_wire = i32::try_from(diamond.0).unwrap();
    let stone_wire = i32::try_from(stone.0).unwrap();
    let mut saved = player_record(NAME, SPAWN, ZERO_ROT);
    saved.slots = (0..36)
        .map(|slot| (slot, ItemStack::new(stone, 64)))
        .collect();
    saved.slots.insert(40, ItemStack::new(diamond, 1));
    seed_player(&storage, saved.clone());
    const WITNESS: &str = "CursorWitness";
    let witness_pos = Vec3d::new(5.5, 65.0, 5.5);
    seed_player(&storage, player_record(WITNESS, witness_pos, ZERO_ROT));

    let (live, address) = LiveEngine::start(&storage, CASE).await;
    let mut witness = Peer::connect(address, WITNESS).await;
    assert_eq!(join(&mut witness).await.0, DVec3::new(5.5, 65.0, 5.5));
    let mut peer = Peer::connect(address, NAME).await;
    assert_eq!(
        join(&mut peer).await,
        (DVec3::new(0.5, 65.0, 0.5), 0.0, 0.0)
    );
    let inventory = peer
        .wait(0, "actual full storage and occupied offhand", content)
        .await;
    assert_eq!(inventory.items.len(), 46);
    assert!(
        inventory.items[9..45]
            .iter()
            .all(|stack| wire_count(stack, stone_wire) == 64)
    );
    assert_eq!(wire_count(&inventory.items[45], diamond_wire), 1);
    assert_eq!(inventory.carried_item, WireStack::Empty);
    // Actual ordinary pickup from offhand leaves all 36 storage slots full.
    let from = peer.history.len();
    let click = ContainerClickC2S {
        container_id: 0,
        state_id: inventory.state_id,
        slot: 45,
        button: 0,
        click_type: ClickType::Pickup,
        changed_slots: vec![ChangedSlot {
            slot: 45,
            stack: HashedStack::Empty,
        }],
        carried_item: HashedStack::Present {
            item_id: diamond_wire,
            count: 1,
            added_hashes: Vec::new(),
            removed: Vec::new(),
        },
    };
    let mut payload = BytesMut::new();
    click.encode_body(&mut payload).unwrap();
    peer.client
        .send_packet(ContainerClickC2S::PACKET_ID, &payload)
        .await
        .unwrap();
    let stone_stack = StackSummary::Present {
        item_id: stone_wire,
        count: 64,
    };
    let diamond_stack = StackSummary::Present {
        item_id: diamond_wire,
        count: 1,
    };
    let summarize = |stack: &WireStack| match stack {
        WireStack::Empty => StackSummary::Empty,
        WireStack::Present { item_id, count, .. } => StackSummary::Present {
            item_id: *item_id,
            count: *count,
        },
    };
    let mut offhand_empty = false;
    let mut cursor_diamond = false;
    peer.wait(from, "actual cursor transaction inventory", |packet| {
        let mut observe = |slot: i32, value: StackSummary| match slot {
            9..=44 => assert_eq!(value, stone_stack, "storage slot {slot} changed"),
            45 if value == StackSummary::Empty => offhand_empty = true,
            45 => assert!(!offhand_empty && value == diamond_stack, "invalid offhand"),
            _ => {}
        };
        if let Some(full) = content(packet) {
            assert_eq!(full.items.len(), 46);
            for slot in 9..=45 {
                observe(slot, summarize(&full.items[usize::try_from(slot).unwrap()]));
            }
            if full.items[45] == WireStack::Empty {
                assert_eq!(wire_count(&full.carried_item, diamond_wire), 1);
            }
        } else if packet.id == play::clientbound::CONTAINER_SET_SLOT {
            let mut reader = PacketReader::new(&packet.payload);
            let update =
                arrow_protocol::packets::inventory::ContainerSetSlot::decode_body(&mut reader)
                    .unwrap();
            assert!(reader.is_empty());
            if update.container_id == 0 {
                observe(i32::from(update.slot), summarize(&update.item));
            }
        } else if packet.id == play::clientbound::SET_PLAYER_INVENTORY {
            let update =
                arrow_protocol::packets::play_s2c_items_trade_map::SetPlayerInventoryS2C::decode(
                    &mut PacketReader::new(&packet.payload),
                )
                .unwrap();
            match update.slot {
                0..=8 => observe(update.slot + 36, update.contents.summary()),
                9..=35 => observe(update.slot, update.contents.summary()),
                40 => observe(45, update.contents.summary()),
                _ => {}
            }
        } else if packet.id == play::clientbound::SET_CURSOR_ITEM {
            let cursor = SetCursorItemS2C::decode(&mut PacketReader::new(&packet.payload)).unwrap();
            cursor_diamond |= cursor.contents.summary() == diamond_stack;
        }
        (offhand_empty && cursor_diamond).then_some(())
    })
    .await;
    peer.wait(from, "actual cursor item frame", |packet| {
        if packet.id != play::clientbound::SET_CURSOR_ITEM {
            return None;
        }
        let cursor = SetCursorItemS2C::decode(&mut PacketReader::new(&packet.payload)).unwrap();
        (cursor.contents.summary()
            == StackSummary::Present {
                item_id: diamond_wire,
                count: 1,
            })
        .then_some(())
    })
    .await;

    // Pinned courtyard catalog is only chunk x/z -1..=1. Real ordinary
    // movement uses <=8 block steps, ending in unloaded chunk (2,0).
    for x in [8.5, 16.5, 24.5, 32.5, 40.5] {
        peer.client
            .send_move(DVec3::new(x, 65.0, 0.5), 0.0, 0.0, false)
            .await
            .unwrap();
    }
    let fence = BlockPos::new(1, 70, 1);
    peer.set_block(
        fence,
        "minecraft:dirt",
        official.block_state_by_name("minecraft:dirt").unwrap(),
    )
    .await;
    // Read the actual trailing output before intentionally closing this socket.
    let deadline = Instant::now() + Duration::from_millis(250);
    while Instant::now() < deadline {
        peer.receive(deadline.saturating_duration_since(Instant::now()))
            .await;
    }
    let start = witness.history.len();
    drop(peer);
    // Independent real peer remains outside pickup reach. The fallback item
    // must appear during ordinary disconnect processing, BEFORE SIGINT.
    let item_type = official.entity_by_name("minecraft:item").unwrap();
    witness
        .wait(
            start,
            "post-disconnect fallback drop on healthy peer",
            |packet| {
                if packet.id != play::clientbound::ADD_ENTITY {
                    return None;
                }
                let mut r = PacketReader::new(&packet.payload);
                let id = r.read_varint().unwrap();
                r.read_uuid().unwrap();
                let kind = r.read_varint().unwrap();
                let pos = r.read_dvec3().unwrap();
                let velocity = r.read_lp_vec3().unwrap();
                r.read_angle().unwrap();
                r.read_angle().unwrap();
                r.read_angle().unwrap();
                r.read_varint().unwrap();
                assert!(id > 0 && pos.is_finite() && velocity.is_finite() && r.is_empty());
                // MC-N3-57B / R-514: user-approved courtyard corridor for live drop motion.
                (kind == i32::from(item_type.0)
                    && (0.25..=0.75).contains(&pos.x)
                    && (65.0..=65.5).contains(&pos.y)
                    && (0.75..=4.5).contains(&pos.z))
                .then_some(())
            },
        )
        .await;
    assert!(live.stop().await > 0);
    drop(witness);

    let PersistRecord::Player(player) = load(&storage, PersistKey::Player(saved.uuid)) else {
        panic!("player save");
    };
    assert!(player.save_gen.0 > saved.save_gen.0);
    assert_eq!(
        player.pos,
        Vec3d::new(40.5, 65.0, 0.5),
        "actual moved unloaded pose was persisted"
    );
    assert_eq!(player.slots.len(), 36);
    assert!(
        player
            .slots
            .values()
            .all(|stack| *stack == ItemStack::new(stone, 64))
    );
    let PersistRecord::Drops(drops) = load(&storage, PersistKey::Drops { world: world_key() })
    else {
        panic!("drop save");
    };
    assert_eq!(
        drops.drops.len(),
        1,
        "cursor fallback did not lose or duplicate item"
    );
    let drop = &drops.drops[0];
    assert_eq!(drop.item, ItemStack::new(diamond, 1));
    assert!(
        drop.pos.is_finite()
            && drop.velocity.is_finite()
            && (0.25..=0.75).contains(&drop.pos.x)
            && (65.0..=65.5).contains(&drop.pos.y)
            && (0.75..=4.5).contains(&drop.pos.z),
        "actual safe loaded courtyard fallback"
    );
    assert_eq!(drop.pickup_owner, None);
}

#[tokio::test]
async fn t2_n3_booted_engine_rejects_chest_and_unloaded_teleport() {
    const CASE: &str = "t2_n3_booted_engine_rejects_chest_and_unloaded_teleport";
    const NAME: &str = "HygieneOp";
    if run_child(CASE, NAME).await {
        return;
    }
    let storage = Scratch::new();
    let official = OfficialData::load(generated_dir()).unwrap();
    let dirt = official.block_state_by_name("minecraft:dirt").unwrap();
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let chest = official.block_state_by_name("minecraft:chest").unwrap();
    assert!(official.block_requires_block_entity(chest));
    let (live, address) = LiveEngine::start(&storage, CASE).await;
    let mut peer = Peer::connect(address, NAME).await;
    assert_eq!(join(&mut peer).await.0, DVec3::new(0.5, 65.0, 0.5));
    let target = BlockPos::new(0, 70, 0);
    peer.set_block(target, "minecraft:dirt", dirt).await;
    let from = peer.history.len();
    peer.command(
        "/setblock 0 70 0 minecraft:chest",
        "Command rejected: unsupported block entity block state in N2",
    )
    .await;
    peer.command(
        "/tp @s 10000 100 10000",
        "Command rejected: teleport destination chunk is not loaded",
    )
    .await;
    // A new successful command on this same real connection proves the tick
    // and ingress survive both rejections; no unrelated surrogate engine.
    let next = BlockPos::new(1, 70, 0);
    peer.set_block(next, "minecraft:stone", stone).await;
    for packet in &peer.history[from..] {
        if packet.id == play::clientbound::PLAYER_POSITION {
            assert_eq!(
                position(packet).expect("any correction is absolute").0,
                DVec3::new(0.5, 65.0, 0.5)
            );
        }
    }
    assert!(live.stop().await > 0);
    drop(peer);
    let PersistRecord::Chunk(blocks) = load(
        &storage,
        PersistKey::Chunk {
            world: world_key(),
            chunk: ChunkPos::new(0, 0),
        },
    ) else {
        panic!("chunk save");
    };
    assert_eq!(blocks.blocks.get(&target.local_pos().unwrap()), Some(&dirt));
    assert_eq!(blocks.blocks.get(&next.local_pos().unwrap()), Some(&stone));
    let PersistRecord::Player(player) =
        load(&storage, PersistKey::Player(offline_player_uuid(NAME)))
    else {
        panic!("player save");
    };
    assert_eq!(
        player.pos, SPAWN,
        "rejected unloaded TP did not mutate persisted pose"
    );
}

#[tokio::test]
async fn t2_n3_unloaded_saved_pose_relog_restores_at_courtyard() {
    const CASE: &str = "t2_n3_unloaded_saved_pose_relog_restores_at_courtyard";
    const NAME: &str = "RelogOwner";
    if run_child(CASE, NAME).await {
        return;
    }
    let storage = Scratch::new();
    let official = OfficialData::load(generated_dir()).unwrap();
    let pick = official.item_by_name("minecraft:iron_pickaxe").unwrap();
    let dirt = official.item_by_name("minecraft:dirt").unwrap();
    let haste = official.effect_by_name("minecraft:haste").unwrap();
    let mut saved = player_record(
        NAME,
        Vec3d::new(10000.0, 100.0, 10000.0),
        Rotation {
            yaw: 37.0,
            pitch: -14.0,
        },
    );
    saved.slots = BTreeMap::from([(3, ItemStack::new(pick, 1)), (40, ItemStack::new(dirt, 2))]);
    saved.effects = vec![SavedEffect {
        effect: haste,
        amplifier: 1,
        remaining_ticks: 12000,
    }];
    seed_player(&storage, saved.clone());
    let (live, address) = LiveEngine::start(&storage, CASE).await;
    let connected_at = Instant::now();
    let mut peer = Peer::connect(address, NAME).await;
    assert_eq!(
        join(&mut peer).await,
        (DVec3::new(0.5, 65.0, 0.5), 0.0, 0.0)
    );
    let inventory = peer.wait(0, "restored live inventory", content).await;
    assert_eq!(
        wire_count(&inventory.items[39], i32::try_from(pick.0).unwrap()),
        1
    );
    assert_eq!(
        wire_count(&inventory.items[45], i32::try_from(dirt.0).unwrap()),
        2
    );
    let held = peer
        .wait(0, "actual restored hotbar", |packet| {
            if packet.id != play::clientbound::SET_HELD_SLOT {
                return None;
            }
            let mut r = PacketReader::new(&packet.payload);
            let slot = SetHeldSlot::decode_body(&mut r).unwrap().slot;
            assert!(r.is_empty());
            Some(slot)
        })
        .await;
    assert_eq!(held, 3);
    let entity = peer
        .wait(0, "actual self Play Login", |packet| {
            (packet.id == play::clientbound::LOGIN)
                .then(|| PacketReader::new(&packet.payload).read_i32().unwrap())
        })
        .await;
    let effect = peer
        .wait(0, "real restored effect publication", |packet| {
            if packet.id != play::clientbound::UPDATE_MOB_EFFECT {
                return None;
            }
            let effect =
                UpdateMobEffectS2C::decode(&mut PacketReader::new(&packet.payload)).unwrap();
            (effect.entity_id == entity && effect.effect_id == i32::from(haste.0)).then_some(effect)
        })
        .await;
    assert_eq!(effect.effect_amplifier, 1);
    // The real 20 Hz loop can only consume ticks during this elapsed
    // admitted session, allowing two ticks of sampling boundary slop.
    let elapsed_ticks = u32::try_from(connected_at.elapsed().as_millis().div_ceil(50))
        .unwrap()
        .saturating_add(2);
    let minimum = 12000_u32.saturating_sub(elapsed_ticks).max(1);
    assert!((i32::try_from(minimum).unwrap()..=12000).contains(&effect.effect_duration_ticks));
    peer.set_block(
        BlockPos::new(2, 70, 0),
        "minecraft:dirt",
        official.block_state_by_name("minecraft:dirt").unwrap(),
    )
    .await;
    assert!(live.stop().await > 0);
    drop(peer);
    let PersistRecord::Player(restored) = load(&storage, PersistKey::Player(saved.uuid)) else {
        panic!("restored save");
    };
    assert_eq!(restored.pos, SPAWN);
    assert_eq!(restored.rot, ZERO_ROT);
    assert_eq!(restored.slots, saved.slots);
    assert_eq!(restored.held_slot, saved.held_slot);
    assert_eq!(restored.gamemode, saved.gamemode);
    assert_eq!(
        (restored.allow_flight, restored.flying),
        (saved.allow_flight, saved.flying)
    );
    assert!(restored.save_gen.0 > saved.save_gen.0);
    assert_eq!(restored.effects.len(), 1);
    assert_eq!(
        (restored.effects[0].effect, restored.effects[0].amplifier),
        (haste, 1)
    );
    let elapsed_ticks = u32::try_from(connected_at.elapsed().as_millis().div_ceil(50))
        .unwrap()
        .saturating_add(2);
    let minimum = 12000_u32.saturating_sub(elapsed_ticks).max(1);
    assert!((minimum..=12000).contains(&restored.effects[0].remaining_ticks));
    // Independent fresh boot verifies the updated persisted position actually
    // remains admissible, instead of only surviving the first session.
    let (second, address) = LiveEngine::start(&storage, CASE).await;
    let mut again = Peer::connect(address, NAME).await;
    assert_eq!(
        join(&mut again).await,
        (DVec3::new(0.5, 65.0, 0.5), 0.0, 0.0)
    );
    assert!(second.stop().await > 0);
    drop(again);
}

fn bounded_count(value: i32, maximum: usize, field: &str) -> usize {
    let value = usize::try_from(value).expect("nonnegative wire count");
    assert!(value <= maximum, "{field} exceeds wire bound");
    value
}

fn skip_biomes(r: &mut PacketReader<'_>) {
    // Read only to advance to the requested block section. No biome/light
    // parity is claimed by this contract.
    let bits = r.read_u8().unwrap();
    if bits == 0 {
        bounded_count(r.read_varint().unwrap(), i32::MAX as usize, "biome ID");
        return;
    }
    assert!(bits <= 31);
    if (1..=3).contains(&bits) {
        let count = bounded_count(r.read_varint().unwrap(), 1usize << bits, "biome palette");
        assert!(count > 0);
        for _ in 0..count {
            bounded_count(r.read_varint().unwrap(), i32::MAX as usize, "biome ID");
        }
    }
    let words = 64_usize.div_ceil(64 / usize::from(bits));
    r.read_bytes(words * 8).unwrap();
}

/// Decode the target cell from the actual 777 chunk section with the shipped
/// validated palette reader. No disk state substitutes for wire evidence.
fn chunk_block(packet: &RawPacket, target: BlockPos) -> Option<BlockStateId> {
    use arrow_protocol::generated::blocks;
    use arrow_protocol::packets::chunk::{
        DEFAULT_MIN_Y, DEFAULT_SECTION_COUNT, MAX_CHUNK_SECTION_BUFFER_BYTES, block_section_index,
        global_block_state_bits,
    };
    use arrow_protocol::packets::play_s2c_world_blocks::{PaletteRules, PalettedPayload};

    if chunk_coords(packet) != Some((target.x.div_euclid(16), target.z.div_euclid(16))) {
        return None;
    }
    let mut r = PacketReader::new(&packet.payload);
    read_combined_chunk_coords(&mut r).unwrap();
    let target_section = usize::try_from((target.y - DEFAULT_MIN_Y).div_euclid(16)).unwrap();
    assert!(target_section < DEFAULT_SECTION_COUNT);
    for _ in 0..bounded_count(r.read_varint().unwrap(), 64, "heightmaps") {
        r.read_varint().unwrap();
        let words = bounded_count(r.read_varint().unwrap(), 4096, "heightmap words");
        r.read_bytes(words * 8).unwrap();
    }
    let len = bounded_count(
        r.read_varint().unwrap(),
        MAX_CHUNK_SECTION_BUFFER_BYTES,
        "section bytes",
    );
    let mut sections = PacketReader::new(r.read_bytes(len).unwrap());
    let rules = PaletteRules {
        cells: 4096,
        min_indirect: 4,
        max_indirect: 8,
        global_bits: global_block_state_bits(),
    };
    for section in 0..=target_section {
        assert!((0..=4096).contains(&sections.read_i16().unwrap()));
        assert!((0..=4096).contains(&sections.read_i16().unwrap()));
        let palette = PalettedPayload::read(&mut sections, rules, &|id| {
            blocks::block_state_info(id).is_some()
        })
        .unwrap();
        if section == target_section {
            let index = block_section_index(
                target.x.rem_euclid(16) as usize,
                target.y.rem_euclid(16) as usize,
                target.z.rem_euclid(16) as usize,
            );
            let packed = |bits: u8, words: &[u64]| {
                let width = usize::from(bits);
                let per_word = 64 / width;
                ((words[index / per_word] >> ((index % per_word) * width)) & ((1u64 << bits) - 1))
                    as usize
            };
            let id = match palette {
                PalettedPayload::Single(id) => id,
                PalettedPayload::Indirect {
                    bits,
                    palette,
                    words,
                } => palette[packed(bits, &words)],
                PalettedPayload::Global { bits, words } => {
                    i32::try_from(packed(bits, &words)).unwrap()
                }
            };
            return Some(BlockStateId(u32::try_from(id).unwrap()));
        }
        skip_biomes(&mut sections);
    }
    unreachable!("validated section reached")
}

fn seed_chunk(storage: &Scratch, record: arrow_engine::persist::ChunkDeltaRecord) {
    use arrow_engine::persist::WorldDeltaRecord;
    let world = world_key();
    let key = PersistKey::Chunk {
        world: world.clone(),
        chunk: record.chunk,
    };
    let generation = record.save_gen;
    let mut handle = PersistHandle::start(storage.world(), 8).unwrap();
    handle
        .try_submit(PersistCommand::SaveWorld {
            world,
            delta: WorldDeltaRecord::Chunk(record),
        })
        .unwrap();
    let report = clean_drain(&mut handle);
    assert_eq!(report.metrics.written, 1);
    assert!(
        matches!(report.events.as_slice(), [PersistEvent::Saved { key: actual, generation: g }]
        if *actual == key && *g == generation)
    );
}

// R417: this is specifically boot-input quarantine of an unsupported
// persisted BE entry, NOT a runtime chunk encoder failure injection. Unlike
// the earlier mixed single-chunk owner test, the healthy neighboring chunk
// must actually be delivered on TCP and then edited and durably saved.
#[tokio::test]
async fn t2_n3_single_chunk_quarantine_healthy_neighbor_persists() {
    const CASE: &str = "t2_n3_single_chunk_quarantine_healthy_neighbor_persists";
    const NAME: &str = "QuarantineOp";
    if run_child(CASE, NAME).await {
        return;
    }
    use arrow_engine::persist::ChunkDeltaRecord;
    let storage = Scratch::new();
    let official = OfficialData::load(generated_dir()).unwrap();
    let chest = official.block_state_by_name("minecraft:chest").unwrap();
    let air = official.block_state_by_name("minecraft:air").unwrap();
    let dirt = official.block_state_by_name("minecraft:dirt").unwrap();
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    assert!(official.block_requires_block_entity(chest));
    assert!(!official.block_requires_block_entity(dirt));
    // y=200 is above the base courtyard; the unsupported chest must not
    // be installed into this real chunk when its saved overlay is loaded.
    let bad = BlockPos::new(2, 200, 2);
    let healthy = BlockPos::new(17, 200, 1);
    let retained = BlockPos::new(18, 200, 1);
    let bad_chunk = bad.chunk_pos();
    let good_chunk = healthy.chunk_pos();
    assert_eq!(
        (bad_chunk, good_chunk),
        (ChunkPos::new(0, 0), ChunkPos::new(1, 0))
    );
    let bad_record = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: bad_chunk,
        save_gen: SaveGen(4),
        blocks: BTreeMap::from([(bad.local_pos().unwrap(), chest)]),
    };
    let good_record = ChunkDeltaRecord {
        schema_version: PERSIST_SCHEMA_VERSION,
        chunk: good_chunk,
        save_gen: SaveGen(5),
        blocks: BTreeMap::from([
            (healthy.local_pos().unwrap(), dirt),
            (retained.local_pos().unwrap(), dirt),
        ]),
    };
    seed_chunk(&storage, bad_record.clone());
    seed_chunk(&storage, good_record.clone());
    let PersistRecord::Chunk(actual_bad) = load(
        &storage,
        PersistKey::Chunk {
            world: world_key(),
            chunk: bad_chunk,
        },
    ) else {
        panic!("real bad overlay seed");
    };
    assert_eq!(actual_bad, bad_record);

    let (live, address) = LiveEngine::start(&storage, CASE).await;
    let mut peer = Peer::connect(address, NAME).await;
    assert_eq!(join(&mut peer).await.0, DVec3::new(0.5, 65.0, 0.5));
    assert_eq!(
        peer.wait(0, "actual quarantined input cell on wire", |p| chunk_block(
            p, bad
        ))
        .await,
        air
    );
    assert_eq!(
        peer.wait(
            0,
            "healthy neighboring saved cell on wire",
            |p| chunk_block(p, healthy)
        )
        .await,
        dirt
    );
    assert_eq!(
        peer.wait(0, "second retained cell on healthy neighbor wire", |p| {
            chunk_block(p, retained)
        })
        .await,
        dirt
    );
    peer.set_block(healthy, "minecraft:stone", stone).await;
    assert!(live.stop().await > 0);
    drop(peer);

    let PersistRecord::Chunk(after) = load(
        &storage,
        PersistKey::Chunk {
            world: world_key(),
            chunk: good_chunk,
        },
    ) else {
        panic!("healthy neighbor durable save");
    };
    assert!(after.save_gen.0 > good_record.save_gen.0);
    assert_eq!(
        after.blocks.get(&healthy.local_pos().unwrap()),
        Some(&stone)
    );
    assert_eq!(
        after.blocks.get(&retained.local_pos().unwrap()),
        Some(&dirt)
    );
    // A retained bad disk entry is not claimed to have been rewritten: this
    // tests the boot-input quarantine and unrelated healthy chunk durability.
}
