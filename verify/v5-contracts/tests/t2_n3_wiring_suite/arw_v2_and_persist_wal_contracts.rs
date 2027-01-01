//! Independent Batch C1 archive, persistence and OfficialData contracts.
//! Exercise actual public owners; no fabricated compressor, receipt or crash.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    io::{self, Cursor, Read, Seek, SeekFrom},
    ops::Range,
    path::Path,
    rc::Rc,
    sync::Arc,
};

use arrow_engine::official::OfficialData;
use arrow_game::types::BlockStateId;
use arrow_protocol::{
    framing::PacketFramer,
    packets::{ClientboundPacket, chunk::ChunkPacketData},
    types::PacketReader,
};
use arrow_world::{
    DATA_VERSION_26_3,
    arw::{
        container::crc32_ieee,
        v2::{
            ARW_V2_MAGIC, ArwContainerError, ArwV2ArchiveInput, ArwV2ChunkInput, ArwV2FileReader,
            BUCKET_ENTRY_LEN, BlockEntityInput, BucketGrid, CompactSection, GlobalPalettes,
            HEADER_LEN, NoneCompressor, RegionCoord, StreamCompressor, V2CodecId, ZlibCompressor,
            encode_archive,
        },
    },
    nbt::{TypedNbtCompound, TypedNbtList, TypedNbtValue},
    types::{BIOME_SECTION_VOLUME, SECTION_VOLUME, section_block_index},
    v5_chunk_wire::{V5ChunkSnapshot, encode_world_chunk_with_lighting},
};
use bytes::{Bytes, BytesMut};

#[derive(Clone, Default)]
struct IoLog {
    reads: Rc<RefCell<Vec<Range<u64>>>>,
    seeks: Rc<RefCell<Vec<u64>>>,
}
impl IoLog {
    fn clear(&self) {
        self.reads.borrow_mut().clear();
        self.seeks.borrow_mut().clear();
    }
    fn exact_reads(&self, expected: Range<u64>) {
        // Each interval is actual bytes returned, not merely requested size.
        let mut next = expected.start;
        for span in self.reads.borrow().iter() {
            assert_eq!(span.start, next, "noncontiguous or duplicate read {span:?}");
            assert!(
                span.end <= expected.end,
                "read crossed target extent {span:?}"
            );
            next = span.end;
        }
        assert_eq!(next, expected.end, "missing bytes in requested extent");
    }
}
struct CountedReader {
    inner: Cursor<Vec<u8>>,
    log: IoLog,
}
impl CountedReader {
    fn new(bytes: Vec<u8>, log: &IoLog) -> Self {
        Self {
            inner: Cursor::new(bytes),
            log: log.clone(),
        }
    }
}
impl Read for CountedReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let n = self.inner.read(output)?;
        if n != 0 {
            self.log.reads.borrow_mut().push(start..start + n as u64);
        }
        Ok(n)
    }
}
impl Seek for CountedReader {
    fn seek(&mut self, requested: SeekFrom) -> io::Result<u64> {
        let position = self.inner.seek(requested)?;
        self.log.seeks.borrow_mut().push(position);
        Ok(position)
    }
}

const REGION: RegionCoord = RegionCoord { rx: -1, rz: 2 };

fn chest_payload() -> TypedNbtCompound {
    let mut value = TypedNbtCompound::new();
    let _ = value.insert("id", TypedNbtValue::String("minecraft:chest".into()));
    // The local position lives in the packed record; equal canonical payloads
    // can therefore share the same NBT pool entry across separate chunks.
    let _ = value.insert("Items", TypedNbtValue::List(TypedNbtList::Compound(vec![])));
    let _ = value.insert("CustomName", TypedNbtValue::String("N3 chest".into()));
    // Explicit lossless bit witness, not a claim that vanilla chest uses it.
    let _ = value.insert("N3CodecBits", TypedNbtValue::FloatBits(0x7fc0_1234));
    value
}

fn bucket_fixture(grid: BucketGrid, wire_frame: Vec<u8>) -> ArwV2ArchiveInput {
    let make_chest = |cx, cz, wire_cache| {
        // Each chunk starts with distinct allocations of equal content; the
        // decoder must deduplicate bytes, not just reproduce input Arc IDs.
        let air = Arc::new(CompactSection::Uniform(0));
        let mut blocks = Box::new([1; SECTION_VOLUME]);
        blocks[section_block_index(2, 1, 3)] = 2;
        let dense = Arc::new(CompactSection::Dense(blocks));
        let mut block_sections = vec![air; 24];
        block_sections[1] = dense;
        ArwV2ChunkInput {
            cx,
            cz,
            block_sections,
            biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
            block_entities: vec![BlockEntityInput {
                x: 2,
                y: -47,
                z: 3,
                kind: "minecraft:chest".into(),
                nbt: chest_payload(),
            }],
            wire_cache,
        }
    };
    let width = i32::from(grid.bucket_width());
    let uniform_stone = Arc::new(CompactSection::Uniform(1));
    let uniform_air = Arc::new(CompactSection::Uniform(0));
    ArwV2ArchiveInput {
        region: REGION,
        grid,
        data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
        section_min_y: -4,
        section_count: 24,
        palettes: GlobalPalettes {
            blocks: vec![
                "minecraft:air".into(),
                "minecraft:stone".into(),
                "minecraft:chest[facing=north,type=single,waterlogged=false]".into(),
            ],
            biomes: vec!["minecraft:plains".into()],
        },
        // Deliberately unsorted input, target bucket 0,0 and distant 1,1.
        chunks: vec![
            ArwV2ChunkInput {
                cx: -32 + width,
                cz: 64 + width,
                block_sections: vec![uniform_stone; 24],
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: vec![],
                wire_cache: None,
            },
            make_chest(-31, 64, None),
            make_chest(-32, 64, None),
            // A genuine BE-free air chunk has an actual protocol frame.
            ArwV2ChunkInput {
                cx: -30,
                cz: 64,
                block_sections: vec![uniform_air; 24],
                biome_sections: vec![[0; BIOME_SECTION_VOLUME]; 24],
                block_entities: vec![],
                wire_cache: Some(wire_frame),
            },
        ],
    }
}

