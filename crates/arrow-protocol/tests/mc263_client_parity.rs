#![forbid(unsafe_code)]
//! Minecraft 26.3 (Protocol 777) golden wire parity test suite.
//!
//! Validates framing (VarInt21 3-byte hard cap, below/at threshold zlib compression,
//! independent stored-DEFLATE fixture, AES-128-CFB8 stream continuity across packet
//! and single-byte boundaries), Login/PlayLogin/Respawn/SetTime/PlayerInfoUpdate/
//! GameEvent/SetExperience/SetHealth/EntityEvent/ChunkPacketData/ContainerSetSlot codecs.

use arrow_protocol::{
    framing::{
        DEFAULT_MAX_FRAME_LEN, MAX_VARINT21_FRAME_LEN, PacketFramer, RawPacket, StreamCipher,
    },
    packets::{
        ClientboundPacket,
        chunk::{
            BiomePalette, BlockStatePalette, ChunkPacketData, ChunkSectionData,
            DEFAULT_SECTION_COUNT, HeightmapType, LIGHT_SECTION_BYTES, LightUpdateData,
            SECTION_BLOCK_COUNT, pack_heightmap, pack_non_spanning_longs,
            unpack_non_spanning_longs,
        },
        inventory::{ContainerSetSlot, ItemStack},
        login::{GameProfileProperty as LoginProperty, LoginCompression, LoginFinished},
        multiplayer::{
            AddedPlayer, GameMode, GameProfileProperty as ListProperty, PlayerInfoActions,
            PlayerInfoEntry, PlayerInfoUpdate,
        },
        play::{ClockNetworkState, CommonPlayerSpawnInfo, GameEvent, PlayLogin, Respawn, SetTime},
        vanilla_play::{EntityEventS2C, SetExperienceS2C, SetHealthS2C},
    },
    types::{BitSet, Identifier, PacketReader, ProtocolError},
};
use bytes::{Bytes, BytesMut};
use uuid::Uuid;

fn body<P: ClientboundPacket>(p: &P) -> BytesMut {
    let mut b = BytesMut::new();
    p.encode(&mut b).expect("encode body");
    b
}

fn frame_roundtrip(f: &PacketFramer, id: i32, payload: &[u8]) {
    let mut framed = BytesMut::new();
    f.encode_raw(id, payload, &mut framed).unwrap();
    let raw = f
        .try_decode_frame(&mut framed)
        .unwrap()
        .expect("complete frame");
    assert_eq!(raw, RawPacket::new(id, Bytes::copy_from_slice(payload)));
    assert!(framed.is_empty(), "frame trailing bytes");
}

fn expected_body<P: ClientboundPacket>(p: &P, want: &[u8]) {
    let encoded = body(p);
    assert_eq!(&encoded[..], want, "typed encoder body");
    let f = PacketFramer::new();
    let mut framed = BytesMut::new();
    f.encode_packet(p, &mut framed).unwrap();
    let raw = f.try_decode_frame(&mut framed).unwrap().unwrap();
    assert_eq!(raw.id, P::PACKET_ID);
    assert_eq!(&raw.payload[..], want);
    assert!(framed.is_empty());
}

fn varint_prefix(b: &[u8]) -> (usize, usize) {
    let mut v = 0usize;
    for (i, &x) in b.iter().take(3).enumerate() {
        v |= usize::from(x & 127) << (7 * i);
        if x & 128 == 0 {
            return (v, i + 1);
        }
    }
    panic!("expected VarInt21");
}

#[test]
fn framing_uncompressed_exact_and_partial() {
    let f = PacketFramer::new();
    assert_eq!(f.compression_threshold(), None);
    let mut b = BytesMut::new();
    f.encode_raw(0x7f, &[0x12, 0x34], &mut b).unwrap();
    assert_eq!(&b[..], &[3, 0x7f, 0x12, 0x34]);
    let mut partial = BytesMut::from(&b[..3]);
    let before = partial.clone();
    assert!(f.try_decode_frame(&mut partial).unwrap().is_none());
    assert_eq!(partial, before);
    partial.extend_from_slice(&b[3..]);
    assert_eq!(
        f.try_decode_frame(&mut partial).unwrap(),
        Some(RawPacket::new(0x7f, Bytes::from_static(&[0x12, 0x34])))
    );
    assert!(partial.is_empty());
}

