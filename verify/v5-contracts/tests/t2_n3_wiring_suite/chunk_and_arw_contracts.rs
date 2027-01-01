//! Independent N3-1 contracts against the actual chunk, NBT and ARW owners.
//! No private state access, synthetic commit receipts, or permissive adapters.

use std::{num::NonZeroU64, path::Path, ptr};

use arrow_engine::{
    flow::{
        CommitExecutor, FlowOutcome, FlowReadView, FlowRunner, PostCommitDispatcher,
        PostEventDelivery, PostEventHook, PreEventHook,
    },
    official::OfficialData,
    state::{
        entity::EntityStore,
        player::PlayerStore,
        shared::SharedStore,
        world::{
            BackgroundCompletion, BackgroundKind, BackgroundRequest, Chunk, ChunkSection,
            SECTION_COUNT, SECTION_VOLUME, WorldState,
        },
    },
};
use arrow_game::{
    change::{
        MutationCause, PlannedTx, PlannedTxBuilder, PostEventSpec, PreEventDecision, PreEventSpec,
        Precondition, StateOp,
    },
    types::{BlockPos, BlockRead, BlockStateId, ChunkPos, EntityId},
};
use arrow_protocol::{
    PacketReader,
    nbt::{decode_network_compound, encode_named_compound},
};
use arrow_world::{
    arw::section_codec::{
        DecodedSectionCompact, SectionCodecError, SectionMode, decode_section,
        decode_section_checked, decode_section_compact, encode_section_best,
        encode_section_with_mode, inspect_section_mode,
    },
    nbt::{
        MAX_NBT_DEPTH, MAX_NBT_ELEMENTS, TypedNbtCompound, TypedNbtError, TypedNbtList,
        TypedNbtValue,
    },
};
use bytes::BytesMut;
use serde_json::json;

struct NoDeclaredEvents;
impl PreEventHook for NoDeclaredEvents {
    fn pre_event(
        &mut self,
        _: &PreEventSpec,
        _: Option<&PlannedTx>,
        _: FlowReadView<'_>,
    ) -> PreEventDecision {
        panic!("unexpected pre-event for structural chunk edits")
    }
}
impl PostEventHook for NoDeclaredEvents {
    fn post_event(&mut self, _: &PostEventSpec, _: FlowReadView<'_>) -> PostEventDelivery {
        panic!("unexpected post-event for structural chunk edits")
    }
}

fn edit_one_section(world: &mut WorldState, states: &[BlockStateId], official: &OfficialData) {
    let mut players = PlayerStore::new();
    let mut entities = EntityStore::new(EntityId(1));
    let mut shared = SharedStore::new();
    let mut dispatcher = PostCommitDispatcher::new(4096);
    let mut plan = PlannedTxBuilder::new(MutationCause::Tick);
    for (index, &state) in states.iter().enumerate() {
        let pos = BlockPos {
            x: (index % 16) as i32,
            y: -64 + (index / 256) as i32,
            z: ((index / 16) % 16) as i32,
        };
        let expected = world.block_state(pos).expect("loaded section preimage");
        assert_ne!(state, expected);
        plan.require(Precondition::BlockStateIs { pos, expected });
        plan.push(StateOp::SetBlock { pos, state })
            .expect("valid block operation");
    }
    world.begin_tick();
    let mut executor = CommitExecutor::new_with_official(
        world,
        &mut players,
        &mut entities,
        &mut shared,
        &mut dispatcher,
        official,
    );
    let FlowOutcome::Applied(applied) =
        FlowRunner::run(&mut executor, Ok(plan.build()), &mut NoDeclaredEvents)
    else {
        panic!("actual owner must commit all section edits")
    };
    assert_eq!(applied.footprint().blocks().len(), states.len());
    drop(executor);
    assert_eq!(world.metrics().sections_cloned_tick, 1);
    assert_eq!(world.metrics().blocks_changed_tick, states.len());
}