fn load_official() -> OfficialData {
    OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("verified official 26.3 assets required")
}

fn official_wire_inputs(official: &OfficialData) -> (BTreeMap<String, i32>, BTreeSet<u32>) {
    let registry = official
        .config_registries()
        .iter()
        .find(|registry| registry.registry_id.as_str() == "minecraft:worldgen/biome")
        .unwrap();
    let biomes = registry
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let index = i32::try_from(index).unwrap();
            assert_eq!(official.biome_by_name(entry.id.as_str()), Some(index));
            (entry.id.as_str().to_owned(), index)
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(biomes.len(), official.biome_registry_size());
    let states = (0..u32::try_from(official.state_count()).unwrap())
        .map(BlockStateId)
        .filter(|&state| official.block_requires_block_entity(state))
        .map(|state| state.0)
        .collect::<BTreeSet<_>>();
    assert_eq!(states.len(), 4743);
    (biomes, states)
}

fn assert_chunk_frame(frame: &Bytes, coord: (i32, i32)) {
    let mut bytes = BytesMut::from(frame.as_ref());
    let framer = PacketFramer::new();
    let packet = framer
        .try_decode_frame(&mut bytes)
        .unwrap()
        .expect("real chunk frame");
    assert!(bytes.is_empty());
    assert_eq!(packet.id, ChunkPacketData::PACKET_ID);
    let mut reader = PacketReader::new(&packet.payload);
    assert_eq!(
        (reader.read_i32().unwrap(), reader.read_i32().unwrap()),
        coord
    );
}

fn wire_air_snapshot(biomes: &BTreeMap<String, i32>) -> V5ChunkSnapshot {
    V5ChunkSnapshot {
        sections: vec![[BlockStateId::AIR.0; SECTION_VOLUME]; 24],
        biome_registry_id: biomes["minecraft:plains"],
        has_unsupported_block_entities: false,
    }
}