#[test]
fn framing_below_threshold_uses_zero_data_length() {
    let mut f = PacketFramer::new();
    f.set_compression_threshold(Some(256));
    // Packet ID counts: 1 byte ID + 254-byte payload = 255.
    let payload = vec![0x55; 254];
    let mut b = BytesMut::new();
    f.encode_raw(7, &payload, &mut b).unwrap();
    let mut want = vec![0x80, 0x02, 0, 7];
    want.extend_from_slice(&payload);
    assert_eq!(&b[..], &want);
    frame_roundtrip(&f, 7, &payload);
}

#[test]
fn framing_exact_threshold_zlib_header_and_decode() {
    let mut f = PacketFramer::new();
    f.set_compression_threshold(Some(256));
    let mut b = BytesMut::new();
    let p = vec![0; 255];
    f.encode_raw(1, &p, &mut b).unwrap();
    let (n, h) = varint_prefix(&b);
    assert_eq!(n + h, b.len());
    assert_eq!(&b[h..h + 2], &[0x80, 0x02]);
    let raw = f.try_decode_frame(&mut b).unwrap().unwrap();
    assert_eq!(raw.id, 1);
    assert_eq!(&raw.payload[..], &p);
    assert!(b.is_empty());
}

#[test]
fn framing_known_stored_deflate_fixture() {
    let mut f = PacketFramer::new();
    f.set_compression_threshold(Some(256));
    // Independent synthetic zlib stored block: 256 bytes [1, 0 x 255].
    // Zlib header 78 01; final stored LEN=0100/NLEN=feff little endian; Adler-32 = 0x02000002.
    let mut b = BytesMut::from(&[0x8d, 2, 0x80, 2, 0x78, 1, 1, 0, 1, 0xff, 0xfe, 1][..]);
    b.extend_from_slice(&[0; 255]);
    b.extend_from_slice(&[2, 0, 0, 2]);
    assert_eq!(b.len(), 271);
    let raw = f.try_decode_frame(&mut b).unwrap().unwrap();
    assert_eq!(raw.id, 1);
    assert_eq!(&raw.payload[..], &[0; 255]);
    assert!(b.is_empty());
}

#[test]
fn framing_varint21_max_includes_id() {
    let mut f = PacketFramer::new();
    assert_eq!(DEFAULT_MAX_FRAME_LEN, 2_097_151);
    assert_eq!(MAX_VARINT21_FRAME_LEN, 2_097_151);
    // set_max_frame_len clamps above MAX_VARINT21_FRAME_LEN safely.
    f.set_max_frame_len(usize::MAX);
    let p = vec![0x33; DEFAULT_MAX_FRAME_LEN - 1];
    let mut b = BytesMut::new();
    f.encode_raw(1, &p, &mut b).unwrap();
    assert_eq!(&b[..3], &[0xff, 0xff, 0x7f]);
    assert_eq!(b.len(), DEFAULT_MAX_FRAME_LEN + 3);
    let raw = f.try_decode_frame(&mut b).unwrap().unwrap();
    assert_eq!(raw.id, 1);
    assert_eq!(&raw.payload[..], &p);
    assert!(b.is_empty());
}

#[test]
fn framing_varint21_limit_rejects_2097152_and_negative_packet_id() {
    let f = PacketFramer::new();
    let p = vec![0; DEFAULT_MAX_FRAME_LEN];
    let mut b = BytesMut::from(&[0x99][..]);
    let before = b.clone();
    assert!(matches!(
        f.encode_raw(1, &p, &mut b),
        Err(ProtocolError::FrameTooLarge {
            len: 2_097_152,
            max: 2_097_151
        })
    ));
    assert_eq!(b, before);
    assert!(f.encode_raw(-1, &[], &mut b).is_err());
    assert_eq!(b, before);

    let mut incoming = BytesMut::from(&[0x80, 0x80, 0x80, 1][..]);
    assert!(matches!(
        f.try_decode_frame(&mut incoming),
        Err(ProtocolError::FrameTooLarge {
            len: 2_097_152,
            max: 2_097_151
        })
    ));
}