fn assert_section(section: &ChunkSection, states: &[BlockStateId]) {
    for index in 0..SECTION_VOLUME {
        assert_eq!(
            section.get(index),
            states.get(index).copied().unwrap_or(BlockStateId::AIR)
        );
    }
    let expected: [u32; SECTION_VOLUME] =
        std::array::from_fn(|index| states.get(index).copied().unwrap_or(BlockStateId::AIR).0);
    assert_eq!(section.to_dense_u32(), expected);
}

#[test]
fn t2_chunk_compaction_shared_air_and_palette_threshold() {
    let air = BlockStateId::AIR;
    let empty = Chunk::filled(air);
    assert!(empty.heap_bytes() <= 4096);
    for index in 0..SECTION_COUNT {
        let section = empty.section(index).unwrap();
        assert_eq!(section.is_uniform(), Some(air));
        assert_eq!(section.palette_len(), 1);
        assert_section(section, &[]);
    }

    let mut world = WorldState::new_with_incarnation(4, NonZeroU64::MIN);
    let center = ChunkPos::new(0, 0);
    let adjacent = ChunkPos::new(1, 0);
    for pos in [center, adjacent] {
        let chunk = Chunk::filled_shared(world.shared_air_section());
        for index in 0..SECTION_COUNT {
            // The public section accessor returns &ChunkSection, not &Arc<_>.
            // Comparing the pointee address proves actual shared allocation.
            assert!(ptr::eq(
                chunk.section(index).unwrap(),
                world.shared_air_section().as_ref()
            ));
        }
        world.insert_chunk(pos, chunk).unwrap();
    }
    let snapshot = match world.request_background(center, BackgroundKind::Encode) {
        BackgroundRequest::Started(job) => job,
        other => panic!("expected actual background snapshot: {other:?}"),
    };

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official = OfficialData::load_from_env_or_root(root).expect("pinned official data");
    // Real distinct, registered, non-BE states accepted by the production owner.
    let states: Vec<_> = (0..u32::try_from(official.state_count()).unwrap())
        .map(BlockStateId)
        .filter(|id| {
            *id != air
                && official.block_state_properties(*id).is_some()
                && !official.block_requires_block_entity(*id)
        })
        .take(755)
        .collect();
    assert_eq!(states.len(), 755);

    // Air + 255 unique states is exactly the local-palette boundary.
    edit_one_section(&mut world, &states[..255], &official);
    let palette = world.chunk(center).unwrap().section(0).unwrap();
    assert_eq!(palette.is_uniform(), None);
    assert_eq!(palette.palette_len(), 256);
    assert!(palette.heap_bytes() < SECTION_VOLUME * std::mem::size_of::<BlockStateId>());
    assert_section(palette, &states[..255]);
    let old = &snapshot.snapshots()[0].1;
    assert_section(old.section(0).unwrap(), &[]);
    assert!(!ptr::eq(palette, old.section(0).unwrap()));
    assert_eq!(world.metrics().stale_arc_snapshots, 1);
    assert_eq!(
        world.finish_background(*snapshot).unwrap(),
        BackgroundCompletion::Completed {
            current: false,
            refresh_required: true
        }
    );

    // A new tick replaces 500 cells in a single section, crossing into Direct.
    let palette_snapshot = match world.request_background(center, BackgroundKind::Encode) {
        BackgroundRequest::Started(job) => job,
        other => panic!("expected retained palette snapshot: {other:?}"),
    };
    edit_one_section(&mut world, &states[255..], &official);
    let chunk = world.chunk(center).unwrap();
    let direct = chunk.section(0).unwrap();
    assert_eq!(direct.is_uniform(), None);
    // R416 owned-buffer accounting, not a claim of allocator RSS.
    assert_eq!(
        direct.heap_bytes(),
        SECTION_VOLUME * std::mem::size_of::<BlockStateId>()
    );
    assert_section(direct, &states[255..]);
    assert_section(
        palette_snapshot.snapshots()[0].1.section(0).unwrap(),
        &states[..255],
    );
    assert_eq!(world.metrics().stale_arc_snapshots, 1);
    assert!(ptr::eq(
        chunk.section(1).unwrap(),
        world.shared_air_section().as_ref()
    ));
    assert!(ptr::eq(
        world.chunk(adjacent).unwrap().section(0).unwrap(),
        world.shared_air_section().as_ref()
    ));
    assert_eq!(
        world.finish_background(*palette_snapshot).unwrap(),
        BackgroundCompletion::Completed {
            current: false,
            refresh_required: true
        }
    );
    assert_eq!(world.metrics().stale_arc_snapshots, 0);

    // Independent dense-input compaction: all 4,096 cells reconstructed.
    let uniform = ChunkSection::from_blocks(Box::new([states[0]; SECTION_VOLUME]));
    assert_eq!(uniform.is_uniform(), Some(states[0]));
    assert_eq!(uniform.palette_len(), 1);
    assert_eq!(uniform.to_dense_u32(), [states[0].0; SECTION_VOLUME]);
    let dense: [BlockStateId; SECTION_VOLUME] = std::array::from_fn(|i| states[i % 256]);
    let expected = dense.map(|id| id.0);
    let compact = ChunkSection::from_blocks(Box::new(dense));
    assert_eq!(compact.palette_len(), 256);
    assert_eq!(compact.to_dense_u32(), expected);
    for (i, expected_id) in expected.into_iter().enumerate() {
        assert_eq!(compact.get(i), BlockStateId(expected_id));
    }
}