fn repair_header_crc(bytes: &mut [u8]) {
    let crc = crc32_ieee(&bytes[..92]);
    bytes[92..96].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn t2_arw_v2_partial_bucket_reads_share_compact_sections_and_typed_nbt() {
    let official = load_official();
    let (biomes, states) = official_wire_inputs(&official);
    let wire_coord = (-30, 64);
    let snapshots = BTreeMap::from([(wire_coord, wire_air_snapshot(&biomes))]);
    let frame =
        encode_world_chunk_with_lighting(&snapshots, wire_coord, &biomes, None, &states).unwrap();
    assert_chunk_frame(&frame, wire_coord);
    let wire_frame = frame.to_vec();
    let none = NoneCompressor;
    let zlib = ZlibCompressor::default();
    for (grid, codec) in [
        (BucketGrid::Grid4x4, &none as &dyn StreamCompressor),
        (BucketGrid::Grid8x8, &zlib as &dyn StreamCompressor),
    ] {
        // Real frame produced by the actual migrated wire encoder above.
        // ARW's independent wire stream retains its exact payload bytes.
        let input = bucket_fixture(grid, wire_frame.clone());
        let bytes = encode_archive(&input, codec).unwrap();
        assert_eq!(&bytes[..8], ARW_V2_MAGIC);
        let log = IoLog::default();
        let mut reader =
            ArwV2FileReader::open(CountedReader::new(bytes.clone(), &log), codec).unwrap();
        let header = reader.header().clone();
        assert_eq!(header.grid, grid);
        assert_eq!(header.region, REGION);
        assert_eq!(header.chunk_count, 4);
        assert_eq!(
            header.directory_offset(),
            HEADER_LEN as u64 + u64::from(header.metadata_len)
        );
        assert_eq!(
            usize::from(header.bucket_count),
            if grid == BucketGrid::Grid4x4 { 64 } else { 16 }
        );
        assert_eq!(header.file_len, bytes.len() as u64);
        assert_eq!(
            header.codec_id,
            if grid == BucketGrid::Grid4x4 {
                V2CodecId::None
            } else {
                V2CodecId::Zlib
            }
        );
        assert_eq!(header.dictionary_hash, [0; 32]);
        assert_eq!(reader.palettes(), &input.palettes);
        assert_eq!(
            reader.block_entity_kinds().kinds,
            vec!["minecraft:chest".to_owned()]
        );
        log.exact_reads(0..header.payload_offset());
        assert_eq!(*log.seeks.borrow(), [header.file_len, 0]);

        let target = *reader.directory().get(grid, 0, 0).unwrap();
        let distant = *reader.directory().get(grid, 1, 1).unwrap();
        assert!(target.has_terrain() && target.has_wire_cache());
        assert!(distant.has_terrain() && !distant.has_wire_cache());
        assert!(
            distant.terrain_offset >= target.wire_offset + u64::from(target.wire_compressed_len)
        );
        assert_eq!(target.terrain_offset, header.payload_offset());

        log.clear();
        let bucket = reader.read_bucket(0, 0).unwrap().unwrap();
        log.exact_reads(
            target.terrain_offset..target.terrain_offset + u64::from(target.terrain_compressed_len),
        );
        assert_eq!(*log.seeks.borrow(), [target.terrain_offset]);
        assert_eq!((bucket.bx, bucket.bz), (0, 0));
        assert_eq!(
            bucket
                .chunks
                .iter()
                .map(|c| (c.cx, c.cz))
                .collect::<Vec<_>>(),
            [(-32, 64), (-31, 64), (-30, 64)]
        );
        assert_eq!(bucket.section_pool.len(), 2);
        assert_eq!(bucket.nbt_pool.len(), 1);
        let first = &bucket.chunks[0];
        let second = &bucket.chunks[1];
        for chunk in [first, second] {
            assert_eq!(chunk.block_sections.len(), 24);
            assert_eq!(chunk.biome_sections, vec![[0; BIOME_SECTION_VOLUME]; 24]);
            assert!(matches!(
                chunk.block_sections[0].as_ref(),
                CompactSection::Uniform(0)
            ));
            assert!(Arc::ptr_eq(
                &chunk.block_sections[0],
                &chunk.block_sections[23]
            ));
            let CompactSection::Dense(dense) = chunk.block_sections[1].as_ref() else {
                panic!("dense section")
            };
            let mut expected = [1; SECTION_VOLUME];
            expected[section_block_index(2, 1, 3)] = 2;
            assert_eq!(dense.as_ref(), &expected);
            assert_eq!(chunk.block_entities.len(), 1);
            let be = chunk.block_entities[0];
            assert_eq!(
                (be.xz, be.x(), be.z(), be.y, be.kind_id),
                (0x23, 2, 3, -47, 0)
            );
            assert_eq!(
                bucket.nbt_pool[usize::try_from(be.nbt_index).unwrap()].as_ref(),
                &chest_payload()
            );
        }
        // The uniform stays a scalar and both independently allocated inputs
        // now share the same decoded Arc allocation for each equal section.
        assert!(Arc::ptr_eq(
            &first.block_sections[0],
            &second.block_sections[0]
        ));
        assert!(Arc::ptr_eq(
            &first.block_sections[1],
            &second.block_sections[1]
        ));
        assert_eq!(
            first.block_entities[0].nbt_index,
            second.block_entities[0].nbt_index
        );

        log.clear();
        let wire = reader.read_bucket_wire_cache(0, 0).unwrap().unwrap();
        log.exact_reads(
            target.wire_offset..target.wire_offset + u64::from(target.wire_compressed_len),
        );
        assert_eq!(*log.seeks.borrow(), [target.wire_offset]);
        assert_eq!(wire.len(), 3);
        assert_eq!(
            (wire[0].cx, wire[0].cz, wire[0].frame.as_ref()),
            (-32, 64, None)
        );
        assert_eq!(
            (wire[1].cx, wire[1].cz, wire[1].frame.as_ref()),
            (-31, 64, None)
        );
        assert_eq!(
            (wire[2].cx, wire[2].cz, wire[2].frame.as_ref()),
            (-30, 64, Some(&wire_frame))
        );
        log.clear();
        assert!(reader.read_bucket_wire_cache(1, 1).unwrap().is_none());
        assert!(reader.read_bucket(0, 1).unwrap().is_none());
        assert!(log.reads.borrow().is_empty() && log.seeks.borrow().is_empty());

        log.clear();
        let other = reader.read_bucket(1, 1).unwrap().unwrap();
        log.exact_reads(
            distant.terrain_offset
                ..distant.terrain_offset + u64::from(distant.terrain_compressed_len),
        );
        assert_eq!(*log.seeks.borrow(), [distant.terrain_offset]);
        assert_eq!(other.chunks.len(), 1);
        assert_eq!(
            (other.chunks[0].cx, other.chunks[0].cz),
            (
                -32 + i32::from(grid.bucket_width()),
                64 + i32::from(grid.bucket_width())
            )
        );
        assert!(matches!(
            other.chunks[0].block_sections[0].as_ref(),
            CompactSection::Uniform(1)
        ));

        // Identity-codec byte flip must reach raw CRC rather than compressed
        // decoder failure. A corrupt unrelated terrain bucket cannot block a
        // target-only wire read or healthy terrain read elsewhere.
        if grid == BucketGrid::Grid4x4 {
            let mut corrupt = bytes.clone();
            corrupt[target.terrain_offset as usize] ^= 1;
            let log = IoLog::default();
            let mut bad = ArwV2FileReader::open(CountedReader::new(corrupt, &log), codec).unwrap();
            log.clear();
            assert!(matches!(bad.read_bucket(0, 0), Err(ArwContainerError::Crc)));
            log.exact_reads(
                target.terrain_offset
                    ..target.terrain_offset + u64::from(target.terrain_compressed_len),
            );
            log.clear();
            assert_eq!(bad.read_bucket_wire_cache(0, 0).unwrap().unwrap(), wire);
            log.exact_reads(
                target.wire_offset..target.wire_offset + u64::from(target.wire_compressed_len),
            );
            log.clear();
            assert_eq!(bad.read_bucket(1, 1).unwrap().unwrap(), other);
            log.exact_reads(
                distant.terrain_offset
                    ..distant.terrain_offset + u64::from(distant.terrain_compressed_len),
            );

            let mut corrupt = bytes.clone();
            corrupt[0] ^= 1;
            repair_header_crc(&mut corrupt); // reach actual magic validation
            assert!(matches!(
                ArwV2FileReader::open(Cursor::new(corrupt), codec),
                Err(ArwContainerError::Invalid("v2 magic"))
            ));
            // Real ordinary provider and checksum-repaired invalid binding
            // headers. There is no actual ZstdDict provider in this batch;
            // never fabricate one using identity or Zlib compression.
            for (codec_tag, hash_byte) in [
                (V2CodecId::None, 1),
                (V2CodecId::ZstdDict, 0),
                (V2CodecId::ZstdDict, 1),
            ] {
                let mut incompatible = bytes.clone();
                incompatible[11] = codec_tag as u8;
                incompatible[56] = hash_byte;
                repair_header_crc(&mut incompatible);
                let log = IoLog::default();
                assert!(matches!(
                    ArwV2FileReader::open(CountedReader::new(incompatible, &log), codec),
                    Err(ArwContainerError::Codec)
                ));
                log.exact_reads(0..HEADER_LEN as u64);
            }

            let mut corrupt = bytes;
            let dir = usize::try_from(header.directory_offset()).unwrap();
            let end = dir + usize::from(header.bucket_count) * BUCKET_ENTRY_LEN;
            let invalid_offset = header.file_len + 1;
            corrupt[dir..dir + 8].copy_from_slice(&invalid_offset.to_le_bytes());
            let crc = crc32_ieee(&corrupt[dir..end]);
            corrupt[44..48].copy_from_slice(&crc.to_le_bytes());
            repair_header_crc(&mut corrupt); // both CRCs valid; extent is not.
            assert!(matches!(
                ArwV2FileReader::open(Cursor::new(corrupt), codec),
                Err(ArwContainerError::Invalid(_))
            ));
        }
    }
}

#[test]
fn t2_official_block_entity_setblock_and_wire_fail_closed() {
    use arrow_engine::{
        flow::{
            CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher,
            PostEventDelivery, PostEventHook, PreEventHook,
        },
        state::{
            entity::EntityStore,
            player::PlayerStore,
            shared::SharedStore,
            world::{Chunk, WorldState},
        },
    };
    use arrow_game::{
        change::{
            MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision,
            PreEventSpec, Precondition, RejectCode, StateOp,
        },
        types::{BlockPos, BlockRead, ChunkPos, EntityId},
    };

    struct NoDeclaredEvents;
    impl PreEventHook for NoDeclaredEvents {
        fn pre_event(
            &mut self,
            _: &PreEventSpec,
            _: Option<&PlannedTx>,
            _: FlowReadView<'_>,
        ) -> PreEventDecision {
            panic!("unexpected pre-event")
        }
    }
    impl PostEventHook for NoDeclaredEvents {
        fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
            panic!("unexpected post-event")
        }
    }
    let official = load_official();
    let (biomes, states) = official_wire_inputs(&official);
    let coord = (0, 0);
    let pos = BlockPos::new(1, -63, 1);
    let mut world = WorldState::new(1);
    world
        .insert_chunk(ChunkPos::new(0, 0), Chunk::filled(BlockStateId::AIR))
        .unwrap();
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(64);

    for (block, requires_be) in [
        ("minecraft:stone", false),
        ("minecraft:chest", true),
        ("minecraft:furnace", true),
        ("minecraft:hopper", true),
        ("minecraft:lantern", false),
        ("minecraft:air", false),
    ] {
        let state = official
            .block_state_by_name(block)
            .expect("real named official state");
        assert_eq!(official.block_requires_block_entity(state), requires_be);
        assert_eq!(states.contains(&state.0), requires_be);
        let old = world.block_state(pos).unwrap();
        assert_ne!(old, state);
        let before = world.revision();
        let before_overlay = world.dirty_chunk_deltas();
        let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
        plan.require(Precondition::BlockStateIs { pos, expected: old });
        plan.push(StateOp::SetBlock { pos, state }).unwrap();
        let outcome = {
            let mut executor = CommitExecutor::new_with_official(
                &mut world,
                &mut players,
                &mut entities,
                &mut shared,
                &mut dispatcher,
                &official,
            );
            FlowRunner::run(&mut executor, Ok(plan.build()), &mut NoDeclaredEvents)
        };
        if requires_be {
            let FlowOutcome::Rejected(reject) = outcome else {
                panic!("unbacked {block} must fail")
            };
            assert_eq!(reject.code, RejectCode::InvalidInput);
            assert_eq!(world.block_state(pos), Some(old));
            assert_eq!(world.revision(), before);
            assert_eq!(world.dirty_chunk_deltas(), before_overlay);
        } else {
            let FlowOutcome::Applied(applied) = outcome else {
                panic!("official {block} must apply")
            };
            assert!(applied.footprint().contains_block(pos));
            assert_eq!(world.block_state(pos), Some(state));
            assert_ne!(world.revision(), before);
        }

        // Independent real wire adapter; deliberately false unsupported-BE
        // flag cannot mask a state that the actual OfficialData set rejects.
        let mut snapshot = wire_air_snapshot(&biomes);
        snapshot.sections[0][section_block_index(1, 1, 1)] = state.0;
        let snapshots = BTreeMap::from([(coord, snapshot)]);
        let encoded = encode_world_chunk_with_lighting(&snapshots, coord, &biomes, None, &states);
        if requires_be {
            let error = encoded.unwrap_err();
            assert!(
                error.contains("unsupported block entity"),
                "{block}: {error}"
            );
        } else {
            assert_chunk_frame(&encoded.unwrap(), coord);
        }
    }

    // The legacy constructor must not silently allow even a valid non-BE
    // write when the immutable OfficialData owner was not supplied.
    let stone = official.block_state_by_name("minecraft:stone").unwrap();
    let before = world.revision();
    let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
    plan.push(StateOp::SetBlock { pos, state: stone }).unwrap();
    let outcome = {
        let mut executor = CommitExecutor::new(
            &mut world,
            &mut players,
            &mut entities,
            &mut shared,
            &mut dispatcher,
        );
        FlowRunner::run(&mut executor, Ok(plan.build()), &mut NoDeclaredEvents)
    };
    assert!(
        matches!(outcome,FlowOutcome::Rejected(reject) if reject.code==RejectCode::InvalidInput)
    );
    assert_eq!(world.revision(), before);
    assert_eq!(world.block_state(pos), Some(BlockStateId::AIR));
}