#[test]
fn framing_rejects_four_byte_small_length_header() {
    // Non-canonical 4-byte VarInt encoding of value 1 MUST be rejected by VarInt21 guard.
    let f = PacketFramer::new();
    let mut b = BytesMut::from(&[0x81, 0x80, 0x80, 0, 1][..]);
    assert!(f.try_decode_frame(&mut b).is_err());
    // Also reject oversized uncompressed payload BEFORE compressing.
    let mut cf = PacketFramer::new();
    cf.set_compression_threshold(Some(64));
    cf.set_max_uncompressed_len(512);
    let huge = vec![0u8; 600];
    let mut out = BytesMut::new();
    assert!(matches!(
        cf.encode_raw(1, &huge, &mut out),
        Err(ProtocolError::FrameTooLarge { len: 601, max: 512 })
    ));
    assert!(out.is_empty());
}

#[test]
fn cfb8_stream_continuity_across_framed_packets() {
    let f = PacketFramer::new();
    let (mut a, mut b) = (BytesMut::new(), BytesMut::new());
    f.encode_raw(3, &[0xab, 0xcd], &mut a).unwrap();
    f.encode_raw(0x80, &[0xef], &mut b).unwrap();
    let mut both = a.to_vec();
    both.extend_from_slice(&b);
    // AES-128 encrypt(0^128, key=0^128) starts with 0x66, hence first CFB8 byte = first ^ 0x66.
    let key = [0u8; 16];
    let (mut single, _) = StreamCipher::new(&key).split();
    let (mut split, mut dec) = StreamCipher::new(&key).split();
    let mut expected = Vec::new();
    single.encrypt_append(&both, &mut expected);
    let mut actual = Vec::new();
    split.encrypt_append(&a, &mut actual);
    split.encrypt_append(&b, &mut actual);
    assert_eq!(actual, expected);
    assert_eq!(actual[0], both[0] ^ 0x66);
    let mut encrypted = BytesMut::from(actual.as_slice());
    dec.decrypt_in_place(&mut encrypted);
    assert_eq!(&encrypted[..], &both);
    assert_eq!(f.try_decode_frame(&mut encrypted).unwrap().unwrap().id, 3);
    assert_eq!(
        f.try_decode_frame(&mut encrypted).unwrap().unwrap().id,
        0x80
    );
    assert!(encrypted.is_empty());
}

#[test]
fn cfb8_continuity_under_one_byte_decrypt_boundaries() {
    let key = [0x42; 16];
    let (mut enc, _) = StreamCipher::new(&key).split();
    let (_, mut dec) = StreamCipher::new(&key).split();
    let plaintext = [
        0, 0x80, 0xff, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
    ];
    let mut ct = Vec::new();
    enc.encrypt_append(&plaintext, &mut ct);
    let mut restored = Vec::new();
    for x in ct {
        let mut one = BytesMut::from(&[x][..]);
        dec.decrypt_in_place(&mut one);
        restored.extend_from_slice(&one);
    }
    assert_eq!(&restored[..], &plaintext);
}

#[test]
fn login_compression_body_and_transition_framing() {
    let p = LoginCompression { threshold: 256 };
    expected_body(&p, &[0x80, 2]);
    let f = PacketFramer::new();
    let mut out = BytesMut::new();
    f.encode_packet(&p, &mut out).unwrap();
    let raw = f.try_decode_frame(&mut out).unwrap().unwrap();
    assert_eq!(raw.id, LoginCompression::PACKET_ID);
    assert_eq!(&raw.payload[..], &[0x80, 2]);
    assert!(out.is_empty());
}

fn string_fixture(out: &mut Vec<u8>, s: &str) {
    assert!(s.len() < 128);
    out.push(s.len() as u8);
    out.extend_from_slice(s.as_bytes());
}

