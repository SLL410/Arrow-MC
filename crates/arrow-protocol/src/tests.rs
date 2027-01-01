use bytes::{Bytes, BytesMut};
use glam::{DVec3, Quat, Vec3};
use uuid::Uuid;

use crate::framing::{EncodedPacket, Flate2Compressor, PacketFramer, StreamCipher};
use crate::generated::{self, blocks, packet_ids, registries, reports};
use crate::nbt::{
    NbtCompound, NbtTag, TAG_COMPOUND, decode_named_compound, decode_network_compound,
    encode_named_compound, encode_network_compound,
};
use crate::packets::chunk::{
    BiomePalette, BlockEntityData, BlockStatePalette, ChunkPacketData, ChunkSectionData,
    DEFAULT_LIGHT_SECTION_COUNT, DEFAULT_SECTION_COUNT, DEFAULT_WORLD_HEIGHT, HeightmapType,
    LIGHT_SECTION_BYTES, LightUpdateData, SECTION_BIOME_COUNT, SECTION_BLOCK_COUNT,
    biome_section_index, block_section_index, ceil_log2, global_block_state_bits,
    heightmap_column_index, pack_heightmap, pack_non_spanning_longs, packed_long_count,
    unpack_non_spanning_longs,
};
use crate::packets::config::{
    BiomeTemperatureModifier, BiomeVisuals, ConfigServerbound, ConfigurationAcknowledged,
    CustomBiomeNbt, CustomClickAction, FinishConfiguration, GrassColorModifier, KnownPack,
    RegistryData, RegistryEntry, RegistryTags, ResourcePackPush, ResourcePackResponse,
    ResourcePackStatus, SYNCHRONIZED_REGISTRIES_26_3, SelectKnownPacksC2S, SelectKnownPacksS2C,
    TagEntry, UpdateEnabledFeatures, UpdateTags,
};
use crate::packets::display::{
    AddEntity, CustomModelData, DeltaStep, DisplayBillboard, DisplayBrightness, DisplayDirtyMask,
    DisplayMetadataDelta, DyedColor, ItemDisplaySlot, ItemDisplayTransform, MoveEntityPos,
    MoveEntityPosRot, RemoveEntities, SetEntityData, SetPassengers, TeleportEntity,
    TextDisplayStyleFlags, VecDelta, encode_framed_set_entity_data_with_prebaked_body,
    encode_set_entity_data_with_prebaked_body, metadata_index, metadata_serializer,
};
use crate::packets::handshake::{HandshakeServerbound, Intention, IntentionNextState};
use crate::packets::login::{
    GameProfileProperty, LoginAcknowledged, LoginCompression, LoginDisconnect,
    LoginEncryptionRequest, LoginFinished, LoginHello, LoginKey, LoginServerbound,
};
use crate::packets::play::{
    AcceptTeleportation, BlockChangedAck, BlockFace, BlockUpdate, BundleDelimiter, ChatCommand,
    ChunkBatchFinished, ChunkBatchReceived, ChunkBatchStart, ClockNetworkState,
    CommonPlayerSpawnInfo, ForgetLevelChunk, GameEvent, InteractionHand, LevelChunkWithLightRaw,
    MovePlayerFlags, MovePlayerPos, MovePlayerPosRot, MovePlayerRot, MovePlayerStatusOnly,
    PlayCustomClickAction, PlayKeepAliveC2S, PlayKeepAliveS2C, PlayLogin, PlayServerbound,
    PlayerAbilities, PlayerAbilityFlags, PlayerAction, PlayerActionStatus, PlayerInput,
    PlayerInputFlags, PlayerLoaded, PlayerPosition, PlayerPositionFlags, Respawn, SetActionBarText,
    SetChunkCacheCenter, SetSubtitleText, SetTime, SetTitleText, SetTitlesAnimation, SystemChat,
    TickingState, UseItemOn,
};
use crate::packets::status::{
    PingRequest, PongResponse, StatusPayload, StatusRequest, StatusResponse, StatusServerbound,
};
use crate::packets::{
    ClientboundPacket, DecodedServerbound, ServerboundPacket, decode_serverbound,
};
use crate::state::{
    DATA_VERSION, DATAPACK_FORMAT, MINECRAFT_VERSION, PROTOCOL_VERSION, PacketDirection,
    ProtocolState, RESOURCE_PACK_FORMAT,
};
use crate::types::{
    Angle, BitSet, BlockPos, FixedBitSet, Identifier, PacketReader, ProtocolError,
    offline_player_uuid, peek_varint, read_dvec3_f64, read_lp_vec3, read_optional_varint,
    read_quat_f32, read_string, read_uuid, read_varint, read_varlong, read_vec3_f32, varint_len,
    varlong_len, write_dvec3_f64, write_lp_vec3, write_optional_varint, write_quat_f32,
    write_string, write_uuid, write_varint, write_varlong, write_vec3_f32,
};

// ---------------------------------------------------------------------------
// 1. Version constants, generated fallbacks & report JSON parser
// ---------------------------------------------------------------------------

#[test]
fn version_constants_match_minecraft_26_3() {
    assert_eq!(PROTOCOL_VERSION, 777);
    assert_eq!(DATA_VERSION, 5023);
    assert_eq!(MINECRAFT_VERSION, "26.3");
    assert_eq!(RESOURCE_PACK_FORMAT, "97.1");
    assert_eq!(DATAPACK_FORMAT, "121.0");
    assert_eq!(SYNCHRONIZED_REGISTRIES_26_3.len(), 32);
    assert!(SYNCHRONIZED_REGISTRIES_26_3.contains(&"minecraft:worldgen/block_state_provider"));
    assert_eq!(metadata_serializer::VECTOR3, 39);
    assert_eq!(metadata_serializer::QUATERNION, 40);
    assert_eq!(packet_ids::play::clientbound::SET_ENTITY_DATA, 101);
    assert_eq!(packet_ids::play::clientbound::LOGIN, 50);
    assert_eq!(packet_ids::play::clientbound::PLAYER_POSITION, 73);
    assert_eq!(
        packet_ids::configuration::clientbound::SELECT_KNOWN_PACKS,
        15
    );
    assert_eq!(registries::entity_type::ITEM_DISPLAY, 73);
    assert_eq!(registries::entity_type::TEXT_DISPLAY, 135);
    assert_eq!(registries::entity_type::BLOCK_DISPLAY, 15);
    assert_eq!(registries::data_component_type::ITEM_MODEL, 10);
    assert_eq!(registries::data_component_type::CUSTOM_MODEL_DATA, 17);
    assert_eq!(registries::data_component_type::DYED_COLOR, 47);
}

#[test]
fn generated_lookups_work_without_reports() {
    assert_eq!(
        generated::packet_id(
            ProtocolState::Handshake,
            PacketDirection::Serverbound,
            "minecraft:intention"
        ),
        Some(packet_ids::handshake::serverbound::INTENTION)
    );
    assert_eq!(
        generated::packet_id(
            ProtocolState::Play,
            PacketDirection::Clientbound,
            "set_entity_data"
        ),
        Some(packet_ids::play::clientbound::SET_ENTITY_DATA)
    );
    assert_eq!(
        generated::packet_name(
            ProtocolState::Play,
            PacketDirection::Clientbound,
            packet_ids::play::clientbound::ADD_ENTITY
        ),
        Some("minecraft:add_entity")
    );
    assert_eq!(
        registries::entity_type::by_name("item_display"),
        Some(registries::entity_type::ITEM_DISPLAY)
    );
    assert_eq!(
        registries::data_component_type::by_name("minecraft:item_model"),
        Some(registries::data_component_type::ITEM_MODEL)
    );
    assert_eq!(blocks::default_state_id("air"), Some(blocks::AIR));
    assert_eq!(
        blocks::block_name_for_state(blocks::STONE),
        Some("minecraft:stone")
    );
}

#[test]
fn official_report_json_parsers_handle_26_3_schemas() {
    let packets_json = r#"{
        "handshake": {
            "serverbound": {
                "minecraft:intention": { "protocol_id": 0 }
            }
        },
        "play": {
            "clientbound": {
                "minecraft:add_entity": { "protocol_id": 1 },
                "minecraft:set_entity_data": { "protocol_id": 92 }
            }
        }
    }"#;
    let p_rep = reports::PacketsReport::from_json_str(packets_json).unwrap();
    assert_eq!(
        p_rep.get(
            ProtocolState::Play,
            PacketDirection::Clientbound,
            "set_entity_data"
        ),
        Some(92)
    );

    let registries_json = r#"{
        "minecraft:entity_type": {
            "protocol_id": 6,
            "entries": {
                "minecraft:item_display": { "protocol_id": 65 },
                "minecraft:text_display": { "protocol_id": 122 }
            }
        }
    }"#;
    let r_rep = reports::RegistriesReport::from_json_str(registries_json).unwrap();
    assert_eq!(r_rep.protocol_ids.get("minecraft:entity_type"), Some(&6));
    assert_eq!(
        r_rep.entry_id("minecraft:entity_type", "minecraft:item_display"),
        Some(65)
    );

    let blocks_json = r#"{
        "minecraft:air": {
            "states": [{ "id": 0, "default": true }]
        },
        "minecraft:grass_block": {
            "states": [
                { "id": 8, "properties": { "snowy": "true" } },
                { "id": 9, "default": true, "properties": { "snowy": "false" } }
            ]
        }
    }"#;
    let b_rep = reports::BlocksReport::from_json_str(blocks_json).unwrap();
    assert_eq!(b_rep.default_states.get("minecraft:grass_block"), Some(&9));
    assert_eq!(
        b_rep.state_to_block.get(&8).map(String::as_str),
        Some("minecraft:grass_block")
    );
    assert_eq!(b_rep.state_count, 10);
}

// ---------------------------------------------------------------------------
// 2. VarInt / VarLong & primitive wire codecs
// ---------------------------------------------------------------------------

#[test]
fn varint_edge_cases_and_bounds() {
    let cases = [
        (0, &[0x00][..]),
        (1, &[0x01][..]),
        (2, &[0x02][..]),
        (127, &[0x7F][..]),
        (128, &[0x80, 0x01][..]),
        (255, &[0xFF, 0x01][..]),
        (25565, &[0xDD, 0xC7, 0x01][..]),
        (2_097_151, &[0xFF, 0xFF, 0x7F][..]),
        (i32::MAX, &[0xFF, 0xFF, 0xFF, 0xFF, 0x07][..]),
        (-1, &[0xFF, 0xFF, 0xFF, 0xFF, 0x0F][..]),
        (i32::MIN, &[0x80, 0x80, 0x80, 0x80, 0x08][..]),
    ];

    for (val, expected) in cases {
        let mut buf = BytesMut::new();
        write_varint(val, &mut buf);
        assert_eq!(&buf[..], expected, "encoded bytes for {val}");
        assert_eq!(varint_len(val), expected.len(), "varint_len({val})");

        let mut slice: &[u8] = &buf;
        assert_eq!(read_varint(&mut slice).unwrap(), val);
        assert!(slice.is_empty());
        assert_eq!(peek_varint(&buf).unwrap(), Some((val, expected.len())));
    }

    // Overlong VarInt (> 5 bytes) must fail.
    let overlong = [0x80, 0x80, 0x80, 0x80, 0x80, 0x01];
    let mut slice: &[u8] = &overlong;
    assert!(matches!(
        read_varint(&mut slice),
        Err(ProtocolError::VarIntTooLong)
    ));
    assert!(matches!(
        peek_varint(&overlong),
        Err(ProtocolError::VarIntTooLong)
    ));

    // Partial VarInt returns Ok(None) on peek and UnexpectedEof on read.
    let partial = [0x80, 0x80];
    assert_eq!(peek_varint(&partial).unwrap(), None);
    let mut p_slice: &[u8] = &partial;
    assert!(matches!(
        read_varint(&mut p_slice),
        Err(ProtocolError::UnexpectedEof { .. })
    ));
}