mod persistence_contracts {
    #[cfg(unix)]
    use super::crc32_ieee;
    use super::load_official;
    use arrow_engine::persist::{
        ChunkDeltaRecord, CoupledSaveOp, DropSaveRecord, PERSIST_SCHEMA_VERSION, PersistCommand,
        PersistError, PersistEvent, PersistHandle, PersistKey, PersistRecord, PersistWalConfig,
        PersistedDrop, PlayerSaveRecord, WorldDeltaRecord, WorldStorageKey,
    };
    use arrow_game::{
        item::ItemStack,
        types::{
            BlockStateId, ChunkPos, EntityGen, EntityId, EntityKey, GameMode, ItemId, LocalPos,
            Rotation, SaveGen, Vec3d,
        },
    };
    use arrow_world::DATA_VERSION_26_3;
    use arrow_world::arw::{
        container::{
            ArwArchiveInput, ArwChunkInput, ArwFlags, ChunkBiomeSectionInput,
            ChunkBlockSectionInput, ZlibCompressor, build_archive,
        },
        wal::{
            ArchiveMutationProfile, ArchiveWalValidator, BlockEntityNbtEncoding, RegionCoord,
            StdDirectorySync, WalError, WalSchemaBinding,
        },
    };
    #[cfg(unix)]
    use serde_json::Value;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::{
        collections::{BTreeMap, BTreeSet},
        fs::{self, File},
        io::Write,
        path::{Path, PathBuf},
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };
    use uuid::Uuid;