#[test]
fn login_finished_uuid_name_properties_then_session() {
    let id = Uuid::from_bytes([0x11; 16]);
    let sid = Uuid::from_bytes([0x22; 16]);
    let p = LoginFinished {
        uuid: id,
        username: "Bob".into(),
        properties: vec![
            LoginProperty {
                name: "textures".into(),
                value: "v".into(),
                signature: Some("sig".into()),
            },
            LoginProperty {
                name: "note".into(),
                value: "x".into(),
                signature: None,
            },
        ],
        session_id: sid,
    };
    let mut want = vec![0x11; 16];
    want.extend_from_slice(b"\x03Bob\x02\x08textures\x01v\x01\x03sig\x04note\x01x\x00");
    want.extend_from_slice(&[0x22; 16]);
    expected_body(&p, &want);
}

fn dimension() -> Identifier {
    Identifier::parse("minecraft:overworld").unwrap()
}

fn spawn(previous: Option<u8>) -> CommonPlayerSpawnInfo {
    CommonPlayerSpawnInfo {
        dimension_type: 3,
        dimension_name: dimension(),
        hashed_seed: 0x0102030405060708,
        game_mode: 2,
        previous_game_mode: previous,
        is_debug: false,
        is_flat: true,
        death_location: None,
        portal_cooldown: 7,
        sea_level: 63,
    }
}

fn spawn_bytes(previous_marker: u8) -> Vec<u8> {
    let mut v = vec![3];
    string_fixture(&mut v, "minecraft:overworld");
    v.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 2, previous_marker, 0, 1, 0, 7, 63]);
    v
}

#[test]
fn play_login_12_fields_online_mode_before_secure_chat() {
    let p = PlayLogin {
        entity_id: 0x01020304,
        is_hardcore: true,
        dimension_names: vec![dimension()],
        max_players: 10,
        view_distance: 4,
        simulation_distance: 5,
        reduced_debug_info: true,
        enable_respawn_screen: false,
        do_limited_crafting: true,
        spawn_info: spawn(Some(1)),
        online_mode: true,
        enforces_secure_chat: false,
    };
    let mut v = vec![1, 2, 3, 4, 1, 1];
    string_fixture(&mut v, "minecraft:overworld");
    v.extend_from_slice(&[10, 4, 5, 1, 0, 1]);
    v.extend_from_slice(&spawn_bytes(2));
    v.extend_from_slice(&[1, 0]);
    expected_body(&p, &v);
}

#[test]
fn respawn_common_spawn_none_and_data_kept() {
    let p = Respawn {
        spawn_info: spawn(None),
        data_kept: 3,
    };
    let mut v = spawn_bytes(0);
    v.push(3);
    expected_body(&p, &v);
}

#[test]
fn respawn_common_spawn_some_zero_is_one() {
    let p = Respawn {
        spawn_info: spawn(Some(0)),
        data_kept: 1,
    };
    let mut v = spawn_bytes(1);
    v.push(1);
    expected_body(&p, &v);
}

#[test]
fn set_time_requested_raw_clock_id_and_state_order() {
    let p = SetTime {
        world_age: 0x0102030405060708,
        clock_updates: vec![(
            0,
            ClockNetworkState {
                total_ticks: 300,
                partial_tick: 0.5,
                rate: 1.5,
            },
        )],
    };
    expected_body(
        &p,
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 1, 0, 0xac, 2, 0x3f, 0, 0, 0, 0x3f, 0xc0, 0, 0,
        ],
    );
}

#[test]
fn set_time_distinct_clock_id_and_freeze() {
    let p = SetTime {
        world_age: 0,
        clock_updates: vec![(
            2,
            ClockNetworkState {
                total_ticks: 128,
                partial_tick: 0.25,
                rate: 0.0,
            },
        )],
    };
    expected_body(
        &p,
        &[
            0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 0x80, 1, 0x3e, 0x80, 0, 0, 0, 0, 0, 0,
        ],
    );
}

fn full_info() -> PlayerInfoEntry {
    PlayerInfoEntry {
        id: Uuid::from_bytes([0x33; 16]),
        add_player: Some(AddedPlayer {
            name: "Bob".into(),
            properties: vec![ListProperty {
                name: "textures".into(),
                value: "v".into(),
                signature: Some("sig".into()),
            }],
        }),
        initialize_chat: Some(None),
        game_mode: Some(GameMode::Creative),
        listed: Some(true),
        latency: Some(1234),
        display_name: Some(None),
        list_order: Some(42),
        show_hat: Some(true),
    }
}