#[test]
fn varlong_edge_cases_and_bounds() {
    let cases = [
        0i64,
        1,
        127,
        128,
        2_147_483_647,
        9_223_372_036_854_775_807,
        -1,
        -2_147_483_648,
        i64::MIN,
    ];
    for val in cases {
        let mut buf = BytesMut::new();
        write_varlong(val, &mut buf);
        assert_eq!(varlong_len(val), buf.len(), "varlong_len({val})");
        let mut slice: &[u8] = &buf;
        assert_eq!(read_varlong(&mut slice).unwrap(), val);
        assert!(slice.is_empty());
    }

    let overlong = [0x80u8; 11];
    let mut slice: &[u8] = &overlong;
    assert!(matches!(
        read_varlong(&mut slice),
        Err(ProtocolError::VarLongTooLong)
    ));
}

#[test]
fn wire_types_roundtrip_and_bounds() {
    // Korean + emoji UTF-8 string
    let mut buf = BytesMut::new();
    let korean = "검던전 /찾기 ⚔️";
    write_string(korean, 32, &mut buf).unwrap();
    let mut slice: &[u8] = &buf;
    assert_eq!(read_string(&mut slice, 32).unwrap(), korean);

    // Exceeding UTF-16 char limit fails
    assert!(matches!(
        write_string("abcdef", 4, &mut BytesMut::new()),
        Err(ProtocolError::StringTooLong { .. })
    ));

    // Identifier validation & defaulting
    let id_default = Identifier::parse("overworld").unwrap();
    assert_eq!(id_default.as_str(), "minecraft:overworld");
    let id_custom = Identifier::new("sd", "items/sword_01").unwrap();
    assert_eq!(id_custom.namespace(), "sd");
    assert_eq!(id_custom.path(), "items/sword_01");
    assert!(Identifier::parse("BAD:CAPS").is_err());

    // UUID & deterministic offline UUID v3
    let u = Uuid::new_v4();
    buf.clear();
    write_uuid(&u, &mut buf);
    let mut slice: &[u8] = &buf;
    assert_eq!(read_uuid(&mut slice).unwrap(), u);

    let offline = offline_player_uuid("Notch");
    assert_eq!(offline.get_version_num(), 3);
    assert_eq!(offline, offline_player_uuid("Notch"));
    assert_ne!(offline, offline_player_uuid("Steve"));
    // Well-known offline UUID for "OfflinePlayer:Notch"
    assert_eq!(offline.to_string(), "b50ad385-829d-3141-a216-7e7d7539ba7f");

    // BitSet & FixedBitSet
    let mut bs = BitSet::new();
    bs.set(0, true);
    bs.set(65, true);
    bs.set(130, true);
    buf.clear();
    bs.write(&mut buf).unwrap();
    let mut slice: &[u8] = &buf;
    let decoded_bs = BitSet::read(&mut slice, 16).unwrap();
    assert!(decoded_bs.get(0) && !decoded_bs.get(1) && decoded_bs.get(65) && decoded_bs.get(130));

    let mut fbs = FixedBitSet::<13>::new();
    fbs.set(0, true);
    fbs.set(12, true);
    buf.clear();
    fbs.write(&mut buf);
    assert_eq!(buf.len(), 2);
    let mut slice: &[u8] = &buf;
    let decoded_fbs = FixedBitSet::<13>::read(&mut slice).unwrap();
    assert!(decoded_fbs.get(0) && decoded_fbs.get(12) && !decoded_fbs.get(5));

    // Packed BlockPos including negative and extreme bounds
    let positions = [
        BlockPos::new(0, 0, 0),
        BlockPos::new(123, -64, -456),
        BlockPos::new(-33_554_432, -2048, -33_554_432),
        BlockPos::new(33_554_431, 2047, 33_554_431),
    ];
    for pos in positions {
        buf.clear();
        pos.write(&mut buf);
        let mut slice: &[u8] = &buf;
        assert_eq!(BlockPos::read(&mut slice).unwrap(), pos);
    }

    // Angle
    assert_eq!(Angle::from_degrees(0.0).0, 0);
    assert_eq!(Angle::from_degrees(90.0).0, 64);
    assert_eq!(Angle::from_degrees(-90.0).0, 192);
    assert!((Angle::from_degrees(180.0).to_degrees() - 180.0).abs() < 0.01);

    // Vec3 / DVec3 / Quat
    let v3 = Vec3::new(1.5, -2.25, 3.75);
    let dv3 = DVec3::new(1000.125, 64.5, -2048.75);
    let q = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    buf.clear();
    write_vec3_f32(v3, &mut buf);
    write_dvec3_f64(dv3, &mut buf);
    write_quat_f32(q, &mut buf);
    let mut slice: &[u8] = &buf;
    assert_eq!(read_vec3_f32(&mut slice).unwrap(), v3);
    assert_eq!(read_dvec3_f64(&mut slice).unwrap(), dv3);
    assert_eq!(read_quat_f32(&mut slice).unwrap(), q);

    // OPTIONAL_VAR_INT (`None => 0`, `Some(v) => v + 1`)
    buf.clear();
    write_optional_varint(None, &mut buf);
    write_optional_varint(Some(0), &mut buf);
    write_optional_varint(Some(2), &mut buf);
    assert_eq!(&buf[..], &[0x00, 0x01, 0x03]);
    let mut slice: &[u8] = &buf;
    assert_eq!(read_optional_varint(&mut slice).unwrap(), None);
    assert_eq!(read_optional_varint(&mut slice).unwrap(), Some(0));
    assert_eq!(read_optional_varint(&mut slice).unwrap(), Some(2));
}

#[test]
fn lp_vec3_zero_small_large_and_nan_roundtrip() {
    // Near-zero encodes to single 0x00 byte.
    let mut buf = BytesMut::new();
    write_lp_vec3(DVec3::ZERO, &mut buf);
    assert_eq!(&buf[..], &[0x00]);
    let mut s: &[u8] = &buf;
    assert_eq!(read_lp_vec3(&mut s).unwrap(), DVec3::ZERO);

    // NaN sanitizes to zero.
    buf.clear();
    write_lp_vec3(DVec3::new(f64::NAN, 0.0, f64::NAN), &mut buf);
    assert_eq!(&buf[..], &[0x00]);

    // Scale <= 3 (no continuation VarInt) encodes to exactly 6 bytes with exact mixed-endian layout.
    let med = DVec3::new(0.5, -1.75, 2.25);
    buf.clear();
    write_lp_vec3(med, &mut buf);
    assert_eq!(buf.len(), 6);
    assert_eq!(buf[0] & 4, 0);
    // Verify exact mixed-endian byte vector against Java LpVec3.write(0.5, -1.75, 2.25):
    // scale = 3, qx = round((0.5*(0.5/3)+0.5)*32766) = 19114,
    // qy = round((0.5*(-1.75/3)+0.5)*32766) = 6826,
    // qz = round((0.5*(2.25/3)+0.5)*32766) = 28670.
    let expected_packed: u64 = 3 | (19_114u64 << 3) | (6_826u64 << 18) | (28_670u64 << 33);
    let mut expected_bytes = [0u8; 6];
    expected_bytes[0] = (expected_packed & 0xFF) as u8;
    expected_bytes[1] = ((expected_packed >> 8) & 0xFF) as u8;
    expected_bytes[2..6]
        .copy_from_slice(&(((expected_packed >> 16) & 0xFFFF_FFFF) as u32).to_be_bytes());
    assert_eq!(&buf[..], &expected_bytes[..]);
    let mut s: &[u8] = &buf;
    let dec_med = read_lp_vec3(&mut s).unwrap();
    assert!((dec_med - med).length() < 1e-3);
    assert!(s.is_empty());

    // Scale > 3 sets continuation flag (bit 2) and appends VarInt(scale >> 2).
    let large = DVec3::new(-12.5, 42.0, 7.25);
    buf.clear();
    write_lp_vec3(large, &mut buf);
    assert!(buf.len() > 6);
    assert_eq!(buf[0] & 4, 4);
    let mut s: &[u8] = &buf;
    let dec_large = read_lp_vec3(&mut s).unwrap();
    assert!((dec_large - large).length() < 1e-2);
    assert!(s.is_empty());
}

// ---------------------------------------------------------------------------
// 3. Network NBT (nameless root!) & Named-Root NBT
// ---------------------------------------------------------------------------

#[test]
fn network_nbt_and_named_nbt_roundtrip() {
    let nested = NbtCompound::new()
        .with("text", NbtTag::String("검던전 보스".to_string()))
        .with("bold", NbtTag::bool(true));

    let root = NbtCompound::new()
        .with("byte", NbtTag::Byte(-42))
        .with("short", NbtTag::Short(12345))
        .with("int", NbtTag::Int(-987_654))
        .with("long", NbtTag::Long(123_456_789_012_345))
        .with("float", NbtTag::Float(3.5))
        .with("double", NbtTag::Double(-99.125))
        .with("bytes", NbtTag::ByteArray(vec![1, -2, 3]))
        .with("string", NbtTag::String("hello 26.3".to_string()))
        .with("empty_list", NbtTag::List(vec![]))
        .with(
            "int_list",
            NbtTag::List(vec![NbtTag::Int(10), NbtTag::Int(20)]),
        )
        .with("nested", NbtTag::Compound(nested))
        .with("ints", NbtTag::IntArray(vec![7, 8, 9]))
        .with("longs", NbtTag::LongArray(vec![100, -200]));

    // Network NBT MUST omit root name (starts with 0x0A followed immediately by first entry tag ID).
    let mut net_buf = BytesMut::new();
    encode_network_compound(&root, &mut net_buf).unwrap();
    assert_eq!(net_buf[0], TAG_COMPOUND);
    // Second byte is TAG_BYTE (1) of first key "byte", NOT 0x00 root name length!
    assert_eq!(net_buf[1], crate::nbt::TAG_BYTE);

    let mut net_reader = PacketReader::new(&net_buf);
    let net_decoded = decode_network_compound(&mut net_reader).unwrap();
    assert_eq!(net_decoded, root);
    assert!(net_reader.is_empty());

    // Network NBT also supports root String tags (compact Text components).
    let mut str_buf = BytesMut::new();
    let str_tag = NbtTag::String("웨이포인트".to_string());
    str_tag.encode_network(&mut str_buf).unwrap();
    let mut str_reader = PacketReader::new(&str_buf);
    assert_eq!(NbtTag::decode_network(&mut str_reader).unwrap(), str_tag);

    // Named-root NBT includes root name length + UTF-8 bytes (for Anvil chunk files).
    let mut named_buf = BytesMut::new();
    encode_named_compound("Level", &root, &mut named_buf).unwrap();
    assert_eq!(named_buf[0], TAG_COMPOUND);
    assert_eq!(&named_buf[1..3], &[0x00, 0x05]);
    assert_eq!(&named_buf[3..8], b"Level");

    let mut named_reader = PacketReader::new(&named_buf);
    let (root_name, named_decoded) = decode_named_compound(&mut named_reader).unwrap();
    assert_eq!(root_name, "Level");
    assert_eq!(named_decoded, root);
    assert!(named_reader.is_empty());

    // JSON -> NBT conversion (including heterogeneous list wrapping).
    let json = serde_json::json!({
        "text": "클릭!",
        "color": "#FFD700",
        "bold": true,
        "extra": ["일반", { "text": "강조", "italic": true }]
    });
    let converted = NbtTag::from_json(&json).unwrap();
    let mut json_nbt_buf = BytesMut::new();
    converted.encode_network(&mut json_nbt_buf).unwrap();
    let mut r = PacketReader::new(&json_nbt_buf);
    assert_eq!(NbtTag::decode_network(&mut r).unwrap(), converted);
}