    const TIMEOUT: Duration = Duration::from_secs(15);
    const COORD: RegionCoord = RegionCoord { rx: 0, rz: 0 };
    const CHUNK: ChunkPos = ChunkPos::new(0, 0);
    const PLAYER: Uuid = Uuid::from_u128(0x0002_6327);

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("arrow-n3-persist-{}", Uuid::new_v4()));
            fs::create_dir(&path).expect("exclusive test storage directory");
            Self(path)
        }
        fn sub(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir(&path).unwrap();
            path
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.0) {
                eprintln!("temporary contract storage cleanup failed: {error}");
            }
        }
    }
    fn world() -> WorldStorageKey {
        WorldStorageKey::new("minecraft:overworld").unwrap()
    }
    fn chunk_key() -> PersistKey {
        PersistKey::Chunk {
            world: world(),
            chunk: CHUNK,
        }
    }
    fn drop_key() -> PersistKey {
        PersistKey::Drops { world: world() }
    }

    fn next_event(handle: &mut PersistHandle) -> PersistEvent {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(event) = handle.poll_event().expect("actual worker event channel") {
                return event;
            }
            assert!(
                Instant::now() < deadline,
                "real persist worker completion timed out"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn submit(handle: &mut PersistHandle, command: PersistCommand) -> PersistEvent {
        handle
            .try_submit(command)
            .expect("accept actual persistence command");
        next_event(handle)
    }
    fn close(handle: &mut PersistHandle) {
        let report = handle
            .shutdown_and_drain(TIMEOUT)
            .expect("join actual worker");
        assert_eq!(report.metrics.pending_commands, 0);
        assert_eq!(report.metrics.failed, 0);
    }

    fn player(save_gen: u64, item: ItemId, count: u16) -> PlayerSaveRecord {
        PlayerSaveRecord {
            cursor_item: None,
            schema_version: PERSIST_SCHEMA_VERSION,
            uuid: PLAYER,
            save_gen: SaveGen(save_gen),
            pos: Vec3d::new(0.5, 65.0, 0.5),
            rot: Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            gamemode: GameMode::Survival,
            allow_flight: false,
            flying: false,
            held_slot: 0,
            slots: BTreeMap::from([(0, ItemStack::new(item, count))]),
            effects: vec![],
        }
    }
    fn drops(save_gen: u64, item: ItemId, count: u16) -> DropSaveRecord {
        let drops = if count == 0 {
            vec![]
        } else {
            vec![PersistedDrop {
                entity: EntityKey {
                    id: EntityId(10),
                    r#gen: EntityGen(3),
                },
                pos: Vec3d::new(1.5, 65.0, 1.5),
                velocity: Vec3d::new(0.0, 0.0, 0.0),
                item: ItemStack::new(item, count),
                age_ticks: 2,
                pickup_delay_ticks: 10,
                pickup_owner: None,
                infinite_age: false,
            }]
        };
        DropSaveRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            save_gen: SaveGen(save_gen),
            drops,
        }
    }
    fn chunk(
        save_gen: u64,
        edits: impl IntoIterator<Item = (LocalPos, BlockStateId)>,
    ) -> ChunkDeltaRecord {
        ChunkDeltaRecord {
            schema_version: PERSIST_SCHEMA_VERSION,
            chunk: CHUNK,
            save_gen: SaveGen(save_gen),
            blocks: edits.into_iter().collect(),
        }
    }
    fn coupled_ops(
        player: &PlayerSaveRecord,
        chunk: &ChunkDeltaRecord,
        drops: &DropSaveRecord,
    ) -> Vec<CoupledSaveOp> {
        vec![
            CoupledSaveOp::Player(player.clone()),
            CoupledSaveOp::Chunk {
                world: world(),
                record: chunk.clone(),
            },
            CoupledSaveOp::Drops {
                world: world(),
                record: drops.clone(),
            },
        ]
    }
    #[cfg(unix)]
    fn generations(save_gen: SaveGen) -> Vec<(PersistKey, SaveGen)> {
        vec![
            (PersistKey::Player(PLAYER), save_gen),
            (chunk_key(), save_gen),
            (drop_key(), save_gen),
        ]
    }
    fn expect_saved(
        handle: &mut PersistHandle,
        command: PersistCommand,
        key: PersistKey,
        generation: SaveGen,
    ) {
        let event = submit(handle, command);
        assert!(
            matches!(&event,PersistEvent::Saved {key:actual,generation:actual_gen}
            if *actual==key && *actual_gen==generation),
            "{event:?}"
        );
    }
    #[cfg(unix)]
    fn expect_coupled(
        handle: &mut PersistHandle,
        tx_id: u64,
        ops: Vec<CoupledSaveOp>,
        generation: SaveGen,
    ) {
        let event = submit(handle, PersistCommand::SaveCoupled { tx_id, ops });
        let PersistEvent::CoupledSaved {
            tx_id: actual,
            generations: actual_gens,
        } = event
        else {
            panic!("expected actual coupled receipt: {event:?}");
        };
        assert_eq!(actual, tx_id);
        assert_eq!(actual_gens, generations(generation));
    }
    fn load(handle: &mut PersistHandle, key: PersistKey) -> PersistRecord {
        match submit(handle, PersistCommand::Load(key.clone())) {
            PersistEvent::Loaded {
                key: actual,
                record: Some(record),
            } => {
                assert_eq!(actual, key);
                record
            }
            other => panic!("expected real record {key:?}: {other:?}"),
        }
    }
    fn assert_all(
        handle: &mut PersistHandle,
        p: &PlayerSaveRecord,
        c: &ChunkDeltaRecord,
        d: &DropSaveRecord,
    ) {
        let PersistRecord::Player(actual_player) = load(handle, PersistKey::Player(PLAYER)) else {
            panic!("player record")
        };
        let PersistRecord::Chunk(actual_chunk) = load(handle, chunk_key()) else {
            panic!("chunk record")
        };
        let PersistRecord::Drops(actual_drops) = load(handle, drop_key()) else {
            panic!("drop record")
        };
        assert_eq!(&actual_player, p);
        assert_eq!(&actual_chunk, c);
        assert_eq!(&actual_drops, d);
        // Actual loaded player + drop inventory conservation, not just an
        // assertion over the input fixture or the journal itself.
        let total = actual_player
            .slots
            .values()
            .map(|item| u32::from(item.count))
            .sum::<u32>()
            + actual_drops
                .drops
                .iter()
                .map(|drop| u32::from(drop.item.count))
                .sum::<u32>();
        assert_eq!(total, 10);
    }
    fn targets(root: &Path) -> [Vec<u8>; 3] {
        let world_dir = root.join("worlds").join(hex::encode(world().as_str()));
        [
            fs::read(root.join("players").join(format!("{PLAYER}.json"))).unwrap(),
            fs::read(world_dir.join("chunks/0_0.json")).unwrap(),
            fs::read(world_dir.join("drops.json")).unwrap(),
        ]
    }
    fn seed_old(root: &Path, p: &PlayerSaveRecord, c: &ChunkDeltaRecord, d: &DropSaveRecord) {
        let mut handle = PersistHandle::open(root, 8).unwrap();
        expect_saved(
            &mut handle,
            PersistCommand::SavePlayer(p.clone()),
            PersistKey::Player(PLAYER),
            p.save_gen,
        );
        expect_saved(
            &mut handle,
            PersistCommand::SaveWorld {
                world: world(),
                delta: WorldDeltaRecord::Chunk(c.clone()),
            },
            chunk_key(),
            c.save_gen,
        );
        expect_saved(
            &mut handle,
            PersistCommand::SaveWorld {
                world: world(),
                delta: WorldDeltaRecord::Drops(d.clone()),
            },
            drop_key(),
            d.save_gen,
        );
        assert_all(&mut handle, p, c, d);
        close(&mut handle);
    }

    // Independent exact on-disk cut fixture from R428 documented actual
    // ARWCPW01 format and production CoupledSaveOp serde. The production
    // worker parses/replays these bytes on reopen. This is NOT a process
    // kill or a claim these fixture bytes came from a production writer.
    #[cfg(unix)]
    fn frame(tx: u64, ops: Vec<CoupledSaveOp>, wal: Option<Value>) -> Vec<u8> {
        let mut bytes = b"ARWCPW01".to_vec();
        bytes.extend_from_slice(&tx.to_le_bytes());
        bytes.extend_from_slice(&u32::try_from(ops.len()).unwrap().to_le_bytes());
        for (index, op) in ops.into_iter().enumerate() {
            let binding = if matches!(&op, CoupledSaveOp::Chunk { .. }) {
                wal.clone().unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            let payload = serde_json::to_vec(&json!({"op":op,"wal":binding})).unwrap();
            bytes.push(b'E');
            bytes.extend_from_slice(&u32::try_from(index).unwrap().to_le_bytes());
            bytes.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
            bytes.extend_from_slice(&crc32_ieee(&payload).to_le_bytes());
            bytes.extend_from_slice(&payload);
        }
        let checksum = crc32_ieee(&bytes);
        bytes.extend_from_slice(b"COMMIT01");
        bytes.extend_from_slice(&tx.to_le_bytes());
        bytes.extend_from_slice(&checksum.to_le_bytes());
        bytes
    }
    #[cfg(unix)]
    fn write_cut(root: &Path, bytes: &[u8]) {
        use arrow_world::arw::wal::DirectorySync;
        let mut file = File::create(root.join("coupled.wal")).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        StdDirectorySync.sync_dir(root).unwrap();
    }

    struct RegionFixture {
        base: PathBuf,
        schema: WalSchemaBinding,
        validator: Arc<ArchiveWalValidator>,
        #[cfg(unix)]
        item: ItemId,
        #[cfg(unix)]
        stone: BlockStateId,
        #[cfg(unix)]
        dirt: BlockStateId,
    }
    impl RegionFixture {
        fn new(root: &Path) -> Self {
            let official = load_official();
            #[cfg(unix)]
            let item = official.item_by_name("minecraft:stone").unwrap();
            #[cfg(unix)]
            let stone = official.block_state_by_name("minecraft:stone").unwrap();
            #[cfg(unix)]
            let dirt = official.block_state_by_name("minecraft:dirt").unwrap();
            let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED")
                .map_or_else(|| workspace.join("generated"), PathBuf::from);
            let reports = std::env::var_os("ARROW_REPORTS_DIR")
                .map_or_else(|| generated.join("reports"), PathBuf::from);
            let palette_hash: [u8; 32] =
                Sha256::digest(fs::read(reports.join("blocks.json")).unwrap()).into();
            assert_eq!(
                hex::encode(palette_hash),
                "7a0de8aaf7b04d00c40b8ffdc4cfe75184cff2e821d336a020573201867105a4"
            );
            let schema = WalSchemaBinding {
                data_version: u32::try_from(DATA_VERSION_26_3).unwrap(),
                palette_hash,
            };
            assert_eq!(
                official.block_state_by_name("minecraft:air"),
                Some(BlockStateId::AIR)
            );
            assert!(official.biome_id("minecraft:plains").is_some());
            let source: [u8;32] = Sha256::digest(serde_json::to_vec(&json!({
                "schema":hex::encode(palette_hash),"fixture":"N3 integrated WAL air chunk",
                "chunk":[0,0],"sections":24,"section_min_y":-4,"block":"minecraft:air","biome":"minecraft:plains",
            })).unwrap()).into();
            let archive = ArwArchiveInput {
                flags: ArwFlags::SHARDED_REGION | ArwFlags::HAS_SOURCE_FINGERPRINT,
                data_version: DATA_VERSION_26_3,
                section_min_y: -4,
                section_count: 24,
                source_fingerprint: source,
                chunks: vec![ArwChunkInput {
                    cx: 0,
                    cz: 0,
                    block_palette: vec!["minecraft:air".into()],
                    block_sections: (0..24)
                        .map(|_| ChunkBlockSectionInput::Uniform(0))
                        .collect(),
                    biome_palette: vec!["minecraft:plains".into()],
                    biome_sections: (0..24)
                        .map(|_| ChunkBiomeSectionInput::Uniform(0))
                        .collect(),
                    block_entities: vec![],
                    light_payload: None,
                    wire_payload: None,
                }],
                display_scene_bytes: None,
            };
            let codec = Arc::new(ZlibCompressor::default());
            let (bytes, _) = build_archive(&archive, codec.as_ref())
                .expect("real validated-format base archive");
            let base = root.join("base.arw");
            let mut file = File::create(&base).unwrap();
            file.write_all(&bytes).unwrap();
            file.sync_all().unwrap();
            let validator = Arc::new(
                ArchiveWalValidator::new(
                    codec,
                    source,
                    BTreeSet::from(["minecraft:plains".into()]),
                    BlockEntityNbtEncoding::NamedFull,
                    ArchiveMutationProfile::ArwChunkAndDisplayScene,
                )
                .unwrap(),
            );
            Self {
                base,
                schema,
                validator,
                #[cfg(unix)]
                item,
                #[cfg(unix)]
                stone,
                #[cfg(unix)]
                dirt,
            }
        }
        fn config(&self, schema: WalSchemaBinding) -> PersistWalConfig {
            PersistWalConfig {
                schema,
                validator: self.validator.clone(),
                durability: Arc::new(StdDirectorySync),
                initial_regions: BTreeMap::from([((world(), COORD), self.base.clone())]),
            }
        }
    }

    #[test]
    fn t2_persist_arwwal02_coupled_intent_replay_compaction_and_schema_guard() {
        let temp = TempRoot::new();
        let fixture = RegionFixture::new(&temp.0);
        let root = temp.sub("storage");
        #[cfg(not(unix))]
        {
            // No invented Windows directory barrier; the actual new API
            // must refuse before publication under StdDirectorySync.
            assert!(matches!(
                PersistHandle::open_with_wal(&root, 8, fixture.config(fixture.schema)),
                Err(PersistError::Wal(WalError::DurabilityUnavailable(_)))
            ));
            assert!(!root.join("coupled.wal").exists());
        }
        #[cfg(unix)]
        {
            use arrow_world::arw::{
                container::ArwReader,
                wal::{WalOp, open_region_v2},
            };
            let a = LocalPos::new(1, 64, 1).unwrap();
            let b = LocalPos::new(2, 64, 1).unwrap();
            let c = LocalPos::new(3, 64, 1).unwrap();
            let old = chunk(1, [(a, fixture.stone)]);
            let c2 = chunk(2, [(a, fixture.stone), (b, fixture.dirt)]);
            let p2 = player(2, fixture.item, 10);
            let d2 = drops(2, fixture.item, 0);
            let mut handle =
                PersistHandle::open_with_wal(&root, 8, fixture.config(fixture.schema)).unwrap();
            expect_saved(
                &mut handle,
                PersistCommand::SaveWorld {
                    world: world(),
                    delta: WorldDeltaRecord::Chunk(old),
                },
                chunk_key(),
                SaveGen(1),
            );
            expect_coupled(&mut handle, 2, coupled_ops(&p2, &c2, &d2), SaveGen(2));
            assert_all(&mut handle, &p2, &c2, &d2);
            close(&mut handle); // real join, intentionally NO compaction; not a kill
            let dir = root
                .join("worlds")
                .join(hex::encode(world().as_str()))
                .join("region_wal");
            let (writer, report) = open_region_v2(
                &dir,
                COORD,
                fixture.schema,
                fixture.validator.clone(),
                Arc::new(StdDirectorySync),
            )
            .unwrap();
            assert_eq!(report.last_seq, 2);
            assert_eq!(writer.overlay().pending_edit_count, 2);
            assert!(
                writer
                    .overlay()
                    .ordered_records
                    .iter()
                    .all(|r| matches!(&r.op, WalOp::SetBlockIdBatch { .. }))
            );
            assert_eq!(
                writer.overlay().block_id_edits[&(0, 0)],
                BTreeMap::from([
                    ((a.x, a.y, a.z), fixture.stone.0),
                    ((b.x, b.y, b.z), fixture.dirt.0)
                ])
            );
            let generation = writer.generation();
            let seq = writer.last_seq() + 1;
            let old_path = writer.active_wal_path().to_owned();
            let old_bytes = fs::read(&old_path).unwrap();
            assert_eq!(&old_bytes[..8], b"ARWWAL02");
            drop(writer);

            let mut different = fixture.schema;
            different.palette_hash[0] ^= 1;
            assert!(matches!(
                PersistHandle::open_with_wal(&root, 8, fixture.config(different)),
                Err(PersistError::Wal(WalError::SchemaUpgradeRequiresCompaction))
            ));
            assert_eq!(fs::read(&old_path).unwrap(), old_bytes);

            // Actual physical cut modeled after durable COMMIT01 and BEFORE
            // target snapshots/region append. Exact real seq/gen/schema from
            // the just-observed physical writer; no guessed receipt.
            let p3 = player(3, fixture.item, 6);
            let d3 = drops(3, fixture.item, 4);
            let c3 = chunk(
                3,
                [(a, fixture.stone), (b, fixture.dirt), (c, fixture.stone)],
            );
            let before = targets(&root);
            let bytes = frame(
                3,
                coupled_ops(&p3, &c3, &d3),
                Some(json!({
                    "schema":fixture.schema,"generation":generation,"seq":seq
                })),
            );
            write_cut(&root, &bytes);
            assert_eq!(targets(&root), before);
            assert_eq!(fs::read(&old_path).unwrap(), old_bytes);
            let mut handle =
                PersistHandle::open_with_wal(&root, 8, fixture.config(fixture.schema)).unwrap();
            assert_eq!(
                handle.list_chunk_deltas().unwrap().as_slice(),
                std::slice::from_ref(&c3)
            );
            assert_all(&mut handle, &p3, &c3, &d3);
            assert_eq!(fs::metadata(root.join("coupled.wal")).unwrap().len(), 0);
            let committed_wal = fs::read(&old_path).unwrap();
            assert!(committed_wal.len() > old_bytes.len());
            let event = submit(
                &mut handle,
                PersistCommand::CompactRegionWal {
                    world: world(),
                    region: COORD,
                },
            );
            assert!(
                matches!(&event,PersistEvent::RegionWalCompacted {world:actual,region}
                if *actual==world() && *region==COORD),
                "{event:?}"
            );
            close(&mut handle);

            let (writer, report) = open_region_v2(
                &dir,
                COORD,
                fixture.schema,
                fixture.validator.clone(),
                Arc::new(StdDirectorySync),
            )
            .unwrap();
            assert_eq!(writer.generation(), generation + 1);
            assert_ne!(writer.active_wal_path(), old_path.as_path());
            assert_eq!(report.last_seq, seq);
            assert_eq!(report.compacted_through_seq, seq);
            assert_eq!(writer.overlay().pending_edit_count, 0);
            assert_eq!(fs::read(&old_path).unwrap(), committed_wal);
            // Independently decode the actual compacted immutable base and
            // inspect the exact edited cells, not just a rotated filename.
            let bytes = fs::read(writer.active_base_path()).unwrap();
            let codec = ZlibCompressor::default();
            let archive = ArwReader::new(&bytes, &codec)
                .unwrap()
                .read_full_archive()
                .unwrap()
                .into_input()
                .unwrap();
            let stored = archive
                .chunks
                .iter()
                .find(|chunk| chunk.cx == 0 && chunk.cz == 0)
                .unwrap();
            for (pos, name) in [
                (a, "minecraft:stone"),
                (b, "minecraft:dirt"),
                (c, "minecraft:stone"),
            ] {
                let y = usize::try_from(i32::from(pos.y) + 64).unwrap();
                let index = arrow_world::types::section_block_index(
                    usize::from(pos.x),
                    y % 16,
                    usize::from(pos.z),
                );
                let palette = match &stored.block_sections[y / 16] {
                    ChunkBlockSectionInput::Uniform(id) => *id,
                    ChunkBlockSectionInput::Dense(blocks) => blocks[index],
                };
                assert_eq!(stored.block_palette[palette], name);
            }
            drop(writer);
            let mut reopened =
                PersistHandle::open_with_wal(&root, 8, fixture.config(fixture.schema)).unwrap();
            assert_all(&mut reopened, &p3, &c3, &d3);
            close(&mut reopened);
        }
    }

    #[test]
    fn t2_coupled_journal_uncommitted_and_corrupt_cut_no_partial_items() {
        let temp = TempRoot::new();
        let official = load_official();
        let item = official.item_by_name("minecraft:stone").unwrap();
        let stone = official.block_state_by_name("minecraft:stone").unwrap();
        let dirt = official.block_state_by_name("minecraft:dirt").unwrap();
        let pos = LocalPos::new(1, 64, 1).unwrap();
        let p1 = player(1, item, 10);
        let d1 = drops(1, item, 0);
        let c1 = chunk(1, [(pos, stone)]);
        let p2 = player(2, item, 6);
        let d2 = drops(2, item, 4);
        let c2 = chunk(2, [(pos, dirt)]);
        let root = temp.sub("uncommitted");
        seed_old(&root, &p1, &c1, &d1);
        let before = targets(&root);

        #[cfg(not(unix))]
        {
            let mut handle = PersistHandle::open(&root, 8).unwrap();
            let event = submit(
                &mut handle,
                PersistCommand::SaveCoupled {
                    tx_id: 2,
                    ops: coupled_ops(&p2, &c2, &d2),
                },
            );
            assert!(matches!(
                event,
                PersistEvent::Failed {
                    command: PersistCommand::SaveCoupled { tx_id: 2, .. },
                    error: PersistError::Wal(WalError::DurabilityUnavailable(_)),
                    ..
                }
            ));
            assert_eq!(targets(&root), before);
            assert!(!root.join("coupled.wal").exists());
            assert!(matches!(
                handle.shutdown_and_drain(TIMEOUT),
                Err(PersistError::ShutdownFailed(_))
            ));
        }
        #[cfg(unix)]
        {
            let valid = frame(2, coupled_ops(&p2, &c2, &d2), None);
            // Two complete entries and a truncated final payload, no valid
            // COMMIT01. A deterministic simulated mid-write disk cut.
            write_cut(&root, &valid[..valid.len() - 25]);
            let mut recovered = PersistHandle::open(&root, 8).unwrap();
            assert_all(&mut recovered, &p1, &c1, &d1);
            assert_eq!(targets(&root), before);
            assert_eq!(fs::metadata(root.join("coupled.wal")).unwrap().len(), 0);
            // Same genuine worker now performs normal SaveCoupled; positive
            // contrast prevents a vacuous implementation that drops all saves.
            expect_coupled(&mut recovered, 2, coupled_ops(&p2, &c2, &d2), SaveGen(2));
            assert_all(&mut recovered, &p2, &c2, &d2);
            close(&mut recovered);

            let corrupt_root = temp.sub("committed-corrupt");
            seed_old(&corrupt_root, &p1, &c1, &d1);
            let before = targets(&corrupt_root);
            let mut corrupt = valid;
            // Complete recognizable COMMIT01, but invalid aggregate CRC: fail
            // closed before modifying any target; don't silently discard.
            *corrupt.last_mut().unwrap() ^= 1;
            write_cut(&corrupt_root, &corrupt);
            assert!(matches!(
                PersistHandle::open(&corrupt_root, 8),
                Err(PersistError::InvalidRecord(_))
            ));
            assert_eq!(targets(&corrupt_root), before);
            assert_eq!(fs::read(corrupt_root.join("coupled.wal")).unwrap(), corrupt);
        }
    }
}