#[test]
fn player_info_action_bit_assignments() {
    let a = [
        PlayerInfoActions::ADD_PLAYER,
        PlayerInfoActions::INITIALIZE_CHAT,
        PlayerInfoActions::UPDATE_GAME_MODE,
        PlayerInfoActions::UPDATE_LISTED,
        PlayerInfoActions::UPDATE_LATENCY,
        PlayerInfoActions::UPDATE_DISPLAY_NAME,
        PlayerInfoActions::UPDATE_LIST_ORDER,
        PlayerInfoActions::UPDATE_HAT,
    ];
    for (i, x) in a.into_iter().enumerate() {
        assert_eq!(x.bits(), 1u8 << i);
    }
    assert_eq!(full_info().actions().bits(), 0xff);
}

#[test]
fn player_info_all_eight_actions_textures_and_hat_body() {
    let e = full_info();
    let p = PlayerInfoUpdate {
        actions: e.actions(),
        entries: vec![e],
    };
    let mut v = vec![0xff, 1];
    v.extend_from_slice(&[0x33; 16]);
    v.extend_from_slice(b"\x03Bob\x01\x08textures\x01v\x01\x03sig");
    v.extend_from_slice(&[0, 1, 1, 0xd2, 9, 0, 42, 1]);
    expected_body(&p, &v);
}

#[test]
fn block_palette_single_value_no_long_array_prefix() {
    let p = BlockStatePalette::SingleValue(300);
    let mut b = BytesMut::new();
    p.encode_to(&mut b).unwrap();
    assert_eq!(&b[..], &[0, 0xac, 2]);
}

#[test]
fn block_palette_indirect_fixed_be_longs() {
    let mut words = vec![0u64; 256];
    words[0] = 0x10;
    let p = BlockStatePalette::Indirect {
        bits_per_entry: 4,
        palette: vec![5, 6],
        data: words,
    };
    let mut b = BytesMut::new();
    p.encode_to(&mut b).unwrap();
    let mut v = vec![4, 2, 5, 6];
    v.extend_from_slice(&0x10u64.to_be_bytes());
    v.resize(4 + 256 * 8, 0);
    assert_eq!(&b[..], &v);
}

#[test]
fn block_palette_direct_fixed_be_longs() {
    let mut words = vec![0u64; 1024];
    words[0] = 0x0004_0003_0002_0001;
    let p = BlockStatePalette::Direct {
        bits_per_entry: 16,
        data: words,
    };
    let mut b = BytesMut::new();
    p.encode_to(&mut b).unwrap();
    let mut v = vec![16];
    v.extend_from_slice(&[0, 4, 0, 3, 0, 2, 0, 1]);
    v.resize(1 + 1024 * 8, 0);
    assert_eq!(&b[..], &v);
}

#[test]
fn chunk_nonspanning_storage_and_heightmap() {
    let words = pack_non_spanning_longs(&[31; 13], 5);
    assert_eq!(words, vec![(1u64 << 60) - 1, 31]);
    assert_eq!(unpack_non_spanning_longs(&words, 13, 5), vec![31; 13]);
    let mut heights = [0u32; 256];
    heights[0] = 384;
    let h = pack_heightmap(&heights, 384);
    assert_eq!(h.len(), 37);
    assert_eq!(h[0], 384);
    assert!(h[1..].iter().all(|&v| v == 0));
    let states = [5; SECTION_BLOCK_COUNT];
    assert_eq!(
        BlockStatePalette::from_states(&states),
        BlockStatePalette::SingleValue(5)
    );
}

fn mask(v: u64) -> BitSet {
    if v == 0 {
        BitSet::new()
    } else {
        BitSet::from_words(vec![v])
    }
}

fn chunk(light: LightUpdateData) -> ChunkPacketData {
    let sections = (0..DEFAULT_SECTION_COUNT)
        .map(|_| ChunkSectionData {
            non_empty_block_count: 0,
            fluid_count: 0,
            block_states: BlockStatePalette::SingleValue(0),
            biomes: BiomePalette::SingleValue(1),
        })
        .collect();
    ChunkPacketData {
        chunk_x: -2,
        chunk_z: 3,
        heightmaps: vec![(HeightmapType::WorldSurface, vec![0; 37])],
        sections,
        block_entities: vec![],
        light,
    }
}