// ---------------------------------------------------------------------------
// 4. Packet framing, streaming split, compression fast-path, zero-copy broadcast
// ---------------------------------------------------------------------------

#[test]
fn framing_uncompressed_and_streaming_byte_by_byte() {
    let framer = PacketFramer::new();
    let ping = PongResponse {
        timestamp: 0x0102_0304_0506_0708,
    };

    let encoded: EncodedPacket = framer.encode_to_encoded(&ping).unwrap();
    // Zero-copy clone shares exact backing pointer.
    let cloned = encoded.clone();
    assert!(std::ptr::eq(
        encoded.as_bytes().as_ptr(),
        cloned.as_bytes().as_ptr()
    ));

    // Feed 1 byte at a time into streaming buffer to verify partial VarInt / frame handling.
    let mut rx = BytesMut::new();
    let bytes = encoded.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        rx.extend_from_slice(&[b]);
        let decoded = framer.try_decode_frame(&mut rx).unwrap();
        if i + 1 < bytes.len() {
            assert!(decoded.is_none(), "should wait for full frame at byte {i}");
        } else {
            let raw = decoded.expect("complete frame on final byte");
            assert_eq!(raw.id, PongResponse::PACKET_ID);
            let mut r = PacketReader::new(&raw.payload);
            assert_eq!(PongResponse::decode(&mut r).unwrap(), ping);
            assert!(rx.is_empty());
        }
    }
}

#[test]
fn compression_threshold_fast_path_and_compressed_path() {
    let mut framer = PacketFramer::with_compressor(Flate2Compressor::fast());
    framer.set_compression_threshold(Some(256));

    // Case 1: Below threshold (small payload) -> uncompressed fast-path (DataLength == 0x00).
    let small_payload = vec![0xAB; 32];
    let mut small_wire = BytesMut::new();
    framer
        .encode_raw(0x26, &small_payload, &mut small_wire)
        .unwrap();

    // Verify wire bytes have DataLength == 0 right after frame length VarInt!
    let mut inspect: &[u8] = &small_wire;
    let frame_len = read_varint(&mut inspect).unwrap() as usize;
    assert_eq!(frame_len, inspect.len());
    let data_len = read_varint(&mut inspect).unwrap();
    assert_eq!(
        data_len, 0,
        "below-threshold packet must use uncompressed fast-path (DataLength = 0)"
    );

    let decoded_small = framer.try_decode_frame(&mut small_wire).unwrap().unwrap();
    assert_eq!(decoded_small.id, 0x26);
    assert_eq!(&decoded_small.payload[..], &small_payload[..]);

    // Case 2: At/above threshold (repetitive payload) -> actually zlib-compressed.
    let large_payload = vec![0x42; 1024];
    let mut large_wire = BytesMut::new();
    framer
        .encode_raw(0x27, &large_payload, &mut large_wire)
        .unwrap();
    assert!(
        large_wire.len() < 200,
        "repetitive 1024-byte payload should compress dramatically, got {} bytes",
        large_wire.len()
    );

    let mut inspect: &[u8] = &large_wire;
    let _frame_len = read_varint(&mut inspect).unwrap();
    let data_len = read_varint(&mut inspect).unwrap();
    assert_eq!(data_len, 1 + 1024);

    let decoded_large = framer.try_decode_frame(&mut large_wire).unwrap().unwrap();
    assert_eq!(decoded_large.id, 0x27);
    assert_eq!(&decoded_large.payload[..], &large_payload[..]);

    // Case 3: Compressed framing with warmed scratch buffers performs zero reallocations.
    let mut scratch_raw = Vec::with_capacity(2048);
    let mut scratch_comp = Vec::with_capacity(2048);
    let mut scratch_out = BytesMut::with_capacity(2048);
    let raw_ptr = scratch_raw.as_ptr();
    let comp_ptr = scratch_comp.as_ptr();
    for _ in 0..16 {
        scratch_out.clear();
        framer
            .encode_raw_with_scratch(
                0x27,
                &large_payload,
                &mut scratch_out,
                &mut scratch_raw,
                &mut scratch_comp,
            )
            .unwrap();
        assert_eq!(scratch_raw.as_ptr(), raw_ptr);
        assert_eq!(scratch_comp.as_ptr(), comp_ptr);
        let decoded = framer.try_decode_frame(&mut scratch_out).unwrap().unwrap();
        assert_eq!(decoded.id, 0x27);
        assert_eq!(&decoded.payload[..], &large_payload[..]);
    }

    // Case 4: Rejects compressed frame claiming data_len < threshold.
    let mut bogus = BytesMut::new();
    write_varint(4, &mut bogus); // frame_len = 4
    write_varint(10, &mut bogus); // data_len = 10 (< 256 threshold!)
    bogus.extend_from_slice(&[0x78, 0x01, 0x00]);
    assert!(matches!(
        framer.try_decode_frame(&mut bogus),
        Err(ProtocolError::CompressedBelowThreshold {
            len: 10,
            threshold: 256
        })
    ));
}

// ---------------------------------------------------------------------------
// 5. AES-128-CFB8 stream cipher roundtrip & zero-allocation scratch reuse
// ---------------------------------------------------------------------------

#[test]
fn aes_cfb8_stream_roundtrip_and_zero_alloc_scratch() {
    let secret: [u8; 16] = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];
    let (mut enc, mut dec) = StreamCipher::new(&secret).split();

    let mut enc_scratch = Vec::with_capacity(4096);
    let mut dec_scratch = Vec::with_capacity(4096);
    let initial_ptr = enc_scratch.as_ptr();
    let initial_cap = enc_scratch.capacity();

    // Stream 64 consecutive packets to validate CFB8 feedback chaining AND 0 reallocations.
    for i in 0..64u8 {
        let plaintext: Vec<u8> = (0..128).map(|j| i.wrapping_add(j as u8)).collect();
        let ciphertext = enc.encrypt_into(&plaintext, &mut enc_scratch);
        assert_ne!(ciphertext, plaintext.as_slice());

        let decrypted = dec.decrypt_into(ciphertext, &mut dec_scratch);
        assert_eq!(decrypted, plaintext.as_slice());

        assert_eq!(
            enc_scratch.as_ptr(),
            initial_ptr,
            "encrypt_into must never reallocate warmed scratch buffer"
        );
        assert_eq!(enc_scratch.capacity(), initial_cap);
    }

    // Validate encrypt_append batching multiple packets into one flush buffer.
    let mut batch_scratch = Vec::with_capacity(4096);
    let batch_ptr = batch_scratch.as_ptr();
    let p1 = b"frame_one_payload";
    let p2 = b"frame_two_payload_display_delta";
    enc.encrypt_append(p1, &mut batch_scratch);
    enc.encrypt_append(p2, &mut batch_scratch);
    assert_eq!(batch_scratch.as_ptr(), batch_ptr);

    let mut expected = Vec::new();
    expected.extend_from_slice(p1);
    expected.extend_from_slice(p2);
    let decrypted_batch = dec.decrypt_into(&batch_scratch, &mut dec_scratch);
    assert_eq!(decrypted_batch, expected.as_slice());
}

// ---------------------------------------------------------------------------
// 6. Stage 1-3 packets & graceful unknown C2S packet skip
// ---------------------------------------------------------------------------