fn compound(entries: impl IntoIterator<Item = (&'static str, TypedNbtValue)>) -> TypedNbtCompound {
    let mut value = TypedNbtCompound::new();
    for (key, tag) in entries {
        let _ = value.insert(key.to_owned(), tag);
    }
    value
}

#[test]
fn t2_typed_nbt_lossless_binary_protocol_and_legacy_json() {
    use TypedNbtList as L;
    use TypedNbtValue as N;
    let item = compound([
        ("Slot", N::Byte(2)),
        ("id", N::String("minecraft:iron_ingot".into())),
        ("count", N::Int(37)),
    ]);
    let entries = [
        (
            "Chest",
            N::Compound(compound([
                ("id", N::String("minecraft:chest".into())),
                ("x", N::Int(-2)),
                ("y", N::Int(64)),
                ("z", N::Int(9)),
                ("Items", N::List(L::Compound(vec![item.clone()]))),
            ])),
        ),
        (
            "Furnace",
            N::Compound(compound([
                ("id", N::String("minecraft:furnace".into())),
                ("BurnTime", N::Short(80)),
                ("CookTime", N::Short(21)),
                ("Items", N::List(L::Compound(vec![item.clone()]))),
            ])),
        ),
        (
            "Hopper",
            N::Compound(compound([
                ("id", N::String("minecraft:hopper".into())),
                ("TransferCooldown", N::Int(8)),
                ("Items", N::List(L::Compound(vec![item]))),
            ])),
        ),
        // Explicit lossless-codec witnesses, not claimed vanilla BE fields.
        (
            "BitWitnesses",
            N::Compound(compound([
                ("Long", N::Long(i64::MIN + 7)),
                ("FloatNegativeZero", N::FloatBits(0x8000_0000)),
                ("FloatNaN", N::FloatBits(0x7fc0_1234)),
                ("DoubleNegativeZero", N::DoubleBits(0x8000_0000_0000_0000)),
                ("DoubleNaN", N::DoubleBits(0x7ff8_0000_0000_5678)),
                ("ByteArray", N::ByteArray(vec![-128, 0, 127])),
                ("IntArray", N::IntArray(vec![i32::MIN, 4, i32::MAX])),
                ("LongArray", N::LongArray(vec![i64::MIN, 0, i64::MAX])),
            ])),
        ),
    ];
    let forward = compound(entries.clone());
    let reverse = compound(entries.into_iter().rev());
    let named = forward.encode_named("N3").unwrap();
    let network = forward.encode_network().unwrap();
    assert_eq!(named, reverse.encode_named("N3").unwrap());
    assert_eq!(network, reverse.encode_network().unwrap());
    assert_eq!(
        TypedNbtCompound::decode_named(&named).unwrap(),
        ("N3".to_owned(), forward.clone())
    );
    assert_eq!(TypedNbtCompound::decode_network(&network).unwrap(), forward);

    // Independent existing protocol codec, not just symmetric new codec.
    let protocol = forward.to_protocol();
    assert_eq!(TypedNbtCompound::from_protocol(&protocol).unwrap(), forward);
    let mut protocol_named = BytesMut::new();
    encode_named_compound("N3", &protocol, &mut protocol_named).unwrap();
    assert_eq!(&protocol_named[..], named.as_slice());
    let decoded = decode_network_compound(&mut PacketReader::new(&network)).unwrap();
    assert_eq!(TypedNbtCompound::from_protocol(&decoded).unwrap(), forward);

    let legacy = json!({"id":"minecraft:hopper", "TransferCooldown":8,
        "Enabled":true, "Slots":[0, 1, 2], "Long":4294967296_i64, "Scale":1.25});
    let expected = N::Compound(compound([
        ("id", N::String("minecraft:hopper".into())),
        ("TransferCooldown", N::Int(8)),
        ("Enabled", N::Byte(1)),
        ("Slots", N::List(L::Int(vec![0, 1, 2]))),
        ("Long", N::Long(4294967296)),
        ("Scale", N::DoubleBits(1.25_f64.to_bits())),
    ]));
    let migrated = N::from_legacy_json(&legacy).unwrap();
    assert_eq!(migrated, expected);
    let mut diagnostic = legacy;
    diagnostic["Enabled"] = json!(1);
    assert_eq!(migrated.to_json_diagnostic(), diagnostic);
    for rejected in [
        json!(null),
        json!([1, "minecraft:stone"]),
        json!({"nested":null}),
        json!(u64::MAX),
    ] {
        assert!(N::from_legacy_json(&rejected).is_err());
    }

    // R414: binary must retain the declared element ID of an empty list.
    // Protocol NbtTag::List(Vec<_>) cannot carry that ID; normalize only here.
    let typed_empty = [10, 9, 0, 1, b'x', 3, 0, 0, 0, 0, 0];
    let end_empty = [10, 9, 0, 1, b'x', 0, 0, 0, 0, 0, 0];
    let typed = TypedNbtCompound::decode_network(&typed_empty).unwrap();
    let canonical_empty = TypedNbtCompound::decode_network(&end_empty).unwrap();
    assert_eq!(typed.get("x"), Some(&N::List(L::Int(vec![]))));
    assert_eq!(canonical_empty.get("x"), Some(&N::List(L::Empty)));
    assert_ne!(typed, canonical_empty);
    assert_eq!(typed.encode_network().unwrap(), typed_empty);
    assert_eq!(canonical_empty.encode_network().unwrap(), end_empty);
    let mut typed_named = vec![10, 0, 1, b'n'];
    typed_named.extend_from_slice(&typed_empty[1..]);
    assert_eq!(typed.encode_named("n").unwrap(), typed_named);
    assert_eq!(
        TypedNbtCompound::decode_named(&typed_named).unwrap(),
        ("n".to_owned(), typed.clone())
    );
    assert_eq!(
        TypedNbtCompound::from_protocol(&typed.to_protocol()).unwrap(),
        canonical_empty
    );
}

#[test]
fn t1_typed_nbt_malformed_binary_fails_closed() {
    let sample = compound([("value", TypedNbtValue::LongArray(vec![1, -2, 3]))]);
    let named = sample.encode_named("test").unwrap();
    let network = sample.encode_network().unwrap();
    for end in 0..named.len() {
        assert!(TypedNbtCompound::decode_named(&named[..end]).is_err());
    }
    for end in 0..network.len() {
        assert!(TypedNbtCompound::decode_network(&network[..end]).is_err());
    }
    let mut trailing_named = named;
    trailing_named.push(0);
    assert!(TypedNbtCompound::decode_named(&trailing_named).is_err());
    let mut trailing_network = network;
    trailing_network.push(0);
    assert!(TypedNbtCompound::decode_network(&trailing_network).is_err());
    assert!(matches!(
        TypedNbtCompound::decode_network(&[10, 13, 0, 1, b'x', 0]),
        Err(TypedNbtError::UnknownTag(13))
    ));
    // Actual duplicate key, negative list length and unknown empty-list type.
    assert!(
        matches!(TypedNbtCompound::decode_network(&[10, 1, 0, 1, b'x', 1, 1, 0, 1, b'x', 2, 0]),
        Err(TypedNbtError::DuplicateKey(key)) if key == "x")
    );
    assert!(matches!(
        TypedNbtCompound::decode_network(&[10, 9, 0, 1, b'x', 3, 255, 255, 255, 255, 0]),
        Err(TypedNbtError::InvalidLength(-1))
    ));
    assert!(matches!(
        TypedNbtCompound::decode_network(&[10, 9, 0, 1, b'x', 13, 0, 0, 0, 0, 0]),
        Err(TypedNbtError::UnknownTag(13))
    ));

    assert_eq!(MAX_NBT_DEPTH, 512);
    let mut excessive_depth = vec![10];
    for _ in 0..=MAX_NBT_DEPTH {
        excessive_depth.extend_from_slice(&[10, 0, 1, b'x']);
    }
    excessive_depth.extend(std::iter::repeat_n(0, MAX_NBT_DEPTH + 2));
    assert!(matches!(
        TypedNbtCompound::decode_network(&excessive_depth),
        Err(TypedNbtError::DepthLimit)
    ));

    assert_eq!(MAX_NBT_ELEMENTS, 4_194_304);
    // Fully present byte-array payload: rejection cannot be mere truncation.
    let count = MAX_NBT_ELEMENTS + 1;
    let mut excessive_array = vec![10, 7, 0, 1, b'x'];
    excessive_array.extend_from_slice(&i32::try_from(count).unwrap().to_be_bytes());
    excessive_array.extend(std::iter::repeat_n(0, count + 1));
    assert!(matches!(
        TypedNbtCompound::decode_network(&excessive_array),
        Err(TypedNbtError::ElementLimit)
    ));

    // R414 cumulative budget: each array is individually below the limit,
    // both complete arrays plus compound entries exceed it.
    let half = MAX_NBT_ELEMENTS / 2;
    let mut aggregate = vec![10];
    for key in *b"ab" {
        aggregate.extend_from_slice(&[7, 0, 1, key]);
        aggregate.extend_from_slice(&i32::try_from(half).unwrap().to_be_bytes());
        aggregate.extend(std::iter::repeat_n(0, half));
    }
    aggregate.push(0);
    assert!(matches!(
        TypedNbtCompound::decode_network(&aggregate),
        Err(TypedNbtError::ElementLimit)
    ));
}

fn assert_compact(bytes: &[u8], expected: &[u32; SECTION_VOLUME], bound: u32) {
    let assert_dense = |value| {
        let DecodedSectionCompact::Dense(dense) = value else {
            panic!("non-uniform section must be dense")
        };
        assert_eq!(dense.as_ref(), expected);
    };
    assert_dense(decode_section_compact(bytes).unwrap());
    assert_dense(decode_section_checked(bytes, bound).unwrap());
    assert_eq!(&decode_section(bytes).unwrap(), expected);
    assert!(matches!(
        decode_section_checked(bytes, bound - 1),
        Err(SectionCodecError::Palette)
    ));
}

#[test]
fn t1_arw_section_direct_bitpacked_compact_checked_and_best() {
    let direct = SectionMode::DirectBitpacked;
    assert_eq!(direct as u8, 6);
    let uniform = [42; SECTION_VOLUME];
    assert_eq!(
        encode_section_with_mode(&uniform, direct),
        Err(SectionCodecError::NotApplicable(direct))
    );
    for count in 2..=256 {
        let section = std::array::from_fn(|i| 4096 + 129 * (count - 1 - i as u32 % count));
        let bytes = encode_section_with_mode(&section, direct).unwrap();
        assert_eq!(bytes[0], 6);
        assert_compact(&bytes, &section, 4096 + 129 * (count - 1) + 1);
    }
    let too_many = std::array::from_fn(|i| i as u32 % 257);
    assert_eq!(
        encode_section_with_mode(&too_many, direct),
        Err(SectionCodecError::NotApplicable(direct))
    );

    let best = encode_section_best(&uniform);
    assert_eq!(
        best,
        encode_section_with_mode(&uniform, SectionMode::Uniform).unwrap()
    );
    assert!(matches!(
        decode_section_compact(&best).unwrap(),
        DecodedSectionCompact::Uniform(42)
    ));
    assert!(matches!(
        decode_section_checked(&best, 43).unwrap(),
        DecodedSectionCompact::Uniform(42)
    ));
    assert!(matches!(
        decode_section_checked(&best, 42),
        Err(SectionCodecError::Palette)
    ));
    assert_eq!(decode_section(&best).unwrap(), uniform);

    let layers = std::array::from_fn(|i| (i / 256) as u32 + 1);
    let mut sparse = [42; SECTION_VOLUME];
    for i in 0..64 {
        sparse[i * 61] = 43;
    }
    for (section, mode, bound) in [
        (layers, SectionMode::YLayerUniform, 17),
        (sparse, SectionMode::SparseDiff, 44),
    ] {
        let best = encode_section_best(&section);
        assert_eq!(inspect_section_mode(&best).unwrap(), mode);
        assert_eq!(best, encode_section_with_mode(&section, mode).unwrap());
        assert_compact(&best, &section, bound);
    }
    let best = encode_section_best(&too_many);
    assert_compact(&best, &too_many, 257);
}

#[test]
fn t2_arw_wal_v2_bound_replay_and_legacy_upgrade_guard() {
    use arrow_world::DATA_VERSION_26_3;
    use arrow_world::arw::{
        container::{
            ArwArchiveInput, ArwChunkInput, ArwFlags, ChunkBiomeSectionInput,
            ChunkBlockSectionInput, ZlibCompressor, build_archive,
        },
        wal::{
            ArchiveMutationProfile, ArchiveWalValidator, BlockEntityNbtEncoding, RegionCoord,
            RegionWalWriter, StdDirectorySync, WalError, WalSchemaBinding,
        },
    };
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeSet, fs, path::PathBuf, sync::Arc};

    struct TempRegion(PathBuf);
    impl Drop for TempRegion {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.0) {
                eprintln!("temporary WAL fixture cleanup failed: {error}");
            }
        }
    }
    let path = std::env::temp_dir().join(format!("arrow-v5-n3-wal-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&path).expect("create exclusive real WAL root");
    let temp = TempRegion(path);
    let v2_dir = temp.0.join("v2");
    fs::create_dir(&v2_dir).unwrap();
    let coord = RegionCoord { rx: 0, rz: 0 };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let official =
        OfficialData::load_from_env_or_root(&root).expect("verified pinned official data");
    let generated = std::env::var_os("ARROW_OFFICIAL_GENERATED")
        .map_or_else(|| root.join("generated"), PathBuf::from);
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

    // Actual structural input fixture, not an imported vanilla world. Bind its
    // provenance to the verified schema and exact base terrain description.
    let air = "minecraft:air";
    let plains = "minecraft:plains";
    assert_eq!(official.block_state_by_name(air), Some(BlockStateId::AIR));
    assert!(official.biome_id(plains).is_some());
    let source: [u8; 32] = Sha256::digest(
        serde_json::to_vec(&json!({
            "schema":hex::encode(palette_hash),"data_version":DATA_VERSION_26_3,
            "chunk":[0,0],"section_min_y":-4,"section_count":24,"block":air,"biome":plains,
            "block_entities":[],"light":null,"wire":null,"display":null
        }))
        .unwrap(),
    )
    .into();
    let archive = ArwArchiveInput {
        flags: ArwFlags::SHARDED_REGION | ArwFlags::HAS_SOURCE_FINGERPRINT,
        data_version: DATA_VERSION_26_3,
        section_min_y: -4,
        section_count: 24,
        source_fingerprint: source,
        chunks: vec![ArwChunkInput {
            cx: 0,
            cz: 0,
            block_palette: vec![air.into()],
            block_sections: (0..24)
                .map(|_| ChunkBlockSectionInput::Uniform(0))
                .collect(),
            biome_palette: vec![plains.into()],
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
    let (base, _) = build_archive(&archive, codec.as_ref()).expect("actual ARW base");
    let validator = Arc::new(
        ArchiveWalValidator::new(
            codec,
            source,
            BTreeSet::from([plains.into()]),
            BlockEntityNbtEncoding::NamedFull,
            ArchiveMutationProfile::ArwChunkAndDisplayScene,
        )
        .expect("actual archive validator"),
    );
    let durability = Arc::new(StdDirectorySync);
    let created = RegionWalWriter::create_v2(
        &v2_dir,
        coord,
        &base,
        schema,
        validator.clone(),
        durability.clone(),
    );

    // Same test runs on every target; unsupported native directory barrier
    // must refuse before creating any files, not simulate a successful sync.
    #[cfg(not(unix))]
    {
        assert!(matches!(created, Err(WalError::DurabilityUnavailable(_))));
        assert_eq!(fs::read_dir(&v2_dir).unwrap().count(), 0);
    }

    #[cfg(unix)]
    {
        use arrow_world::arw::{
            container::crc32_ieee,
            wal::{WalOp, WalRecord, open_region_v2},
        };
        let (mut writer, report) = created.expect("real durable v2 bootstrap");
        assert_eq!(report.valid_records, 0);
        assert_eq!(writer.schema_binding(), Some(schema));
        let stone = official.block_state_by_name("minecraft:stone").unwrap().0;
        let dirt = official.block_state_by_name("minecraft:dirt").unwrap().0;
        assert_ne!(stone, dirt);
        let single = WalOp::SetBlockId {
            cx: 0,
            cz: 0,
            lx: 1,
            y: 64,
            lz: 1,
            state_id: stone,
        };
        let batch = WalOp::SetBlockIdBatch {
            cx: 0,
            cz: 0,
            palette: vec![stone, dirt],
            edits: vec![(1, 64, 1, 1), (2, 64, 1, 0)],
        };
        assert_eq!(single.tag(), 10);
        assert_eq!(batch.tag(), 11);
        assert_eq!(writer.append(single.clone()).unwrap(), 1);
        assert_eq!(writer.append(batch.clone()).unwrap(), 2);
        assert_eq!(writer.flush().unwrap(), 2);
        let wal_path = writer.active_wal_path().to_owned();
        let wal_bytes = fs::read(&wal_path).unwrap();
        assert_eq!(&wal_bytes[..8], b"ARWWAL02");
        assert_eq!(&wal_bytes[20..24], &schema.data_version.to_le_bytes());
        assert_eq!(&wal_bytes[24..56], &schema.palette_hash);
        assert_eq!(&wal_bytes[64..65], &[10]); // 56-byte header, eight-byte sequence
        let first_len = u32::from_le_bytes(wal_bytes[65..69].try_into().unwrap()) as usize;
        let second = 56 + 17 + first_len;
        assert_eq!(wal_bytes[second + 8], 11);
        // Genuine encoded records use the same CRC as the container facade.
        // No redundant standalone CRC known-vector test.
        for offset in [56, second] {
            let payload_len =
                u32::from_le_bytes(wal_bytes[offset + 9..offset + 13].try_into().unwrap()) as usize;
            let crc_offset = offset + 13 + payload_len;
            let wire_crc =
                u32::from_le_bytes(wal_bytes[crc_offset..crc_offset + 4].try_into().unwrap());
            assert_eq!(wire_crc, crc32_ieee(&wal_bytes[offset..crc_offset]));
        }
        drop(writer);

        let (recovered, report) = open_region_v2(
            &v2_dir,
            coord,
            schema,
            validator.clone(),
            durability.clone(),
        )
        .unwrap();
        assert_eq!(report.valid_records, 2);
        assert_eq!(report.last_seq, 2);
        assert_eq!(report.truncated_tail_bytes, 0);
        assert!(!report.corrupt_tail_detected);
        assert_eq!(recovered.schema_binding(), Some(schema));
        assert_eq!(
            recovered.overlay().ordered_records,
            [
                WalRecord { seq: 1, op: single },
                WalRecord { seq: 2, op: batch },
            ]
        );
        let edits = &recovered.overlay().block_id_edits[&(0, 0)];
        assert_eq!(edits.len(), 2);
        assert_eq!(edits.get(&(1, 64, 1)), Some(&dirt)); // ordered overwrite
        assert_eq!(edits.get(&(2, 64, 1)), Some(&stone));
        let generation = recovered.generation();
        drop(recovered);

        let mut changed_hash = schema.palette_hash;
        changed_hash[0] ^= 1;
        for mismatch in [
            WalSchemaBinding {
                data_version: schema.data_version + 1,
                ..schema
            },
            WalSchemaBinding {
                palette_hash: changed_hash,
                ..schema
            },
        ] {
            assert!(matches!(
                RegionWalWriter::open_v2(
                    &v2_dir,
                    coord,
                    mismatch,
                    validator.clone(),
                    durability.clone()
                ),
                Err(WalError::SchemaUpgradeRequiresCompaction)
            ));
            assert_eq!(fs::read(&wal_path).unwrap(), wal_bytes);
        }
        let (recovered, report) = RegionWalWriter::open_v2(
            &v2_dir,
            coord,
            schema,
            validator.clone(),
            durability.clone(),
        )
        .unwrap();
        assert_eq!(recovered.generation(), generation);
        assert_eq!(report.last_seq, 2);
        drop(recovered);

        // R412 positive contrast: an empty v1 can upgrade by publishing a
        // new generation, while its original physical WAL stays immutable.
        let empty_dir = temp.0.join("empty");
        fs::create_dir(&empty_dir).unwrap();
        let (empty, _) = RegionWalWriter::create(
            &empty_dir,
            coord,
            &base,
            validator.clone(),
            durability.clone(),
        )
        .unwrap();
        let old_generation = empty.generation();
        let old_path = empty.active_wal_path().to_owned();
        let old_bytes = fs::read(&old_path).unwrap();
        assert_eq!(&old_bytes[..8], b"ARWWAL01");
        drop(empty);
        let (upgraded, report) = RegionWalWriter::open_v2(
            &empty_dir,
            coord,
            schema,
            validator.clone(),
            durability.clone(),
        )
        .unwrap();
        assert_eq!(upgraded.generation(), old_generation + 1);
        assert_ne!(upgraded.active_wal_path(), old_path.as_path());
        assert_eq!(upgraded.schema_binding(), Some(schema));
        assert_eq!(report.last_seq, 0);
        assert_eq!(fs::read(&old_path).unwrap(), old_bytes);
        assert_eq!(
            &fs::read(upgraded.active_wal_path()).unwrap()[..8],
            b"ARWWAL02"
        );
        drop(upgraded);

        // Actual legacy writer and read path with a committed v1 textual op.
        let v1_dir = temp.0.join("v1");
        fs::create_dir(&v1_dir).unwrap();
        let (mut legacy, _) =
            RegionWalWriter::create(&v1_dir, coord, &base, validator.clone(), durability.clone())
                .unwrap();
        assert_eq!(legacy.schema_binding(), None);
        let original = WalOp::SetBlock {
            cx: 0,
            cz: 0,
            lx: 3,
            y: 64,
            lz: 1,
            block_state: "minecraft:stone".into(),
        };
        assert_eq!(legacy.append(original.clone()).unwrap(), 1);
        assert_eq!(legacy.flush().unwrap(), 1);
        let legacy_path = legacy.active_wal_path().to_owned();
        let legacy_bytes = fs::read(&legacy_path).unwrap();
        assert_eq!(&legacy_bytes[..8], b"ARWWAL01");
        drop(legacy);
        assert!(matches!(
            open_region_v2(
                &v1_dir,
                coord,
                schema,
                validator.clone(),
                durability.clone()
            ),
            Err(WalError::SchemaUpgradeRequiresCompaction)
        ));
        assert_eq!(fs::read(&legacy_path).unwrap(), legacy_bytes);
        let (legacy, report) =
            RegionWalWriter::open(&v1_dir, coord, validator, durability).unwrap();
        assert_eq!(legacy.schema_binding(), None);
        assert_eq!(report.valid_records, 1);
        assert_eq!(report.last_seq, 1);
        assert_eq!(
            legacy.overlay().ordered_records,
            [WalRecord {
                seq: 1,
                op: original
            }]
        );
    }
}