fn chunk_prefix() -> Vec<u8> {
    let mut v = vec![0xff, 0xff, 0xff, 0xfe, 0, 0, 0, 3, 1, 1, 37];
    v.resize(v.len() + 37 * 8, 0);
    v.extend_from_slice(&[0xc0, 1]);
    for _ in 0..24 {
        v.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    }
    v.push(0);
    v
}

#[test]
fn chunk_section_counts_and_single_biome_body() {
    let p = chunk(LightUpdateData {
        sky_y_mask: mask(0),
        block_y_mask: mask(0),
        empty_sky_y_mask: mask(0),
        empty_block_y_mask: mask(0),
        sky_updates: vec![],
        block_updates: vec![],
    });
    let mut v = chunk_prefix();
    v.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    expected_body(&p, &v);
}

#[test]
fn chunk_light_trimmed_le_masks_2048_byte_arrays() {
    let p = chunk(LightUpdateData {
        sky_y_mask: mask(0x101),
        block_y_mask: mask(2),
        empty_sky_y_mask: mask(4),
        empty_block_y_mask: mask(0),
        sky_updates: vec![[0x12; LIGHT_SECTION_BYTES], [0x34; LIGHT_SECTION_BYTES]],
        block_updates: vec![[0x56; LIGHT_SECTION_BYTES]],
    });
    let mut v = chunk_prefix();
    v.extend_from_slice(&[2, 1, 1, 1, 2, 1, 4, 0, 2]);
    for x in [0x12, 0x34] {
        v.extend_from_slice(&[0x80, 0x10]);
        v.resize(v.len() + 2048, x);
    }
    v.extend_from_slice(&[1, 0x80, 0x10]);
    v.resize(v.len() + 2048, 0x56);
    expected_body(&p, &v);
}

#[test]
fn container_slot_empty_actual_public_type() {
    let p = ContainerSetSlot {
        container_id: 0,
        state_id: 1,
        slot: 2,
        item: ItemStack::Empty,
    };
    expected_body(&p, &[0, 1, 0, 2, 0]);
}

#[test]
fn typed_game_event_experience_health_entity_event_26_3_golden() {
    // Verified against mc263.jar:
    // 1. GameEvent(StartWaitingForLevelChunks = 13, value = 0.0f)
    let ge = GameEvent::start_waiting_for_chunks();
    expected_body(&ge, &[13, 0, 0, 0, 0]);

    // 2. SetExperienceS2C: progress (f32), experienceLevel (VarInt), totalExperience (VarInt)
    let xp = SetExperienceS2C {
        experience_progress: 0.5,
        total_experience: 1234,
        experience_level: 42,
    };
    expected_body(&xp, &[0x3f, 0, 0, 0, 42, 0xd2, 9]);
    let decoded_xp =
        SetExperienceS2C::decode_body(&mut PacketReader::new(&[0x3f, 0, 0, 0, 42, 0xd2, 9]))
            .unwrap();
    assert_eq!(decoded_xp, xp);

    // 3. SetHealthS2C: health (f32), food (VarInt), saturation (f32)
    let hp = SetHealthS2C {
        health: 17.5,
        food: 20,
        saturation: 5.25,
    };
    expected_body(&hp, &[0x41, 0x8c, 0, 0, 20, 0x40, 0xa8, 0, 0]);
    let decoded_hp = SetHealthS2C::decode_body(&mut PacketReader::new(&[
        0x41, 0x8c, 0, 0, 20, 0x40, 0xa8, 0, 0,
    ]))
    .unwrap();
    assert_eq!(decoded_hp, hp);

    // 4. EntityEventS2C: fixed BE i32 entity_id, u8 event_id (24 + op_level)
    let ev = EntityEventS2C::op_permission_level(0x0102_0304, 4);
    expected_body(&ev, &[1, 2, 3, 4, 28]);
    let decoded_ev =
        EntityEventS2C::decode_body(&mut PacketReader::new(&[1, 2, 3, 4, 28])).unwrap();
    assert_eq!(decoded_ev, ev);
}