#[test]
fn handshake_status_login_config_play_packets_and_unknown_skip() {
    // Handshake Intention
    let intention = Intention {
        protocol_version: PROTOCOL_VERSION,
        server_address: "localhost".to_string(),
        server_port: 25565,
        next_state: IntentionNextState::Status,
    };
    let mut buf = BytesMut::new();
    intention.encode(&mut buf).unwrap();
    assert_eq!(
        decode_serverbound(ProtocolState::Handshake, Intention::PACKET_ID, buf.freeze()).unwrap(),
        DecodedServerbound::Handshake(HandshakeServerbound::Intention(intention))
    );

    // Status
    let status_payload = StatusPayload::new("Arrow 26.3 Server", 5, 100);
    let status_resp = StatusResponse::from_payload(&status_payload).unwrap();
    let mut s_buf = BytesMut::new();
    status_resp.encode(&mut s_buf).unwrap();
    let mut r = PacketReader::new(&s_buf);
    let decoded_resp = StatusResponse::decode(&mut r).unwrap();
    assert!(decoded_resp.json.contains("\"protocol\":777"));
    assert!(decoded_resp.json.contains("\"name\":\"26.3\""));

    let ping = PingRequest { timestamp: 999_888 };
    let mut p_buf = BytesMut::new();
    ping.encode(&mut p_buf).unwrap();
    assert_eq!(
        decode_serverbound(
            ProtocolState::Status,
            PingRequest::PACKET_ID,
            p_buf.freeze()
        )
        .unwrap(),
        DecodedServerbound::Status(StatusServerbound::PingRequest(ping))
    );
    assert_eq!(
        decode_serverbound(
            ProtocolState::Status,
            StatusRequest::PACKET_ID,
            Bytes::new()
        )
        .unwrap(),
        DecodedServerbound::Status(StatusServerbound::StatusRequest(StatusRequest))
    );

    // Login
    let hello = LoginHello {
        username: "ArrowTester".to_string(),
        player_uuid: offline_player_uuid("ArrowTester"),
    };
    let mut l_buf = BytesMut::new();
    hello.encode(&mut l_buf).unwrap();
    assert_eq!(
        decode_serverbound(ProtocolState::Login, LoginHello::PACKET_ID, l_buf.freeze()).unwrap(),
        DecodedServerbound::Login(LoginServerbound::Hello(hello))
    );

    let key_c2s = LoginKey {
        shared_secret: vec![1, 2, 3, 4],
        verify_token: vec![5, 6, 7, 8],
    };
    let mut k_buf = BytesMut::new();
    key_c2s.encode(&mut k_buf).unwrap();
    assert_eq!(
        decode_serverbound(ProtocolState::Login, LoginKey::PACKET_ID, k_buf.freeze()).unwrap(),
        DecodedServerbound::Login(LoginServerbound::Key(key_c2s))
    );

    let enc_req = LoginEncryptionRequest {
        server_id: String::new(),
        public_key: vec![0xAA; 16],
        verify_token: vec![0xBB; 4],
        should_authenticate: true,
    };
    let mut er_buf = BytesMut::new();
    enc_req.encode(&mut er_buf).unwrap();
    assert_eq!(
        LoginEncryptionRequest::decode(&mut PacketReader::new(&er_buf)).unwrap(),
        enc_req
    );

    let comp = LoginCompression { threshold: 256 };
    let mut c_buf = BytesMut::new();
    comp.encode(&mut c_buf).unwrap();
    assert_eq!(
        LoginCompression::decode(&mut PacketReader::new(&c_buf)).unwrap(),
        comp
    );

    let fin = LoginFinished {
        uuid: offline_player_uuid("ArrowTester"),
        username: "ArrowTester".to_string(),
        properties: vec![GameProfileProperty {
            name: "textures".to_string(),
            value: "base64data".to_string(),
            signature: Some("sig".to_string()),
        }],
        session_id: Uuid::new_v4(),
    };
    let mut f_buf = BytesMut::new();
    fin.encode(&mut f_buf).unwrap();
    assert_eq!(
        LoginFinished::decode(&mut PacketReader::new(&f_buf)).unwrap(),
        fin
    );

    let disc = LoginDisconnect::plain("Server restarting");
    let mut d_buf = BytesMut::new();
    disc.encode(&mut d_buf).unwrap();
    assert_eq!(
        LoginDisconnect::decode(&mut PacketReader::new(&d_buf)).unwrap(),
        disc
    );

    assert_eq!(
        decode_serverbound(
            ProtocolState::Login,
            LoginAcknowledged::PACKET_ID,
            Bytes::new()
        )
        .unwrap(),
        DecodedServerbound::Login(LoginServerbound::LoginAcknowledged(LoginAcknowledged))
    );

    // Configuration
    let pack = KnownPack::minecraft_core_26_3();
    let mut cfg_buf = BytesMut::new();
    SelectKnownPacksS2C {
        packs: vec![pack.clone()],
    }
    .encode(&mut cfg_buf)
    .unwrap();
    RegistryData {
        registry_id: Identifier::minecraft("dimension_type").unwrap(),
        entries: vec![RegistryEntry {
            id: Identifier::minecraft("overworld").unwrap(),
            data: Some(NbtTag::Compound(NbtCompound::new())),
        }],
    }
    .encode(&mut cfg_buf)
    .unwrap();
    UpdateTags {
        registries: vec![RegistryTags {
            registry_id: Identifier::minecraft("block").unwrap(),
            tags: vec![TagEntry {
                name: Identifier::minecraft("climbable").unwrap(),
                entries: vec![1, 2, 3],
            }],
        }],
    }
    .encode(&mut cfg_buf)
    .unwrap();
    UpdateEnabledFeatures {
        features: vec![Identifier::minecraft("vanilla").unwrap()],
    }
    .encode(&mut cfg_buf)
    .unwrap();
    ResourcePackPush {
        uuid: Uuid::new_v4(),
        url: "http://127.0.0.1:8080/pack.zip".to_string(),
        hash: "a".repeat(40),
        forced: true,
        prompt_message: Some(NbtTag::text_literal("리소스팩 적용")),
    }
    .encode(&mut cfg_buf)
    .unwrap();
    FinishConfiguration.encode(&mut cfg_buf).unwrap();

    let mut skp_c2s_buf = BytesMut::new();
    SelectKnownPacksC2S {
        packs: vec![pack.clone()],
    }
    .encode(&mut skp_c2s_buf)
    .unwrap();
    assert_eq!(
        decode_serverbound(
            ProtocolState::Configuration,
            SelectKnownPacksC2S::PACKET_ID,
            skp_c2s_buf.freeze()
        )
        .unwrap(),
        DecodedServerbound::Configuration(ConfigServerbound::SelectKnownPacks(
            SelectKnownPacksC2S { packs: vec![pack] }
        ))
    );

    let rp_resp = ResourcePackResponse {
        uuid: Uuid::new_v4(),
        status: ResourcePackStatus::SuccessfullyLoaded,
    };
    let mut rp_buf = BytesMut::new();
    rp_resp.encode(&mut rp_buf).unwrap();
    assert_eq!(
        decode_serverbound(
            ProtocolState::Configuration,
            ResourcePackResponse::PACKET_ID,
            rp_buf.freeze()
        )
        .unwrap(),
        DecodedServerbound::Configuration(ConfigServerbound::ResourcePack(rp_resp))
    );

    assert_eq!(
        decode_serverbound(
            ProtocolState::Configuration,
            ConfigurationAcknowledged::PACKET_ID,
            Bytes::new()
        )
        .unwrap(),
        DecodedServerbound::Configuration(ConfigServerbound::ConfigurationAcknowledged(
            ConfigurationAcknowledged
        ))
    );

    let click_action = CustomClickAction {
        id: Identifier::new("sd", "search_select").unwrap(),
        payload: Some(NbtTag::String("token_123".to_string())),
    };
    let mut ca_buf = BytesMut::new();
    click_action.encode(&mut ca_buf).unwrap();
    assert_eq!(
        decode_serverbound(
            ProtocolState::Configuration,
            CustomClickAction::PACKET_ID,
            ca_buf.clone().freeze()
        )
        .unwrap(),
        DecodedServerbound::Configuration(ConfigServerbound::CustomClickAction(
            click_action.clone()
        ))
    );
    assert_eq!(
        decode_serverbound(
            ProtocolState::Play,
            PlayCustomClickAction::PACKET_ID,
            ca_buf.freeze()
        )
        .unwrap(),
        DecodedServerbound::Play(PlayServerbound::CustomClickAction(PlayCustomClickAction(
            click_action
        )))
    );

    // Play S2C smoke encode across all Stage 1-3 packets
    let spawn_info = CommonPlayerSpawnInfo {
        dimension_type: 0,
        dimension_name: Identifier::minecraft("overworld").unwrap(),
        hashed_seed: 12345,
        game_mode: 2,
        previous_game_mode: None,
        is_debug: false,
        is_flat: true,
        death_location: None,
        portal_cooldown: 0,
        sea_level: 63,
    };
    let mut play_buf = BytesMut::new();
    PlayLogin {
        entity_id: 1,
        is_hardcore: false,
        dimension_names: vec![Identifier::minecraft("overworld").unwrap()],
        max_players: 100,
        view_distance: 12,
        simulation_distance: 10,
        reduced_debug_info: false,
        enable_respawn_screen: true,
        do_limited_crafting: false,
        spawn_info: spawn_info.clone(),
        online_mode: false,
        enforces_secure_chat: false,
    }
    .encode(&mut play_buf)
    .unwrap();
    PlayerPosition {
        teleport_id: 1,
        position: DVec3::new(0.5, 64.0, 0.5),
        delta_movement: DVec3::ZERO,
        yaw: 0.0,
        pitch: 0.0,
        flags: PlayerPositionFlags::empty(),
    }
    .encode(&mut play_buf)
    .unwrap();
    PlayerAbilities {
        flags: PlayerAbilityFlags::ALLOW_FLYING,
        ..PlayerAbilities::default()
    }
    .encode(&mut play_buf)
    .unwrap();
    GameEvent::start_waiting_for_chunks()
        .encode(&mut play_buf)
        .unwrap();
    PlayKeepAliveS2C { id: 42 }.encode(&mut play_buf).unwrap();
    TickingState::default().encode(&mut play_buf).unwrap();
    ChunkBatchStart.encode(&mut play_buf).unwrap();
    let empty_chunk = LevelChunkWithLightRaw::empty_void(0, 0, 24);
    // Verify 26.3 LevelChunkSection layout: 24 sections * 8 bytes (nonEmpty + fluid + blocks + biomes) = 192 bytes.
    {
        let mut cr = PacketReader::new(&empty_chunk.raw_body);
        assert_eq!(cr.read_varint().unwrap(), 0); // heightmaps count
        let sec_bytes = cr.read_prefixed_bytes(4096).unwrap();
        assert_eq!(sec_bytes.len(), 24 * 8);
        assert_eq!(cr.read_varint().unwrap(), 0); // block entities
        for _ in 0..6 {
            assert_eq!(cr.read_varint().unwrap(), 0); // 4 light bitsets + 2 layer lists
        }
        assert!(cr.is_empty());
    }
    empty_chunk.encode(&mut play_buf).unwrap();
    ChunkBatchFinished { batch_size: 1 }
        .encode(&mut play_buf)
        .unwrap();
    ForgetLevelChunk {
        chunk_x: -1,
        chunk_z: 2,
    }
    .encode(&mut play_buf)
    .unwrap();
    SetChunkCacheCenter {
        chunk_x: 0,
        chunk_z: 0,
    }
    .encode(&mut play_buf)
    .unwrap();
    Respawn {
        spawn_info,
        data_kept: 0x03,
    }
    .encode(&mut play_buf)
    .unwrap();
    let set_time = SetTime::overworld(1000, 6000, false);
    assert_eq!(
        set_time.clock_updates,
        vec![(
            0,
            ClockNetworkState {
                total_ticks: 6000,
                partial_tick: 0.0,
                rate: 0.0
            }
        )]
    );
    set_time.encode(&mut play_buf).unwrap();
    SystemChat {
        content: NbtTag::text_literal("환영합니다!"),
        overlay: false,
    }
    .encode(&mut play_buf)
    .unwrap();
    SetActionBarText {
        text: NbtTag::text_literal("HP 100/100"),
    }
    .encode(&mut play_buf)
    .unwrap();
    SetTitleText {
        text: NbtTag::text_literal("1층 입장"),
    }
    .encode(&mut play_buf)
    .unwrap();
    SetSubtitleText {
        text: NbtTag::text_literal("검던전"),
    }
    .encode(&mut play_buf)
    .unwrap();
    SetTitlesAnimation {
        fade_in: 10,
        stay: 40,
        fade_out: 10,
    }
    .encode(&mut play_buf)
    .unwrap();
    BundleDelimiter.encode(&mut play_buf).unwrap();
    assert!(!play_buf.is_empty());

    // Play C2S decode roundtrips
    let mut b = BytesMut::new();
    let accept_tp = AcceptTeleportation {
        teleport_id: 7,
        position: DVec3::new(0.5, 64.0, 0.5),
        yaw: 90.0,
        pitch: -15.0,
    };
    accept_tp.encode(&mut b).unwrap();
    assert_eq!(
        decode_serverbound(
            ProtocolState::Play,
            AcceptTeleportation::PACKET_ID,
            b.freeze()
        )
        .unwrap(),
        DecodedServerbound::Play(PlayServerbound::AcceptTeleportation(accept_tp))
    );

    let mut b = BytesMut::new();
    ChunkBatchReceived {
        chunks_per_tick: 16.0,
    }
    .encode(&mut b)
    .unwrap();
    assert!(matches!(
        decode_serverbound(
            ProtocolState::Play,
            ChunkBatchReceived::PACKET_ID,
            b.freeze()
        )
        .unwrap(),
        DecodedServerbound::Play(PlayServerbound::ChunkBatchReceived(_))
    ));

    let mut b = BytesMut::new();
    PlayKeepAliveC2S { id: 99 }.encode(&mut b).unwrap();
    assert!(matches!(
        decode_serverbound(ProtocolState::Play, PlayKeepAliveC2S::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::KeepAlive(PlayKeepAliveC2S { id: 99 }))
    ));

    let mut b = BytesMut::new();
    MovePlayerPos {
        position: DVec3::new(1.0, 64.0, 2.0),
        flags: MovePlayerFlags::ON_GROUND,
    }
    .encode(&mut b)
    .unwrap();
    assert!(matches!(
        decode_serverbound(ProtocolState::Play, MovePlayerPos::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::MovePlayerPos(_))
    ));

    let mut b = BytesMut::new();
    MovePlayerPosRot {
        position: DVec3::new(1.0, 64.0, 2.0),
        yaw: 45.0,
        pitch: -10.0,
        flags: MovePlayerFlags::ON_GROUND | MovePlayerFlags::HORIZONTAL_COLLISION,
    }
    .encode(&mut b)
    .unwrap();
    assert!(matches!(
        decode_serverbound(ProtocolState::Play, MovePlayerPosRot::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::MovePlayerPosRot(_))
    ));

    let mut b = BytesMut::new();
    MovePlayerRot {
        yaw: 90.0,
        pitch: 0.0,
        flags: MovePlayerFlags::empty(),
    }
    .encode(&mut b)
    .unwrap();
    assert!(matches!(
        decode_serverbound(ProtocolState::Play, MovePlayerRot::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::MovePlayerRot(_))
    ));

    let mut b = BytesMut::new();
    MovePlayerStatusOnly {
        flags: MovePlayerFlags::ON_GROUND,
    }
    .encode(&mut b)
    .unwrap();
    assert!(matches!(
        decode_serverbound(
            ProtocolState::Play,
            MovePlayerStatusOnly::PACKET_ID,
            b.freeze()
        )
        .unwrap(),
        DecodedServerbound::Play(PlayServerbound::MovePlayerStatusOnly(_))
    ));

    let mut b = BytesMut::new();
    PlayerInput {
        flags: PlayerInputFlags::FORWARD | PlayerInputFlags::SPRINT | PlayerInputFlags::JUMP,
    }
    .encode(&mut b)
    .unwrap();
    assert_eq!(
        decode_serverbound(ProtocolState::Play, PlayerInput::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::PlayerInput(PlayerInput {
            flags: PlayerInputFlags::FORWARD | PlayerInputFlags::SPRINT | PlayerInputFlags::JUMP,
        }))
    );

    let mut b = BytesMut::new();
    PlayerAction {
        status: PlayerActionStatus::SwapItemWithOffhand,
        location: BlockPos::new(10, 64, -5),
        face: BlockFace::Up,
        sequence: 3,
    }
    .encode(&mut b)
    .unwrap();
    // Verify 26.3 ordinal: SwapItemWithOffhand == 7 (after ChangeDestroyDirection == 1).
    assert_eq!(b[0], 7);
    assert!(matches!(
        decode_serverbound(ProtocolState::Play, PlayerAction::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::PlayerAction(PlayerAction {
            status: PlayerActionStatus::SwapItemWithOffhand,
            ..
        }))
    ));

    let mut b = BytesMut::new();
    PlayerAction {
        status: PlayerActionStatus::Stab,
        location: BlockPos::new(0, 64, 0),
        face: BlockFace::North,
        sequence: 4,
    }
    .encode(&mut b)
    .unwrap();
    assert_eq!(b[0], 8);
    assert!(matches!(
        decode_serverbound(ProtocolState::Play, PlayerAction::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::PlayerAction(PlayerAction {
            status: PlayerActionStatus::Stab,
            ..
        }))
    ));

    assert_eq!(
        decode_serverbound(ProtocolState::Play, PlayerLoaded::PACKET_ID, Bytes::new()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::PlayerLoaded(PlayerLoaded))
    );

    let mut b = BytesMut::new();
    ChatCommand {
        command: "찾기 성검".to_string(),
    }
    .encode(&mut b)
    .unwrap();
    assert_eq!(
        decode_serverbound(ProtocolState::Play, ChatCommand::PACKET_ID, b.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::ChatCommand(ChatCommand {
            command: "찾기 성검".to_string(),
        }))
    );

    // Graceful unknown C2S packet skip in every protocol state!
    let unknown_bytes = Bytes::from_static(&[0xDE, 0xAD, 0xBE, 0xEF]);
    for state in [
        ProtocolState::Handshake,
        ProtocolState::Status,
        ProtocolState::Login,
        ProtocolState::Configuration,
        ProtocolState::Play,
    ] {
        let decoded = decode_serverbound(state, 0x7FFF, unknown_bytes.clone()).unwrap();
        match decoded {
            DecodedServerbound::Handshake(HandshakeServerbound::Unknown { id, payload })
            | DecodedServerbound::Status(StatusServerbound::Unknown { id, payload })
            | DecodedServerbound::Login(LoginServerbound::Unknown { id, payload })
            | DecodedServerbound::Configuration(ConfigServerbound::Unknown { id, payload })
            | DecodedServerbound::Play(PlayServerbound::Unknown { id, payload }) => {
                assert_eq!(id, 0x7FFF);
                assert_eq!(payload, unknown_bytes);
            }
            other => panic!("expected Unknown in state {state:?}, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// 7. Display Entity delta encoding, jitter prevention & pre-baked body slicing
// ---------------------------------------------------------------------------

/// Helper to walk encoded Display metadata body and collect `(index, serializer_id)` pairs.
fn inspect_metadata_entries(body: &[u8]) -> Vec<(u8, i32)> {
    let mut r = PacketReader::new(body);
    let mut entries = Vec::new();
    loop {
        let index = r.read_u8().expect("metadata index or 0xFF terminator");
        if index == metadata_index::TERMINATOR {
            assert!(
                r.is_empty(),
                "trailing bytes after 0xFF metadata terminator"
            );
            break;
        }
        let serializer = r.read_varint().expect("metadata serializer");
        entries.push((index, serializer));
        match serializer {
            metadata_serializer::BYTE => {
                r.read_u8().unwrap();
            }
            metadata_serializer::VARINT | metadata_serializer::BLOCK_STATE => {
                r.read_varint().unwrap();
            }
            metadata_serializer::FLOAT => {
                r.read_f32().unwrap();
            }
            metadata_serializer::VECTOR3 => {
                r.read_vec3().unwrap();
            }
            metadata_serializer::QUATERNION => {
                r.read_quat().unwrap();
            }
            metadata_serializer::TEXT_COMPONENT => {
                NbtTag::decode_network(&mut r).unwrap();
            }
            metadata_serializer::SLOT => {
                let count = r.read_varint().unwrap();
                if count > 0 {
                    let _item_id = r.read_varint().unwrap();
                    let added = r.read_varint().unwrap();
                    let removed = r.read_varint().unwrap();
                    assert_eq!(removed, 0);
                    for _ in 0..added {
                        let comp_id = r.read_varint().unwrap();
                        if comp_id == registries::data_component_type::ITEM_MODEL {
                            let _ = r.read_identifier().unwrap();
                        } else if comp_id == registries::data_component_type::CUSTOM_MODEL_DATA {
                            let nf = r.read_varint().unwrap();
                            for _ in 0..nf {
                                r.read_f32().unwrap();
                            }
                            let nb = r.read_varint().unwrap();
                            for _ in 0..nb {
                                r.read_bool().unwrap();
                            }
                            let ns = r.read_varint().unwrap();
                            for _ in 0..ns {
                                r.read_string(32767).unwrap();
                            }
                            let nc = r.read_varint().unwrap();
                            for _ in 0..nc {
                                r.read_i32().unwrap();
                            }
                        } else if comp_id == registries::data_component_type::DYED_COLOR {
                            r.read_i32().unwrap();
                        } else {
                            panic!("unexpected component id {comp_id}");
                        }
                    }
                }
            }
            other => panic!("unexpected serializer {other}"),
        }
    }
    entries
}

#[test]
fn display_empty_delta_emits_nothing() {
    let delta = DisplayMetadataDelta::new();
    assert_eq!(delta.dirty, DisplayDirtyMask::empty());
    let mut buf = BytesMut::new();
    assert!(!delta.encode_metadata_body(&mut buf).unwrap());
    assert!(buf.is_empty());
    assert!(delta.bake_body().unwrap().is_none());
    assert!(!delta.encode_set_entity_data(10, &mut buf).unwrap());
    assert!(buf.is_empty());
}

#[test]
fn display_non_transform_update_omits_interpolation_delay_and_right_rotation() {
    let mut delta = DisplayMetadataDelta::new();
    delta
        .set_interpolation_delay(0)
        .set_text(NbtTag::text_literal("웨이포인트 42m"))
        .set_text_background(0x8000_0000_u32 as i32)
        .set_text_opacity(-1)
        .set_text_style_flags(TextDisplayStyleFlags::SEE_THROUGH | TextDisplayStyleFlags::SHADOW)
        .set_billboard(DisplayBillboard::Center)
        .set_view_range(4.0);

    let mut body = BytesMut::new();
    assert!(delta.encode_metadata_body(&mut body).unwrap());
    let entries = inspect_metadata_entries(&body);

    // Must NOT contain interpolation_delay (index 8) because no transform field changed!
    assert!(
        !entries
            .iter()
            .any(|&(idx, _)| idx == metadata_index::INTERPOLATION_DELAY),
        "non-transform update MUST NOT emit interpolation_delay (causes client jitter!)"
    );
    // Must NEVER contain right_rotation (index 14).
    assert!(
        !entries.iter().any(|&(idx, _)| idx == 14),
        "right_rotation (14) must be omitted by design"
    );
    // Must contain only the exact 6 dirty fields.
    let indices: Vec<u8> = entries.iter().map(|&(idx, _)| idx).collect();
    assert_eq!(
        indices,
        vec![
            metadata_index::BILLBOARD,
            metadata_index::VIEW_RANGE,
            metadata_index::TEXT_CONTENT,
            metadata_index::TEXT_BACKGROUND_COLOR,
            metadata_index::TEXT_OPACITY,
            metadata_index::TEXT_STYLE_FLAGS,
        ]
    );
}

#[test]
fn display_culling_width_and_height_dirty_independently() {
    let mut width_only = DisplayMetadataDelta::new();
    width_only.set_culling_width(2.5);
    let mut body = BytesMut::new();
    assert!(width_only.encode_metadata_body(&mut body).unwrap());
    let indices: Vec<u8> = inspect_metadata_entries(&body)
        .into_iter()
        .map(|(idx, _)| idx)
        .collect();
    assert_eq!(indices, vec![metadata_index::CULLING_WIDTH]);

    let mut height_only = DisplayMetadataDelta::new();
    height_only.set_culling_height(4.0);
    body.clear();
    assert!(height_only.encode_metadata_body(&mut body).unwrap());
    let indices: Vec<u8> = inspect_metadata_entries(&body)
        .into_iter()
        .map(|(idx, _)| idx)
        .collect();
    assert_eq!(indices, vec![metadata_index::CULLING_HEIGHT]);
}

#[test]
fn display_transform_update_emits_interpolation_delay_only_for_changed_fields() {
    let mut delta = DisplayMetadataDelta::new();
    delta
        .set_interpolation_delay(0)
        .set_interpolation_duration(2)
        .set_left_rotation(Quat::from_rotation_y(0.5));

    let mut body = BytesMut::new();
    assert!(delta.encode_metadata_body(&mut body).unwrap());
    let entries = inspect_metadata_entries(&body);
    let indices: Vec<u8> = entries.iter().map(|&(idx, _)| idx).collect();

    assert_eq!(
        indices,
        vec![
            metadata_index::INTERPOLATION_DELAY,
            metadata_index::INTERPOLATION_DURATION,
            metadata_index::LEFT_ROTATION,
        ]
    );
    // Unchanged translation (11), scale (12), and omitted right_rotation (14) are NOT sent!
    assert!(!indices.contains(&metadata_index::TRANSLATION));
    assert!(!indices.contains(&metadata_index::SCALE));
    assert!(!indices.contains(&14));
}

#[test]
fn display_item_data_component_patch_and_prebaked_body_slicing() {
    let slot = ItemDisplaySlot::new(registries::item::PAPER)
        .with_item_model(Identifier::new("sd", "weapons/flame_blade").unwrap())
        .with_custom_model_data(CustomModelData::from_float(1042.0))
        .with_dyed_color(DyedColor::from_rgb(0xFF, 0x80, 0x20));

    let mut delta = DisplayMetadataDelta::new();
    delta
        .set_translation(Vec3::new(0.0, 1.25, 0.0))
        .set_scale(Vec3::splat(2.0))
        .set_left_rotation(Quat::from_rotation_y(1.0))
        .set_brightness(DisplayBrightness::FULLBRIGHT)
        .set_culling_bounds(3.0, 3.0)
        .set_item_stack(slot)
        .set_item_display_transform(ItemDisplayTransform::Fixed);

    // Pre-bake body once.
    let prebaked = delta.bake_body().unwrap().expect("non-empty delta");
    let entries = inspect_metadata_entries(&prebaked);
    assert!(
        entries
            .iter()
            .any(|&(idx, _)| idx == metadata_index::INTERPOLATION_DELAY)
    );
    assert!(
        entries
            .iter()
            .any(|&(idx, _)| idx == metadata_index::ITEM_STACK)
    );
    assert!(!entries.iter().any(|&(idx, _)| idx == 14));

    // Reuse pre-baked slice across multiple entity IDs with zero floating-point math.
    for entity_id in [1, 128, 99_999] {
        let mut expected = BytesMut::new();
        delta
            .encode_set_entity_data(entity_id, &mut expected)
            .unwrap();

        let mut fast = BytesMut::new();
        encode_set_entity_data_with_prebaked_body(entity_id, &prebaked, &mut fast);
        assert_eq!(fast, expected);

        let mut via_struct = BytesMut::new();
        SetEntityData {
            entity_id,
            metadata_body: prebaked.clone(),
        }
        .encode(&mut via_struct)
        .unwrap();
        assert_eq!(via_struct, expected);

        // Framed pre-baked encoding roundtrips through PacketFramer cleanly.
        let framer = PacketFramer::new();
        let mut scratch = BytesMut::new();
        let mut framed = BytesMut::new();
        encode_framed_set_entity_data_with_prebaked_body(
            &framer,
            entity_id,
            &prebaked,
            &mut scratch,
            &mut framed,
        )
        .unwrap();
        let raw = framer.try_decode_frame(&mut framed).unwrap().unwrap();
        assert_eq!(raw.id, SetEntityData::PACKET_ID);
        assert_eq!(&raw.payload[..], &expected[..]);
    }
}

#[test]
fn display_entity_lifecycle_and_movement_packets() {
    // Verify 26.3 AddEntity field order: id, uuid, type, pos, LpVec3(velocity), pitch, yaw, head_yaw, data.
    let mut add_buf = BytesMut::new();
    let entity_uuid = Uuid::new_v4();
    AddEntity::item_display(10, entity_uuid, DVec3::new(1.0, 65.0, -2.0))
        .encode(&mut add_buf)
        .unwrap();
    {
        let mut r = PacketReader::new(&add_buf);
        assert_eq!(r.read_varint().unwrap(), 10);
        assert_eq!(r.read_uuid().unwrap(), entity_uuid);
        assert_eq!(
            r.read_varint().unwrap(),
            registries::entity_type::ITEM_DISPLAY
        );
        assert_eq!(r.read_dvec3().unwrap(), DVec3::new(1.0, 65.0, -2.0));
        assert_eq!(r.read_lp_vec3().unwrap(), DVec3::ZERO); // 1 byte 0x00 right after pos!
        assert_eq!(r.read_angle().unwrap(), Angle(0));
        assert_eq!(r.read_angle().unwrap(), Angle(0));
        assert_eq!(r.read_angle().unwrap(), Angle(0));
        assert_eq!(r.read_varint().unwrap(), 0);
        assert!(r.is_empty());
    }

    let mut buf = BytesMut::new();
    AddEntity::text_display(11, Uuid::new_v4(), DVec3::new(1.0, 67.0, -2.0))
        .encode(&mut buf)
        .unwrap();
    AddEntity::block_display(12, Uuid::new_v4(), DVec3::new(1.0, 64.0, -2.0))
        .encode(&mut buf)
        .unwrap();
    SetPassengers {
        vehicle_entity_id: 1,
        passenger_ids: vec![11],
    }
    .encode(&mut buf)
    .unwrap();
    RemoveEntities {
        entity_ids: vec![10, 11, 12],
    }
    .encode(&mut buf)
    .unwrap();

    // Relative movement within [-8, 8) succeeds; >= 8.0 returns None (caller uses TeleportEntity).
    let mv = MoveEntityPos::from_delta(10, DVec3::new(0.5, -0.25, 1.0), true).unwrap();
    assert_eq!(
        mv.delta,
        VecDelta::Linear {
            delta_x: 2048,
            delta_y: -1024,
            delta_z: 4096,
        }
    );
    let mut mv_buf = BytesMut::new();
    mv.encode(&mut mv_buf).unwrap();
    {
        let mut r = PacketReader::new(&mv_buf);
        assert_eq!(r.read_varint().unwrap(), 10);
        assert_eq!(r.read_varint().unwrap(), 1); // (0 << 1) | on_ground(1)
        assert_eq!(r.read_i16().unwrap(), 2048);
        assert_eq!(r.read_i16().unwrap(), -1024);
        assert_eq!(r.read_i16().unwrap(), 4096);
        assert!(r.is_empty());
    }
    assert!(MoveEntityPos::from_delta(10, DVec3::new(8.0, 0.0, 0.0), false).is_none());

    // Stepped VecDelta encoding check.
    let stepped = MoveEntityPos {
        entity_id: 10,
        delta: VecDelta::Stepped(vec![
            DeltaStep {
                tick_offset: 1,
                delta_x: 100,
                delta_y: 0,
                delta_z: -50,
            },
            DeltaStep {
                tick_offset: 2,
                delta_x: 200,
                delta_y: 10,
                delta_z: -100,
            },
        ]),
        on_ground: false,
    };
    let mut step_buf = BytesMut::new();
    stepped.encode(&mut step_buf).unwrap();
    {
        let mut r = PacketReader::new(&step_buf);
        assert_eq!(r.read_varint().unwrap(), 10);
        assert_eq!(r.read_varint().unwrap(), 2 << 1); // step_count = 2, on_ground = false
        assert_eq!(r.read_varint().unwrap(), 1);
        assert_eq!(r.read_i16().unwrap(), 100);
        assert_eq!(r.read_i16().unwrap(), 0);
        assert_eq!(r.read_i16().unwrap(), -50);
        assert_eq!(r.read_varint().unwrap(), 2);
        assert_eq!(r.read_i16().unwrap(), 200);
        assert_eq!(r.read_i16().unwrap(), 10);
        assert_eq!(r.read_i16().unwrap(), -100);
        assert!(r.is_empty());
    }

    let mv_rot = MoveEntityPosRot::from_delta(
        10,
        DVec3::new(0.125, 0.0, 0.0),
        Angle::from_degrees(90.0),
        Angle::from_degrees(0.0),
        false,
    )
    .unwrap();
    let mut mv_rot_buf = BytesMut::new();
    mv_rot.encode(&mut mv_rot_buf).unwrap();
    {
        let mut r = PacketReader::new(&mv_rot_buf);
        assert_eq!(r.read_varint().unwrap(), 10);
        assert_eq!(r.read_varint().unwrap(), 0); // (0 << 1) | on_ground(0)
        assert_eq!(r.read_i16().unwrap(), 512);
        assert_eq!(r.read_i16().unwrap(), 0);
        assert_eq!(r.read_i16().unwrap(), 0);
        assert_eq!(r.read_angle().unwrap(), Angle::from_degrees(90.0));
        assert_eq!(r.read_angle().unwrap(), Angle::from_degrees(0.0));
        assert!(r.is_empty());
    }

    TeleportEntity {
        entity_id: 10,
        position: DVec3::new(100.0, 70.0, -200.0),
        delta_movement: DVec3::ZERO,
        yaw: 180.0,
        pitch: 0.0,
        flags: PlayerPositionFlags::empty(),
        on_ground: false,
    }
    .encode(&mut buf)
    .unwrap();

    assert!(!buf.is_empty());
}

// ---------------------------------------------------------------------------
// 7. Stage 2: Custom Biome 26.3 NBT, Full LevelChunkWithLight, Block Revert & Block States
// ---------------------------------------------------------------------------

#[test]
fn custom_biome_26_3_nbt_matches_network_codec_and_roundtrips() {
    let biome: CustomBiomeNbt = BiomeVisuals {
        has_precipitation: false,
        temperature: 0.4,
        downfall: 0.0,
        temperature_modifier: BiomeTemperatureModifier::Frozen,
        sky_color: 0x1A102B,
        fog_color: 0x26173D,
        water_color: 0x3D2C6E,
        water_fog_color: 0x120A24,
        cloud_color: Some(0x80442266),
        grass_color: Some(0x4A6B52),
        foliage_color: Some(0x3E5A44),
        dry_foliage_color: Some(0x6E513A),
        grass_color_modifier: GrassColorModifier::DarkForest,
    };

    let compound = biome.to_compound();
    assert_eq!(compound.get("has_precipitation"), Some(&NbtTag::Byte(0)));
    assert_eq!(compound.get("temperature"), Some(&NbtTag::Float(0.4)));
    assert_eq!(compound.get("downfall"), Some(&NbtTag::Float(0.0)));
    assert_eq!(
        compound.get("temperature_modifier"),
        Some(&NbtTag::String("frozen".to_string()))
    );

    let Some(NbtTag::Compound(effects)) = compound.get("effects") else {
        panic!("effects compound missing");
    };
    assert_eq!(
        effects.get("water_color"),
        Some(&NbtTag::String("#3d2c6e".to_string()))
    );
    assert_eq!(
        effects.get("grass_color"),
        Some(&NbtTag::String("#4a6b52".to_string()))
    );
    assert_eq!(
        effects.get("foliage_color"),
        Some(&NbtTag::String("#3e5a44".to_string()))
    );
    assert_eq!(
        effects.get("dry_foliage_color"),
        Some(&NbtTag::String("#6e513a".to_string()))
    );
    assert_eq!(
        effects.get("grass_color_modifier"),
        Some(&NbtTag::String("dark_forest".to_string()))
    );

    let Some(NbtTag::Compound(attrs)) = compound.get("attributes") else {
        panic!("attributes compound missing");
    };
    assert_eq!(
        attrs.get("minecraft:visual/sky_color"),
        Some(&NbtTag::String("#1a102b".to_string()))
    );
    assert_eq!(
        attrs.get("minecraft:visual/fog_color"),
        Some(&NbtTag::String("#26173d".to_string()))
    );
    assert_eq!(
        attrs.get("minecraft:visual/water_fog_color"),
        Some(&NbtTag::String("#120a24".to_string()))
    );
    assert_eq!(
        attrs.get("minecraft:visual/cloud_color"),
        Some(&NbtTag::String("#80442266".to_string()))
    );

    // 24-bit RGB cloud_color automatically sets alpha = 0xFF; 0 stays transparent #00000000.
    let rgb_cloud = BiomeVisuals {
        cloud_color: Some(0x112233),
        ..BiomeVisuals::default()
    }
    .to_compound();
    let Some(NbtTag::Compound(rgb_attrs)) = rgb_cloud.get("attributes") else {
        panic!("attributes missing");
    };
    assert_eq!(
        rgb_attrs.get("minecraft:visual/cloud_color"),
        Some(&NbtTag::String("#ff112233".to_string()))
    );
    let zero_cloud = BiomeVisuals {
        cloud_color: Some(0),
        ..BiomeVisuals::default()
    }
    .to_compound();
    let Some(NbtTag::Compound(zero_attrs)) = zero_cloud.get("attributes") else {
        panic!("attributes missing");
    };
    assert_eq!(
        zero_attrs.get("minecraft:visual/cloud_color"),
        Some(&NbtTag::String("#00000000".to_string()))
    );

    // Encode inside RegistryData and verify Network NBT roundtrip.
    let entry = biome.to_registry_entry(Identifier::new("sddun", "floor01_abyss").unwrap());
    let mut wire = BytesMut::new();
    RegistryData {
        registry_id: Identifier::minecraft("worldgen/biome").unwrap(),
        entries: vec![entry],
    }
    .encode(&mut wire)
    .unwrap();

    let mut r = PacketReader::new(&wire);
    assert_eq!(
        r.read_identifier().unwrap().as_str(),
        "minecraft:worldgen/biome"
    );
    assert_eq!(r.read_varint().unwrap(), 1);
    assert_eq!(r.read_identifier().unwrap().as_str(), "sddun:floor01_abyss");
    assert!(r.read_bool().unwrap());
    let decoded_tag = NbtTag::decode_network(&mut r).unwrap();
    assert_eq!(decoded_tag, NbtTag::Compound(compound));
    assert!(r.is_empty());
}

#[test]
fn non_spanning_bit_packing_and_heightmaps_match_26_3() {
    for bits in [1u8, 2, 3, 4, 5, 6, 8, 9, 15, 16] {
        let max_val = (1u32 << bits) - 1;
        let count = 257;
        let input: Vec<u32> = (0..count)
            .map(|i| ((i as u32) * 37 + 11) & max_val)
            .collect();
        let packed = pack_non_spanning_longs(&input, bits);
        assert_eq!(packed.len(), packed_long_count(count, bits));
        let unpacked = unpack_non_spanning_longs(&packed, count, bits);
        assert_eq!(unpacked, input, "mismatch for bits={bits}");
    }

    // 384-block-tall world heightmap: ceil_log2(385) = 9 bits, 7 values/long, ceil(256/7) = 37 longs.
    assert_eq!(ceil_log2(DEFAULT_WORLD_HEIGHT as usize + 1), 9);
    let mut heights = [0u32; 256];
    for z in 0..16 {
        for x in 0..16 {
            heights[heightmap_column_index(x, z)] = (64 + x + z * 4) as u32;
        }
    }
    let packed_hm = pack_heightmap(&heights, DEFAULT_WORLD_HEIGHT);
    assert_eq!(packed_hm.len(), 37);
    let packed_u64: Vec<u64> = packed_hm.iter().map(|&w| w as u64).collect();
    let unpacked_hm = unpack_non_spanning_longs(&packed_u64, 256, 9);
    assert_eq!(unpacked_hm.as_slice(), &heights[..]);
}

#[test]
fn level_chunk_with_light_full_encoder_wire_verification() {
    // 1. Verify empty_void produces exact 26.3 empty-chunk bytes.
    let void_chunk = LevelChunkWithLightRaw::empty_void(2, -3, DEFAULT_SECTION_COUNT);
    assert_eq!(void_chunk.chunk_x, 2);
    assert_eq!(void_chunk.chunk_z, -3);
    {
        let mut r = PacketReader::new(&void_chunk.raw_body);
        assert_eq!(r.read_varint().unwrap(), 0); // 0 heightmaps
        let sec_bytes = r.read_prefixed_bytes(4096).unwrap();
        assert_eq!(sec_bytes.len(), DEFAULT_SECTION_COUNT * 8);
        assert_eq!(r.read_varint().unwrap(), 0); // 0 block entities
        for _ in 0..4 {
            assert_eq!(r.read_varint().unwrap(), 0); // 4 empty BitSets
        }
        assert_eq!(r.read_varint().unwrap(), 0); // 0 sky updates
        assert_eq!(r.read_varint().unwrap(), 0); // 0 block updates
        assert!(r.is_empty());
    }

    // 2. Build a full chunk with SingleValue, Indirect (4-bit), Direct (>256 unique states),
    //    Indirect biomes (2-bit), Heightmaps, BlockEntities (None & Some NBT), and Light sections.
    let mut indirect_blocks = [blocks::AIR; SECTION_BLOCK_COUNT];
    indirect_blocks[block_section_index(0, 0, 0)] = blocks::STONE;
    indirect_blocks[block_section_index(1, 0, 0)] = blocks::DIRT;
    indirect_blocks[block_section_index(2, 0, 0)] = blocks::WATER;
    let indirect_palette = BlockStatePalette::from_states(&indirect_blocks);
    assert!(matches!(
        indirect_palette,
        BlockStatePalette::Indirect {
            bits_per_entry: 4,
            ..
        }
    ));

    let mut direct_blocks = [blocks::AIR; SECTION_BLOCK_COUNT];
    for (i, slot) in direct_blocks.iter_mut().enumerate().take(300) {
        *slot = i as i32;
    }
    let direct_palette = BlockStatePalette::from_states(&direct_blocks);
    let expected_direct_bits = global_block_state_bits();
    assert!(matches!(
        direct_palette,
        BlockStatePalette::Direct { bits_per_entry, .. } if bits_per_entry == expected_direct_bits
    ));

    let mut mixed_biomes = [0i32; SECTION_BIOME_COUNT];
    mixed_biomes[biome_section_index(0, 0, 0)] = 0;
    mixed_biomes[biome_section_index(1, 0, 0)] = 1;
    mixed_biomes[biome_section_index(2, 0, 0)] = 2;
    let biome_pal = BiomePalette::from_biomes(&mixed_biomes, 64);
    assert!(matches!(
        biome_pal,
        BiomePalette::Indirect {
            bits_per_entry: 2,
            ..
        }
    ));

    let mut sections = vec![ChunkSectionData::empty_air(0); DEFAULT_SECTION_COUNT];
    sections[8] = ChunkSectionData {
        non_empty_block_count: 3,
        fluid_count: 1,
        block_states: indirect_palette,
        biomes: biome_pal,
    };
    sections[9] = ChunkSectionData {
        non_empty_block_count: 299,
        fluid_count: 0,
        block_states: direct_palette,
        biomes: BiomePalette::SingleValue(1),
    };

    let mut sky_sections: Vec<Option<[u8; LIGHT_SECTION_BYTES]>> =
        vec![None; DEFAULT_LIGHT_SECTION_COUNT];
    let mut block_sections: Vec<Option<[u8; LIGHT_SECTION_BYTES]>> =
        vec![None; DEFAULT_LIGHT_SECTION_COUNT];
    sky_sections[0] = Some([0u8; LIGHT_SECTION_BYTES]); // all-zero -> empty_sky_y_mask!
    sky_sections[9] = Some([0xFFu8; LIGHT_SECTION_BYTES]); // full sky light
    block_sections[9] = Some([0x0Fu8; LIGHT_SECTION_BYTES]); // alternating block light 15/0
    let light = LightUpdateData::from_sections(&sky_sections, &block_sections);
    assert!(light.empty_sky_y_mask.get(0));
    assert!(!light.sky_y_mask.get(0));
    assert!(light.sky_y_mask.get(9));
    assert_eq!(light.sky_updates.len(), 1);
    assert!(light.block_y_mask.get(9));
    assert_eq!(light.block_updates.len(), 1);

    let heights = [129u32; 256];
    let chunk = ChunkPacketData {
        chunk_x: -1,
        chunk_z: 4,
        heightmaps: vec![
            (
                HeightmapType::WorldSurface,
                pack_heightmap(&heights, DEFAULT_WORLD_HEIGHT),
            ),
            (
                HeightmapType::MotionBlocking,
                pack_heightmap(&heights, DEFAULT_WORLD_HEIGHT),
            ),
        ],
        sections,
        block_entities: vec![
            BlockEntityData {
                local_x: 3,
                y: 64,
                local_z: 11,
                block_entity_type: 1,
                nbt: None,
            },
            BlockEntityData {
                local_x: 5,
                y: 65,
                local_z: 2,
                block_entity_type: 2,
                nbt: Some(NbtTag::Compound(
                    NbtCompound::new().with("id", NbtTag::String("minecraft:sign".into())),
                )),
            },
        ],
        light,
    };

    let mut wire = BytesMut::new();
    chunk.encode(&mut wire).unwrap();

    // Parse back every single byte to prove 100% conformance with 26.3 wire codecs.
    let mut r = PacketReader::new(&wire);
    assert_eq!(r.read_i32().unwrap(), -1);
    assert_eq!(r.read_i32().unwrap(), 4);

    // Heightmaps map
    assert_eq!(r.read_varint().unwrap(), 2);
    assert_eq!(r.read_varint().unwrap(), HeightmapType::WorldSurface as i32);
    assert_eq!(r.read_varint().unwrap(), 37);
    for _ in 0..37 {
        let _ = r.read_i64().unwrap();
    }
    assert_eq!(
        r.read_varint().unwrap(),
        HeightmapType::MotionBlocking as i32
    );
    assert_eq!(r.read_varint().unwrap(), 37);
    for _ in 0..37 {
        let _ = r.read_i64().unwrap();
    }

    // Sections byte buffer
    let sec_bytes = r.read_prefixed_bytes(2_097_152).unwrap();
    let mut sr = PacketReader::new(sec_bytes);
    for sec_idx in 0..DEFAULT_SECTION_COUNT {
        let non_empty = sr.read_i16().unwrap();
        let fluid = sr.read_i16().unwrap();
        let bpe = sr.read_u8().unwrap();
        if sec_idx == 8 {
            assert_eq!(non_empty, 3);
            assert_eq!(fluid, 1);
            assert_eq!(bpe, 4);
            let pal_len = sr.read_varint().unwrap();
            assert_eq!(pal_len, 4);
            let mut pal = Vec::new();
            for _ in 0..pal_len {
                pal.push(sr.read_varint().unwrap());
            }
            // Fixed-size long array: NO length VarInt prefix!
            let long_count = packed_long_count(SECTION_BLOCK_COUNT, 4);
            let mut longs = Vec::with_capacity(long_count);
            for _ in 0..long_count {
                longs.push(sr.read_i64().unwrap() as u64);
            }
            let unpacked = unpack_non_spanning_longs(&longs, SECTION_BLOCK_COUNT, 4);
            assert_eq!(
                pal[unpacked[block_section_index(0, 0, 0)] as usize],
                blocks::STONE
            );
            assert_eq!(
                pal[unpacked[block_section_index(2, 0, 0)] as usize],
                blocks::WATER
            );

            // Biomes: 2-bit indirect
            assert_eq!(sr.read_u8().unwrap(), 2);
            let bpal_len = sr.read_varint().unwrap();
            assert_eq!(bpal_len, 3);
            for _ in 0..bpal_len {
                let _ = sr.read_varint().unwrap();
            }
            for _ in 0..packed_long_count(SECTION_BIOME_COUNT, 2) {
                let _ = sr.read_i64().unwrap();
            }
        } else if sec_idx == 9 {
            assert_eq!(non_empty, 299);
            assert_eq!(fluid, 0);
            assert_eq!(bpe, expected_direct_bits);
            // Direct palette: NO palette list, NO length VarInt prefix!
            let long_count = packed_long_count(SECTION_BLOCK_COUNT, expected_direct_bits);
            let mut longs = Vec::with_capacity(long_count);
            for _ in 0..long_count {
                longs.push(sr.read_i64().unwrap() as u64);
            }
            let unpacked =
                unpack_non_spanning_longs(&longs, SECTION_BLOCK_COUNT, expected_direct_bits);
            assert_eq!(unpacked[0], 0);
            assert_eq!(unpacked[299], 299);

            // SingleValue biome
            assert_eq!(sr.read_u8().unwrap(), 0);
            assert_eq!(sr.read_varint().unwrap(), 1);
        } else {
            assert_eq!(non_empty, 0);
            assert_eq!(fluid, 0);
            assert_eq!(bpe, 0);
            assert_eq!(sr.read_varint().unwrap(), blocks::AIR);
            assert_eq!(sr.read_u8().unwrap(), 0);
            assert_eq!(sr.read_varint().unwrap(), 0);
        }
    }
    assert!(
        sr.is_empty(),
        "section buffer must have zero trailing bytes"
    );

    // Block entities
    assert_eq!(r.read_varint().unwrap(), 2);
    assert_eq!(r.read_u8().unwrap(), (3 << 4) | 11);
    assert_eq!(r.read_i16().unwrap(), 64);
    assert_eq!(r.read_varint().unwrap(), 1);
    assert_eq!(NbtTag::decode_optional_network(&mut r).unwrap(), None);

    assert_eq!(r.read_u8().unwrap(), (5 << 4) | 2);
    assert_eq!(r.read_i16().unwrap(), 65);
    assert_eq!(r.read_varint().unwrap(), 2);
    assert!(NbtTag::decode_optional_network(&mut r).unwrap().is_some());

    // Light data (`ByteBufCodecs.BIT_SET`: VarInt byte-len + trimmed LE bytes)
    let sky_mask = r.read_bitset_bytes(32).unwrap();
    let block_mask = r.read_bitset_bytes(32).unwrap();
    let empty_sky_mask = r.read_bitset_bytes(32).unwrap();
    let empty_block_mask = r.read_bitset_bytes(32).unwrap();
    assert!(sky_mask.get(9));
    assert!(block_mask.get(9));
    assert!(empty_sky_mask.get(0));
    assert!(!empty_block_mask.get(0));

    assert_eq!(r.read_varint().unwrap(), 1);
    assert_eq!(
        r.read_prefixed_bytes(LIGHT_SECTION_BYTES).unwrap(),
        &[0xFFu8; LIGHT_SECTION_BYTES]
    );
    assert_eq!(r.read_varint().unwrap(), 1);
    assert_eq!(
        r.read_prefixed_bytes(LIGHT_SECTION_BYTES).unwrap(),
        &[0x0Fu8; LIGHT_SECTION_BYTES]
    );
    assert!(r.is_empty());

    // Exact 26.3 byte-vector test for LightUpdateData (ByteBufCodecs.BIT_SET):
    // 26 set sky light sections (bits 0..26 = 0x03FF_FFFF) -> `04 FF FF FF 03`!
    let full_sky = LightUpdateData::full_bright_sky(DEFAULT_LIGHT_SECTION_COUNT);
    let mut light_wire = BytesMut::new();
    full_sky.encode_to(&mut light_wire).unwrap();
    // 1) sky_y_mask = 26 bits set -> [0x04, 0xFF, 0xFF, 0xFF, 0x03]
    assert_eq!(&light_wire[0..5], &[0x04, 0xFF, 0xFF, 0xFF, 0x03]);
    // 2) block_y_mask = empty -> [0x00]
    assert_eq!(light_wire[5], 0x00);
    // 3) empty_sky_y_mask = empty -> [0x00]
    assert_eq!(light_wire[6], 0x00);
    // 4) empty_block_y_mask = 26 bits set -> [0x04, 0xFF, 0xFF, 0xFF, 0x03]
    assert_eq!(&light_wire[7..12], &[0x04, 0xFF, 0xFF, 0xFF, 0x03]);
    // Roundtrip BitSet::write_byte_array / read_byte_array including bit clear trimming.
    let mut bs = BitSet::new();
    bs.set(9, true);
    let mut bs_buf = BytesMut::new();
    bs.write_byte_array(&mut bs_buf).unwrap();
    assert_eq!(&bs_buf[..], &[0x02, 0x00, 0x02]);
    bs.set(9, false);
    bs_buf.clear();
    bs.write_byte_array(&mut bs_buf).unwrap();
    assert_eq!(&bs_buf[..], &[0x00]);

    // Also confirm `to_raw_packet()` encodes identically to `ChunkPacketData::encode`.
    let raw_pkt = chunk.to_raw_packet().unwrap();
    let mut raw_wire = BytesMut::new();
    raw_pkt.encode(&mut raw_wire).unwrap();
    assert_eq!(raw_wire, wire);
}

#[test]
fn block_revert_and_use_item_on_packets_roundtrip() {
    assert_eq!(BlockChangedAck::PACKET_ID, 4);
    assert_eq!(BlockUpdate::PACKET_ID, 8);
    assert_eq!(UseItemOn::PACKET_ID, 66);
    assert_eq!(PlayerAction::PACKET_ID, 41);

    // BlockChangedAck
    let ack = BlockChangedAck { sequence: 17 };
    let mut buf = BytesMut::new();
    ack.encode(&mut buf).unwrap();
    let mut r = PacketReader::new(&buf);
    assert_eq!(BlockChangedAck::decode(&mut r).unwrap(), ack);
    assert!(r.is_empty());

    // BlockUpdate
    let upd = BlockUpdate {
        pos: BlockPos::new(-12, 64, 35),
        block_state_id: blocks::STONE,
    };
    buf.clear();
    upd.encode(&mut buf).unwrap();
    let mut r = PacketReader::new(&buf);
    assert_eq!(BlockUpdate::decode(&mut r).unwrap(), upd);
    assert!(r.is_empty());

    // UseItemOn (C2S)
    let use_on = UseItemOn {
        hand: InteractionHand::OffHand,
        location: BlockPos::new(10, 65, -4),
        face: BlockFace::North,
        cursor_x: 0.25,
        cursor_y: 0.75,
        cursor_z: 0.5,
        inside: false,
        world_border_hit: true,
        sequence: 42,
    };
    buf.clear();
    use_on.encode(&mut buf).unwrap();
    assert_eq!(
        decode_serverbound(ProtocolState::Play, UseItemOn::PACKET_ID, buf.freeze()).unwrap(),
        DecodedServerbound::Play(PlayServerbound::UseItemOn(use_on))
    );
}

#[test]
fn block_state_lookup_table_resolves_and_inspects_26_3_states() {
    // Works in both official-reports and fallback modes.
    assert_eq!(
        generated::resolve_block_state("minecraft:air", &[]),
        Some(0)
    );
    assert_eq!(
        generated::resolve_block_state("stone", &[]),
        Some(blocks::STONE)
    );
    assert_eq!(
        generated::block_state_info(blocks::STONE),
        Some(("minecraft:stone", &[][..]))
    );
    assert_eq!(
        generated::block_state_property(blocks::LIGHT, "level"),
        Some("15")
    );
    assert_eq!(
        generated::resolve_block_state(
            "minecraft:light",
            &[("level", "15"), ("waterlogged", "false")]
        ),
        Some(blocks::LIGHT)
    );
    assert_eq!(
        generated::resolve_block_state("minecraft:stone", &[("bogus", "1")]),
        None
    );

    // Full 35,723-state table MUST be available in BOTH official-reports mode AND fallback mode
    // (backed by checked-in `data/blocks_26_3.bin` when `generated/reports/blocks.json` is absent).
    assert_eq!(blocks::BLOCK_STATE_COUNT, 35_723);
    assert_eq!(global_block_state_bits(), 16);
    assert!(generated::resolve_block_state("minecraft:stone_bricks", &[]).is_some());
    assert!(generated::resolve_block_state("minecraft:chiseled_stone_bricks", &[]).is_some());

    // Partial properties inherit defaults (waterlogged=false, shape=straight).
    let north_top_slab =
        generated::resolve_block_state("minecraft:stone_slab", &[("type", "top")]).unwrap();
    assert_eq!(
        generated::block_state_property(north_top_slab, "type"),
        Some("top")
    );
    assert_eq!(
        generated::block_state_property(north_top_slab, "waterlogged"),
        Some("false")
    );

    let snow_5 = generated::resolve_block_state("snow", &[("layers", "5")]).unwrap();
    assert_eq!(generated::block_state_property(snow_5, "layers"), Some("5"));

    let light_12 = generated::resolve_block_state("minecraft:light", &[("level", "12")]).unwrap();
    assert_eq!(
        generated::block_state_property(light_12, "level"),
        Some("12")
    );
    assert_eq!(
        generated::block_state_property(light_12, "waterlogged"),
        Some("false")
    );

    let hanging_lantern =
        generated::resolve_block_state("minecraft:lantern", &[("hanging", "true")]).unwrap();
    assert_eq!(
        generated::block_state_property(hanging_lantern, "hanging"),
        Some("true")
    );

    // Roundtrip exact state resolution including non-cartesian blocks (`chest`, `piston_head`).
    for block_name in [
        "minecraft:oak_stairs",
        "minecraft:chest",
        "minecraft:piston_head",
        "minecraft:cobblestone_wall",
        "minecraft:oak_door",
        "minecraft:iron_chain",
    ] {
        let (min_id, max_id, _) = generated::block_state_range(block_name).unwrap();
        for id in min_id..=max_id {
            let (name, props) = generated::block_state_info(id).unwrap();
            assert_eq!(name, block_name);
            assert_eq!(
                generated::resolve_block_state(name, props),
                Some(id),
                "roundtrip failed for {name} state {id} props={props:?}"
            );
        }
    }
}
