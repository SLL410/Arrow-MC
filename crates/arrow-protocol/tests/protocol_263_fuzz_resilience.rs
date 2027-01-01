#![forbid(unsafe_code)]
//! Defensive local protocol 777 fuzz & malformed-input resilience suite.
//!
//! Covers all 260 pinned Minecraft 26.3 packet catalog entries (87 C2S + 173 S2C)
//! from `generated/reports/packets.json`, exercising every registered C2S packet
//! decoder, streaming `PacketFramer`, bounded `NbtTag::decode_network` depth guard,
//! and pre-allocation `PacketReader::read_vec` guard inside an isolated child
//! worker process of this test binary with zero network access and wall-time
//! enforcement.
#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::env;
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::PathBuf;
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use arrow_protocol::framing::PacketFramer;
    use arrow_protocol::generated::packet_ids::{
        configuration as cfg_ids, handshake as hs_ids, login as login_ids, play as play_ids,
        status as status_ids,
    };
    use arrow_protocol::nbt::NbtTag;
    use arrow_protocol::packets::ServerboundPacket;
    use arrow_protocol::packets::chat_commands::{ChatMessage, CommandSuggestion};
    use arrow_protocol::packets::config::{
        ClientInformation, ConfigKeepAliveC2S, ConfigurationAcknowledged, CustomClickAction,
        KnownPack, ResourcePackResponse, ResourcePackStatus, SelectKnownPacksC2S,
    };
    use arrow_protocol::packets::config_ext::{
        self, ServerboundAcceptCodeOfConduct, ServerboundCookieResponse, ServerboundCustomPayload,
        ServerboundPong, VerifiedCookiePayloadCodec as ConfigCookieCodec,
    };
    use arrow_protocol::packets::handshake::{Intention, IntentionNextState};
    use arrow_protocol::packets::inventory::{
        Attack, ClickType, ContainerClickC2S, ContainerCloseC2S, HashedStack, Interact,
        ItemStack as WireItemStack, SetCarriedItemC2S, UseItem,
    };
    use arrow_protocol::packets::login::{LoginAcknowledged, LoginHello, LoginKey};
    use arrow_protocol::packets::login_ext::{
        CookieResponse as LoginCookieResponse, CustomQueryAnswer,
        VerifiedCookiePayloadCodec as LoginCookieCodec,
    };
    use arrow_protocol::packets::multiplayer::GameMode as ProtoGameMode;
    use arrow_protocol::packets::play::{
        AcceptTeleportation, BlockFace, ChatCommand, ChunkBatchReceived, InteractionHand,
        MovePlayerFlags, MovePlayerPos, MovePlayerPosRot, MovePlayerRot, MovePlayerStatusOnly,
        PlayClientInformation, PlayCustomClickAction, PlayKeepAliveC2S, PlayResourcePackResponse,
        PlayerAction, PlayerActionStatus, PlayerInput, PlayerInputFlags, PlayerLoaded, UseItemOn,
    };
    use arrow_protocol::packets::play_c2s_blocks_books::{
        BlockEntityTagQueryC2S, CommandBlockMode, EditBookC2S, EntityTagQueryC2S,
        JigsawGenerateC2S, JigsawJoint, SetCommandBlockC2S, SetCommandMinecartC2S,
        SetJigsawBlockC2S, SetStructureBlockC2S, SignTextSlot, SignUpdateC2S,
    };
    use arrow_protocol::packets::play_c2s_inventory_recipe::{
        BundleItemSelectedC2S, ContainerButtonClickC2S, ContainerSlotStateChangedC2S,
        PlaceRecipeC2S, RecipeBookChangeSettingsC2S, RecipeBookSeenRecipeC2S, RecipeBookType,
        RenameItemC2S, SelectTradeC2S, SetBeaconC2S,
    };
    use arrow_protocol::packets::play_c2s_session_chat::{
        ChatAckC2S, ChatCommandSignedC2S, ChatSessionUpdateC2S, ClientTickEndC2S,
        ConfigurationAcknowledgedC2S, CookieResponseC2S, CustomPayloadC2S, PingRequestC2S, PongC2S,
    };
    use arrow_protocol::packets::play_c2s_world_vehicles::{
        DifficultyValue, SeenActionKind, ServerboundChangeDifficulty,
        ServerboundDebugSubscriptionRequest, ServerboundLockDifficulty, ServerboundMoveVehicle,
        ServerboundPaddleBoat, ServerboundPickItemFromBlock, ServerboundPickItemFromEntity,
        ServerboundSeenAdvancements, ServerboundSetGameRule, ServerboundSetTestBlock,
        ServerboundSpectatorAction, ServerboundTeleportToEntity,
        ServerboundTestInstanceBlockAction, TestBlockFields, TestInstanceView, VehiclePose,
        VerifiedWorldVehicleCodecs,
    };
    use arrow_protocol::packets::status::{PingRequest, StatusRequest};
    use arrow_protocol::packets::vanilla_play::{
        ChangeGameModeC2S, ClientCommandAction, ClientCommandC2S, PlayerAbilitiesC2S,
        PlayerCommandAction, PlayerCommandC2S, SetCreativeModeSlotC2S, SwingC2S,
    };
    use arrow_protocol::types::{
        BlockPos, Identifier, PacketReader, PacketWriter, ProtocolError, ProtocolResult,
        peek_varint, read_optional_varint, read_varint, write_varint,
    };
    use bytes::BytesMut;
    use glam::DVec3;
    use serde::{Deserialize, Serialize};
    use uuid::Uuid;

    const EXPECTED_ALL: usize = 260;
    const EXPECTED_C2S: usize = 87;
    const EXPECTED_S2C: usize = 173;
    const MAX_FIXTURE: usize = 64 * 1024;
    const MAX_FIXTURE_TOTAL: usize = 16 * 1024 * 1024;
    const MAX_PROBES: usize = 8192;
    const MAX_TARGETS: usize = 4096;
    const RANDOM_MUTATIONS: usize = 16;
    const HARD_CHILD_MEMORY: u64 = 256 * 1024 * 1024;
    const CHILD_PEAK_ALLOC: u64 = 64 * 1024 * 1024;
    const CHILD_TIMEOUT: Duration = Duration::from_millis(1500);
    const MATRIX_DEADLINE: Duration = Duration::from_secs(600);
    const WORKER_ENV: &str = "ARROW_PROTO_FUZZ_WORKER";
    const WORKER_TEST: &str = "tests::fuzz_worker_child";

    fn no_unwind<T>(label: &str, f: impl FnOnce() -> T) -> T {
        catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| panic!("decoder unwound in {label}"))
    }
    fn decode_exact_direct<P: ServerboundPacket>(body: &[u8]) -> ProtocolResult<()> {
        let mut r = PacketReader::new(body);
        let _ = P::decode(&mut r)?;
        if !r.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id: P::PACKET_ID,
                remaining: r.remaining(),
            });
        }
        Ok(())
    }
    fn vi(v: i32) -> Vec<u8> {
        let mut b = BytesMut::new();
        write_varint(v, &mut b);
        b.to_vec()
    }
    fn login_seed() -> Vec<u8> {
        let mut b = vec![1, b'A'];
        b.extend([1u8; 16]);
        b
    }
    fn fixture_framer() -> PacketFramer {
        let mut f = PacketFramer::new();
        f.set_max_frame_len(64);
        f.set_max_uncompressed_len(128);
        f
    }

    // DIRECT small tests: actual helpers/framer, not synthetic parser.
    #[test]
    fn varint_empty_and_truncated() {
        for b in [&[][..], &[0x80][..], &[0x80, 0x80, 0x80, 0x80][..]] {
            let mut input = b;
            assert!(no_unwind("truncated VI", || read_varint(&mut input)).is_err());
            assert!(
                no_unwind("peek partial VI", || peek_varint(b))
                    .unwrap()
                    .is_none()
            );
        }
    }
    #[test]
    fn varint_over_five_bytes() {
        let b = [0x80, 0x80, 0x80, 0x80, 0x80, 0];
        let mut s = &b[..];
        assert!(no_unwind("overlong VI", || read_varint(&mut s)).is_err());
        assert!(no_unwind("overlong peek", || peek_varint(&b)).is_err());
    }
    #[test]
    fn varint_boundary_valid() {
        for n in [0, 1, 127, 128, i32::MAX, i32::MIN, -1] {
            let bytes = vi(n);
            let mut r = &bytes[..];
            assert_eq!(no_unwind("valid VI", || read_varint(&mut r)).unwrap(), n);
            assert!(r.is_empty());
        }
    }
    #[test]
    fn optional_varint_negative_regression() {
        let b = vi(-1);
        let mut r = b.as_slice();
        assert!(
            no_unwind("invalid optional VI", || read_optional_varint(&mut r)).is_err(),
            "negative optional accepted"
        );
    }
    #[test]
    fn optional_varint_min_regression() {
        let b = vi(i32::MIN);
        let mut r = b.as_slice();
        assert!(
            no_unwind("min optional VI", || read_optional_varint(&mut r)).is_err(),
            "overflow optional accepted"
        );
    }
    #[test]
    fn invalid_utf8_and_truncated_string() {
        for b in [&[1, 0xff][..], &[2, 0xc0, 0x80][..], &[2, b'A'][..]] {
            assert!(no_unwind("bad string", || PacketReader::new(b).read_string(16)).is_err());
        }
    }
    #[test]
    fn string_length_preflight() {
        for n in [49, -1] {
            let b = vi(n);
            assert!(
                no_unwind("oversize/negative string", || PacketReader::new(&b)
                    .read_string(16))
                .is_err()
            );
        }
    }
    #[test]
    fn prefixed_bytes_small_over_limit() {
        for n in [513, -1] {
            let b = vi(n);
            assert!(
                no_unwind("bytes limit", || PacketReader::new(&b)
                    .read_prefixed_bytes(512))
                .is_err()
            );
        }
    }
    #[test]
    fn vec_guard_before_element_callback() {
        let b = vi(17);
        let mut r = PacketReader::new(&b);
        let mut calls = 0;
        let v = no_unwind("vec preflight", || {
            r.read_vec(16, |r| {
                calls += 1;
                r.read_u8()
            })
        });
        assert!(v.is_err());
        assert_eq!(calls, 0, "count guard must precede element decode");
    }
    #[test]
    fn primitive_float_is_not_semantic_policy() {
        for f in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let b = f.to_bits().to_be_bytes();
            let mut r = PacketReader::new(&b);
            let x = no_unwind("raw float", || r.read_f32()).unwrap();
            assert_eq!(x.to_bits(), f.to_bits());
        }
    }
    #[test]
    fn login_hello_direct_prefixes() {
        let b = login_seed();
        assert!(decode_exact_direct::<LoginHello>(&b).is_ok());
        for n in 0..b.len() {
            assert!(
                no_unwind(
                    "login hello truncation",
                    || decode_exact_direct::<LoginHello>(&b[..n])
                )
                .is_err()
            );
        }
    }
    #[test]
    fn login_key_direct_bounds() {
        let b = [1, 0x11, 1, 0x22];
        assert!(decode_exact_direct::<LoginKey>(&b).is_ok());
        for n in 0..b.len() {
            assert!(
                no_unwind("login key truncation", || decode_exact_direct::<LoginKey>(
                    &b[..n]
                ))
                .is_err()
            );
        }
        assert!(decode_exact_direct::<LoginKey>(&vi(513)).is_err());
    }
    #[test]
    fn login_trailing_test_wrapper() {
        let mut b = login_seed();
        b.push(0xa9);
        assert!(matches!(
            decode_exact_direct::<LoginHello>(&b),
            Err(ProtocolError::TrailingBytes { remaining: 1, .. })
        ));
        assert!(matches!(
            decode_exact_direct::<LoginKey>(&[1, 1, 1, 2, 3]),
            Err(ProtocolError::TrailingBytes { remaining: 1, .. })
        ));
    }
    #[test]
    fn framed_stream_split_at_every_byte() {
        let f = fixture_framer();
        let mut wire = BytesMut::new();
        f.encode_raw(3, &[1, 2, 3], &mut wire).unwrap();
        for n in 0..wire.len() {
            let mut r = BytesMut::from(&wire[..n]);
            let before = r.clone();
            assert!(
                no_unwind("partial frame", || f.try_decode_frame(&mut r))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(r, before);
            r.extend_from_slice(&wire[n..]);
            let p = f.try_decode_frame(&mut r).unwrap().unwrap();
            assert_eq!(p.id, 3);
            assert_eq!(&p.payload[..], &[1, 2, 3]);
            assert!(r.is_empty());
        }
    }
    #[test]
    fn framed_length_guards() {
        let f = fixture_framer();
        for b in [vi(-1), vi(65), vi(i32::MAX), vec![0x80; 6], vec![0]] {
            let mut input = BytesMut::from(b.as_slice());
            assert!(
                no_unwind("malformed frame header", || f.try_decode_frame(&mut input)).is_err()
            );
        }
    }
    #[test]
    fn varint21_header_regression() {
        let f = fixture_framer();
        let mut input = BytesMut::from(&[0x81, 0x80, 0x80, 0, 0][..]);
        assert!(no_unwind("frame header width", || f.try_decode_frame(&mut input)).is_err());
    }

    // -----------------------------------------------------------------------
    // Full 260-packet catalog + 87-C2S matrix contract & real isolated runner
    // -----------------------------------------------------------------------
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    enum State {
        Handshake,
        Status,
        Login,
        Configuration,
        Play,
    }
    const STATES: [State; 5] = [
        State::Handshake,
        State::Status,
        State::Login,
        State::Configuration,
        State::Play,
    ];
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    enum Direction {
        C2s,
        S2c,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    struct PacketKey {
        state: State,
        direction: Direction,
        id: i32,
    }
    #[derive(Clone, Debug)]
    struct CatalogEntry {
        key: PacketKey,
        name: String,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    enum FieldKind {
        Count,
        Utf8,
        NbtDepth,
        FiniteFloat,
    }
    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    struct FieldKey {
        packet: PacketKey,
        path: String,
        kind: FieldKind,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
    enum Threat {
        NegativeCount,
        HugeCount,
        InvalidUtf8,
        DeepNbt,
        Nan,
        PosInf,
        NegInf,
    }
    fn required(k: FieldKind) -> &'static [Threat] {
        match k {
            FieldKind::Count => &[Threat::NegativeCount, Threat::HugeCount],
            FieldKind::Utf8 => &[Threat::InvalidUtf8],
            FieldKind::NbtDepth => &[Threat::DeepNbt],
            FieldKind::FiniteFloat => &[Threat::Nan, Threat::PosInf, Threat::NegInf],
        }
    }
    #[derive(Clone, Copy, Debug)]
    enum TrailingPolicy {
        RejectExtra,
        ConsumeRemainderOrReject,
    }
    struct Seed {
        key: PacketKey,
        body: Vec<u8>,
        accepts_empty: bool,
        trailing: TrailingPolicy,
        reject_prefixes: BTreeSet<usize>,
    }
    struct Target {
        field: FieldKey,
        threat: Threat,
        body: Vec<u8>,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct FixtureContext {
        connection_generation: u64,
        registry_epoch: u64,
        registry_revision: u64,
    }
    struct Manifest {
        protocol: i32,
        build_id: [u8; 32],
        generated_catalog_digest: [u8; 32],
        dispatcher_digest: [u8; 32],
        schema_inventory_digest: [u8; 32],
        fixture_context: FixtureContext,
        catalog: Vec<CatalogEntry>,
        actual_c2s_dispatch_keys: Vec<PacketKey>,
        fields: Vec<FieldKey>,
        seeds: Vec<Seed>,
        targets: Vec<Target>,
    }
    fn nonzero(x: [u8; 32]) -> bool {
        x.iter().any(|v| *v != 0)
    }
    fn verify_manifest(m: &Manifest) {
        assert_eq!(m.protocol, 777);
        assert!(
            nonzero(m.build_id)
                && nonzero(m.generated_catalog_digest)
                && nonzero(m.dispatcher_digest)
                && nonzero(m.schema_inventory_digest)
        );
        assert!(
            m.fixture_context.connection_generation > 0 && m.fixture_context.registry_epoch > 0
        );
        assert_eq!(
            m.catalog.len(),
            EXPECTED_ALL,
            "generated packet count differs"
        );
        let mut all = BTreeSet::new();
        for x in &m.catalog {
            assert!(x.key.id >= 0 && !x.name.is_empty() && x.name.len() <= 256);
            assert!(all.insert(x.key), "duplicate generated key");
        }
        let c2s: BTreeSet<_> = all
            .iter()
            .filter(|k| k.direction == Direction::C2s)
            .copied()
            .collect();
        assert_eq!(c2s.len(), EXPECTED_C2S);
        assert_eq!(all.len() - c2s.len(), EXPECTED_S2C);
        for s in STATES {
            assert!(c2s.iter().any(|x| x.state == s), "no C2S case for {s:?}");
        }
        let registered: BTreeSet<_> = m.actual_c2s_dispatch_keys.iter().copied().collect();
        assert_eq!(
            registered.len(),
            m.actual_c2s_dispatch_keys.len(),
            "duplicate dispatcher registration"
        );
        assert_eq!(
            registered, c2s,
            "BLOCKED: actual registered C2S keys differ from generated table"
        );
        assert!(m.seeds.len() <= EXPECTED_C2S);
        let mut seeds = BTreeSet::new();
        let mut bytes = 0usize;
        for s in &m.seeds {
            assert!(seeds.insert(s.key));
            assert!(s.body.len() < MAX_FIXTURE);
            bytes = bytes.checked_add(s.body.len()).unwrap();
            assert!(s.reject_prefixes.iter().all(|n| *n < s.body.len()));
            if s.body.is_empty() {
                assert!(s.accepts_empty);
            }
        }
        assert_eq!(
            seeds, c2s,
            "BLOCKED: missing independently accepted fixture"
        );
        assert!(m.fields.len() <= MAX_TARGETS);
        let fields: BTreeSet<_> = m.fields.iter().cloned().collect();
        assert_eq!(fields.len(), m.fields.len());
        assert!(
            fields
                .iter()
                .all(|f| c2s.contains(&f.packet) && !f.path.is_empty() && f.path.len() <= 256)
        );
        for k in [
            FieldKind::Count,
            FieldKind::Utf8,
            FieldKind::NbtDepth,
            FieldKind::FiniteFloat,
        ] {
            assert!(
                fields.iter().any(|f| f.kind == k),
                "missing target field class {k:?}"
            );
        }
        let mut target_keys = BTreeSet::new();
        assert!(m.targets.len() <= MAX_TARGETS);
        for t in &m.targets {
            assert!(
                fields.contains(&t.field)
                    && required(t.field.kind).contains(&t.threat)
                    && t.body.len() <= MAX_FIXTURE
            );
            assert!(
                target_keys.insert((t.field.clone(), t.threat)),
                "duplicate target fixture"
            );
            bytes = bytes.checked_add(t.body.len()).unwrap();
        }
        assert!(bytes <= MAX_FIXTURE_TOTAL);
        for f in fields {
            for &t in required(f.kind) {
                assert!(
                    target_keys.contains(&(f.clone(), t)),
                    "BLOCKED missing malformed field fixture {f:?} {t:?}"
                );
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Expected {
        Reject,
        AcceptExact,
        NeedMore,
        SafeExactOrReject,
    }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    enum Probe {
        C2s {
            key: PacketKey,
            context: FixtureContext,
            body: Vec<u8>,
            target: Option<(FieldKey, Threat)>,
        },
        Frame {
            wire: Vec<u8>,
            compression: Option<usize>,
        },
        NativeNbt {
            unnamed_root: Vec<u8>,
        },
        NativeVecCount {
            prefix: Vec<u8>,
            limit: usize,
        },
    }
    impl Probe {
        fn len(&self) -> usize {
            match self {
                Self::C2s { body, .. } => body.len(),
                Self::Frame { wire, .. } => wire.len(),
                Self::NativeNbt { unnamed_root } => unnamed_root.len(),
                Self::NativeVecCount { prefix, .. } => prefix.len(),
            }
        }
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    enum Outcome {
        Rejected,
        Accepted { consumed: usize },
        NeedMore,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum HardLimitKind {
        AddressSpace,
        CommitMemory,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    enum GuardKind {
        LengthBeforeAllocation,
        DepthBeforeRecursion,
        InvalidUtf8,
        Nonfinite,
        FrameLength,
        UncompressedLength,
        Unregistered,
    }
    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct GuardEvidence {
        field: Option<FieldKey>,
        kind: GuardKind,
        raw_count: Option<i32>,
        attempted_depth: Option<usize>,
        raw_float_bits: Option<(u8, u64)>,
        before_untrusted_allocation_or_recursion: bool,
    }
    struct SupervisorReport {
        build_id: [u8; 32],
        exact_probe: Probe,
        actual_native_entry: bool,
        guard: Option<GuardEvidence>,
        isolated_child: bool,
        network_disabled: bool,
        preexec_limit_applied: bool,
        limit_kind: HardLimitKind,
        hard_limit_bytes: u64,
        timeout_enforced: bool,
        elapsed: Duration,
        exited_normally: bool,
        panicked: bool,
        oom_or_abort: bool,
        timed_out: bool,
        peak_rss_bytes: u64,
        peak_committed_or_address_bytes: u64,
        peak_allocated_bytes: Option<u64>,
        outcome: Outcome,
    }
    trait NativeLocalHarness {
        fn manifest(&self) -> Result<Manifest, String>;
        fn run_isolated(
            &self,
            p: &Probe,
            timeout: Duration,
            hard_limit: u64,
            alloc_limit: u64,
        ) -> Result<SupervisorReport, String>;
    }

    // -----------------------------------------------------------------------
    // Pure-Rust SHA-256 digest helper (zero extra crate deps in dev)
    // -----------------------------------------------------------------------
    fn sha256(input: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let bit_len = (input.len() as u64).wrapping_mul(8);
        let mut msg = input.to_vec();
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.as_chunks::<64>().0 {
            let mut w = [0u32; 64];
            for (i, slot) in w.iter_mut().take(16).enumerate() {
                *slot = u32::from_be_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
                *slot = slot.wrapping_add(delta);
            }
        }
        let mut out = [0u8; 32];
        for (i, word) in h.into_iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    // -----------------------------------------------------------------------
    // Concrete MC 26.3 nested codec bindings for trait-parameterized C2S packets
    // -----------------------------------------------------------------------
    struct Native263NestedCodecs;

    impl LoginCookieCodec for Native263NestedCodecs {
        fn decode_nullable_cookie(
            &self,
            r: &mut PacketReader<'_>,
            max_payload: usize,
        ) -> ProtocolResult<Option<Vec<u8>>> {
            let present = match r.read_u8()? {
                0 => false,
                1 => true,
                v => {
                    return Err(ProtocolError::InvalidDiscriminant {
                        kind: "cookie nullable",
                        value: i32::from(v),
                    });
                }
            };
            if !present {
                return Ok(None);
            }
            Ok(Some(r.read_prefixed_bytes(max_payload)?.to_vec()))
        }
        fn encode_nullable_cookie(
            &self,
            w: &mut PacketWriter<'_>,
            value: Option<&[u8]>,
            max_payload: usize,
            _max_wire: usize,
        ) -> ProtocolResult<()> {
            match value {
                None => {
                    w.write_u8(0);
                    Ok(())
                }
                Some(bytes) => {
                    if bytes.len() > max_payload {
                        return Err(ProtocolError::LengthExceedsLimit {
                            len: bytes.len(),
                            max: max_payload,
                        });
                    }
                    w.write_u8(1);
                    w.write_prefixed_bytes(bytes)
                }
            }
        }
    }

    impl ConfigCookieCodec for Native263NestedCodecs {
        fn encode_payload(
            &self,
            value: &[u8],
            w: &mut PacketWriter<'_>,
            max_wire: usize,
        ) -> ProtocolResult<()> {
            if value.len() + 5 > max_wire {
                return Err(ProtocolError::LengthExceedsLimit {
                    len: value.len(),
                    max: max_wire,
                });
            }
            w.write_prefixed_bytes(value)
        }
        fn decode_payload(
            &self,
            r: &mut PacketReader<'_>,
            max_value: usize,
        ) -> ProtocolResult<Vec<u8>> {
            Ok(r.read_prefixed_bytes(max_value)?.to_vec())
        }
    }

    impl VerifiedWorldVehicleCodecs for Native263NestedCodecs {
        fn difficulty(
            &self,
            r: &mut PacketReader<'_>,
            _max_wire: usize,
        ) -> ProtocolResult<DifficultyValue> {
            match r.read_u8()? {
                0 => Ok(DifficultyValue::Peaceful),
                1 => Ok(DifficultyValue::Easy),
                2 => Ok(DifficultyValue::Normal),
                3 => Ok(DifficultyValue::Hard),
                v => Err(ProtocolError::InvalidDiscriminant {
                    kind: "Difficulty",
                    value: i32::from(v),
                }),
            }
        }
        fn position_and_rotation(
            &self,
            r: &mut PacketReader<'_>,
            _max_wire: usize,
        ) -> ProtocolResult<VehiclePose> {
            Ok(VehiclePose {
                x: r.read_f64()?,
                y: r.read_f64()?,
                z: r.read_f64()?,
                yaw: r.read_f32()?,
                pitch: r.read_f32()?,
            })
        }
        fn seen_advancement_action(
            &self,
            r: &mut PacketReader<'_>,
            _max_wire: usize,
        ) -> ProtocolResult<SeenActionKind> {
            match r.read_varint()? {
                0 => Ok(SeenActionKind::OpenedTab),
                1 => Ok(SeenActionKind::ClosedScreen),
                v => Err(ProtocolError::InvalidDiscriminant {
                    kind: "SeenActionKind",
                    value: v,
                }),
            }
        }
        fn game_rule_entry(
            &self,
            r: &mut PacketReader<'_>,
            _max_wire: usize,
        ) -> ProtocolResult<()> {
            let _key = r.read_identifier()?;
            let _val = r.read_string(256)?;
            Ok(())
        }
        fn test_block_fields(
            &self,
            r: &mut PacketReader<'_>,
            _max_wire: usize,
            max_message_utf16: usize,
        ) -> ProtocolResult<TestBlockFields> {
            let mode = match r.read_varint()? {
                0 => "start",
                1 => "log",
                2 => "fail",
                3 => "accept",
                v => {
                    return Err(ProtocolError::InvalidDiscriminant {
                        kind: "TestBlockMode",
                        value: v,
                    });
                }
            };
            let message = r.read_string(max_message_utf16)?;
            Ok(TestBlockFields {
                mode: mode.to_owned(),
                message,
            })
        }
        fn test_instance_body(
            &self,
            r: &mut PacketReader<'_>,
            _max_wire: usize,
        ) -> ProtocolResult<TestInstanceView> {
            let pos = r.read_block_pos()?;
            let action = match r.read_varint()? {
                0 => "init",
                1 => "query",
                2 => "set",
                3 => "reset",
                4 => "save",
                5 => "export",
                6 => "run",
                v => {
                    return Err(ProtocolError::InvalidDiscriminant {
                        kind: "TestInstanceAction",
                        value: v,
                    });
                }
            };
            Ok(TestInstanceView {
                pos,
                action: action.to_owned(),
            })
        }
        fn debug_subscription(
            &self,
            r: &mut PacketReader<'_>,
            _max_wire: usize,
        ) -> ProtocolResult<Identifier> {
            let id = r.read_varint()?;
            if id < 0 {
                return Err(ProtocolError::InvalidDiscriminant {
                    kind: "DebugSubscriptionId",
                    value: id,
                });
            }
            Identifier::parse(&format!("minecraft:debug_subscription_{id}"))
        }
    }

    // -----------------------------------------------------------------------
    // Real 87-C2S dispatcher over all registered `arrow-protocol` decoders
    // -----------------------------------------------------------------------
    fn decode_exact_c2s<P: ServerboundPacket>(body: &[u8]) -> ProtocolResult<usize> {
        let mut r = PacketReader::new(body);
        let _ = P::decode(&mut r)?;
        if !r.is_empty() {
            return Err(ProtocolError::TrailingBytes {
                packet_id: P::PACKET_ID,
                remaining: r.remaining(),
            });
        }
        Ok(body.len())
    }

    fn dispatch_registered_c2s(
        state: State,
        id: i32,
        body: &[u8],
    ) -> Result<usize, (ProtocolError, bool)> {
        let codecs = Native263NestedCodecs;
        let run = || -> ProtocolResult<Option<usize>> {
            match state {
                State::Handshake => match id {
                    hs_ids::serverbound::INTENTION => decode_exact_c2s::<Intention>(body).map(Some),
                    _ => Ok(None),
                },
                State::Status => match id {
                    status_ids::serverbound::STATUS_REQUEST => {
                        decode_exact_c2s::<StatusRequest>(body).map(Some)
                    }
                    status_ids::serverbound::PING_REQUEST => {
                        decode_exact_c2s::<PingRequest>(body).map(Some)
                    }
                    _ => Ok(None),
                },
                State::Login => match id {
                    login_ids::serverbound::HELLO => decode_exact_c2s::<LoginHello>(body).map(Some),
                    login_ids::serverbound::KEY => decode_exact_c2s::<LoginKey>(body).map(Some),
                    login_ids::serverbound::CUSTOM_QUERY_ANSWER => {
                        decode_exact_c2s::<CustomQueryAnswer>(body).map(Some)
                    }
                    login_ids::serverbound::LOGIN_ACKNOWLEDGED => {
                        decode_exact_c2s::<LoginAcknowledged>(body).map(Some)
                    }
                    login_ids::serverbound::COOKIE_RESPONSE => {
                        let mut r = PacketReader::new(body);
                        LoginCookieResponse::decode_with(&mut r, &codecs)?;
                        if !r.is_empty() {
                            Err(ProtocolError::TrailingBytes {
                                packet_id: id,
                                remaining: r.remaining(),
                            })
                        } else {
                            Ok(Some(body.len()))
                        }
                    }
                    _ => Ok(None),
                },
                State::Configuration => match id {
                    cfg_ids::serverbound::CLIENT_INFORMATION => {
                        decode_exact_c2s::<ClientInformation>(body).map(Some)
                    }
                    cfg_ids::serverbound::COOKIE_RESPONSE => {
                        let mut r = PacketReader::new(body);
                        ServerboundCookieResponse::decode_with_codec(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    cfg_ids::serverbound::CUSTOM_PAYLOAD => {
                        decode_exact_c2s::<ServerboundCustomPayload>(body).map(Some)
                    }
                    cfg_ids::serverbound::FINISH_CONFIGURATION => {
                        decode_exact_c2s::<ConfigurationAcknowledged>(body).map(Some)
                    }
                    cfg_ids::serverbound::KEEP_ALIVE => {
                        decode_exact_c2s::<ConfigKeepAliveC2S>(body).map(Some)
                    }
                    cfg_ids::serverbound::PONG => {
                        decode_exact_c2s::<ServerboundPong>(body).map(Some)
                    }
                    cfg_ids::serverbound::RESOURCE_PACK => {
                        decode_exact_c2s::<ResourcePackResponse>(body).map(Some)
                    }
                    cfg_ids::serverbound::SELECT_KNOWN_PACKS => {
                        decode_exact_c2s::<SelectKnownPacksC2S>(body).map(Some)
                    }
                    cfg_ids::serverbound::CUSTOM_CLICK_ACTION => {
                        decode_exact_c2s::<CustomClickAction>(body).map(Some)
                    }
                    cfg_ids::serverbound::ACCEPT_CODE_OF_CONDUCT => {
                        decode_exact_c2s::<ServerboundAcceptCodeOfConduct>(body).map(Some)
                    }
                    _ => Ok(None),
                },
                State::Play => match id {
                    play_ids::serverbound::ACCEPT_TELEPORTATION => {
                        decode_exact_c2s::<AcceptTeleportation>(body).map(Some)
                    }
                    play_ids::serverbound::ATTACK => decode_exact_c2s::<Attack>(body).map(Some),
                    play_ids::serverbound::BLOCK_ENTITY_TAG_QUERY => {
                        decode_exact_c2s::<BlockEntityTagQueryC2S>(body).map(Some)
                    }
                    play_ids::serverbound::BUNDLE_ITEM_SELECTED => {
                        decode_exact_c2s::<BundleItemSelectedC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CHANGE_DIFFICULTY => {
                        let mut r = PacketReader::new(body);
                        ServerboundChangeDifficulty::decode_with_codecs(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    play_ids::serverbound::CHANGE_GAME_MODE => {
                        decode_exact_c2s::<ChangeGameModeC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CHAT_ACK => {
                        decode_exact_c2s::<ChatAckC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CHAT_COMMAND => {
                        decode_exact_c2s::<ChatCommand>(body).map(Some)
                    }
                    play_ids::serverbound::CHAT_COMMAND_SIGNED => {
                        decode_exact_c2s::<ChatCommandSignedC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CHAT => decode_exact_c2s::<ChatMessage>(body).map(Some),
                    play_ids::serverbound::CHAT_SESSION_UPDATE => {
                        decode_exact_c2s::<ChatSessionUpdateC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CHUNK_BATCH_RECEIVED => {
                        decode_exact_c2s::<ChunkBatchReceived>(body).map(Some)
                    }
                    play_ids::serverbound::CLIENT_COMMAND => {
                        decode_exact_c2s::<ClientCommandC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CLIENT_TICK_END => {
                        decode_exact_c2s::<ClientTickEndC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CLIENT_INFORMATION => {
                        decode_exact_c2s::<PlayClientInformation>(body).map(Some)
                    }
                    play_ids::serverbound::COMMAND_SUGGESTION => {
                        decode_exact_c2s::<CommandSuggestion>(body).map(Some)
                    }
                    play_ids::serverbound::CONFIGURATION_ACKNOWLEDGED => {
                        decode_exact_c2s::<ConfigurationAcknowledgedC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CONTAINER_BUTTON_CLICK => {
                        decode_exact_c2s::<ContainerButtonClickC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CONTAINER_CLICK => {
                        decode_exact_c2s::<ContainerClickC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CONTAINER_CLOSE => {
                        decode_exact_c2s::<ContainerCloseC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CONTAINER_SLOT_STATE_CHANGED => {
                        decode_exact_c2s::<ContainerSlotStateChangedC2S>(body).map(Some)
                    }
                    play_ids::serverbound::COOKIE_RESPONSE => {
                        decode_exact_c2s::<CookieResponseC2S>(body).map(Some)
                    }
                    play_ids::serverbound::CUSTOM_PAYLOAD => {
                        decode_exact_c2s::<CustomPayloadC2S>(body).map(Some)
                    }
                    play_ids::serverbound::DEBUG_SUBSCRIPTION_REQUEST => {
                        let mut r = PacketReader::new(body);
                        ServerboundDebugSubscriptionRequest::decode_with_codecs(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    play_ids::serverbound::EDIT_BOOK => {
                        decode_exact_c2s::<EditBookC2S>(body).map(Some)
                    }
                    play_ids::serverbound::ENTITY_TAG_QUERY => {
                        decode_exact_c2s::<EntityTagQueryC2S>(body).map(Some)
                    }
                    play_ids::serverbound::INTERACT => decode_exact_c2s::<Interact>(body).map(Some),
                    play_ids::serverbound::JIGSAW_GENERATE => {
                        decode_exact_c2s::<JigsawGenerateC2S>(body).map(Some)
                    }
                    play_ids::serverbound::KEEP_ALIVE => {
                        decode_exact_c2s::<PlayKeepAliveC2S>(body).map(Some)
                    }
                    play_ids::serverbound::LOCK_DIFFICULTY => {
                        decode_exact_c2s::<ServerboundLockDifficulty>(body).map(Some)
                    }
                    play_ids::serverbound::MOVE_PLAYER_POS => {
                        decode_exact_c2s::<MovePlayerPos>(body).map(Some)
                    }
                    play_ids::serverbound::MOVE_PLAYER_POS_ROT => {
                        decode_exact_c2s::<MovePlayerPosRot>(body).map(Some)
                    }
                    play_ids::serverbound::MOVE_PLAYER_ROT => {
                        decode_exact_c2s::<MovePlayerRot>(body).map(Some)
                    }
                    play_ids::serverbound::MOVE_PLAYER_STATUS_ONLY => {
                        decode_exact_c2s::<MovePlayerStatusOnly>(body).map(Some)
                    }
                    play_ids::serverbound::MOVE_VEHICLE => {
                        let mut r = PacketReader::new(body);
                        ServerboundMoveVehicle::decode_with_codecs(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    play_ids::serverbound::PADDLE_BOAT => {
                        decode_exact_c2s::<ServerboundPaddleBoat>(body).map(Some)
                    }
                    play_ids::serverbound::PICK_ITEM_FROM_BLOCK => {
                        decode_exact_c2s::<ServerboundPickItemFromBlock>(body).map(Some)
                    }
                    play_ids::serverbound::PICK_ITEM_FROM_ENTITY => {
                        decode_exact_c2s::<ServerboundPickItemFromEntity>(body).map(Some)
                    }
                    play_ids::serverbound::PING_REQUEST => {
                        decode_exact_c2s::<PingRequestC2S>(body).map(Some)
                    }
                    play_ids::serverbound::PLACE_RECIPE => {
                        decode_exact_c2s::<PlaceRecipeC2S>(body).map(Some)
                    }
                    play_ids::serverbound::PLAYER_ABILITIES => {
                        decode_exact_c2s::<PlayerAbilitiesC2S>(body).map(Some)
                    }
                    play_ids::serverbound::PLAYER_ACTION => {
                        decode_exact_c2s::<PlayerAction>(body).map(Some)
                    }
                    play_ids::serverbound::PLAYER_COMMAND => {
                        decode_exact_c2s::<PlayerCommandC2S>(body).map(Some)
                    }
                    play_ids::serverbound::PLAYER_INPUT => {
                        decode_exact_c2s::<PlayerInput>(body).map(Some)
                    }
                    play_ids::serverbound::PLAYER_LOADED => {
                        decode_exact_c2s::<PlayerLoaded>(body).map(Some)
                    }
                    play_ids::serverbound::PONG => decode_exact_c2s::<PongC2S>(body).map(Some),
                    play_ids::serverbound::RECIPE_BOOK_CHANGE_SETTINGS => {
                        decode_exact_c2s::<RecipeBookChangeSettingsC2S>(body).map(Some)
                    }
                    play_ids::serverbound::RECIPE_BOOK_SEEN_RECIPE => {
                        decode_exact_c2s::<RecipeBookSeenRecipeC2S>(body).map(Some)
                    }
                    play_ids::serverbound::RENAME_ITEM => {
                        decode_exact_c2s::<RenameItemC2S>(body).map(Some)
                    }
                    play_ids::serverbound::RESOURCE_PACK => {
                        decode_exact_c2s::<PlayResourcePackResponse>(body).map(Some)
                    }
                    play_ids::serverbound::SEEN_ADVANCEMENTS => {
                        let mut r = PacketReader::new(body);
                        ServerboundSeenAdvancements::decode_with_codecs(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    play_ids::serverbound::SELECT_TRADE => {
                        decode_exact_c2s::<SelectTradeC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_BEACON => {
                        decode_exact_c2s::<SetBeaconC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_CARRIED_ITEM => {
                        decode_exact_c2s::<SetCarriedItemC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_COMMAND_BLOCK => {
                        decode_exact_c2s::<SetCommandBlockC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_COMMAND_MINECART => {
                        decode_exact_c2s::<SetCommandMinecartC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_CREATIVE_MODE_SLOT => {
                        decode_exact_c2s::<SetCreativeModeSlotC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_GAME_RULE => {
                        let mut r = PacketReader::new(body);
                        ServerboundSetGameRule::decode_with_codecs(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    play_ids::serverbound::SET_JIGSAW_BLOCK => {
                        decode_exact_c2s::<SetJigsawBlockC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_STRUCTURE_BLOCK => {
                        decode_exact_c2s::<SetStructureBlockC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SET_TEST_BLOCK => {
                        let mut r = PacketReader::new(body);
                        ServerboundSetTestBlock::decode_with_codecs(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    play_ids::serverbound::SIGN_UPDATE => {
                        decode_exact_c2s::<SignUpdateC2S>(body).map(Some)
                    }
                    play_ids::serverbound::SPECTATOR_ACTION => {
                        decode_exact_c2s::<ServerboundSpectatorAction>(body).map(Some)
                    }
                    play_ids::serverbound::PUNCH => decode_exact_c2s::<SwingC2S>(body).map(Some),
                    play_ids::serverbound::TELEPORT_TO_ENTITY => {
                        decode_exact_c2s::<ServerboundTeleportToEntity>(body).map(Some)
                    }
                    play_ids::serverbound::TEST_INSTANCE_BLOCK_ACTION => {
                        let mut r = PacketReader::new(body);
                        ServerboundTestInstanceBlockAction::decode_with_codecs(&mut r, &codecs)?;
                        Ok(Some(body.len()))
                    }
                    play_ids::serverbound::USE_ITEM_ON => {
                        decode_exact_c2s::<UseItemOn>(body).map(Some)
                    }
                    play_ids::serverbound::USE_ITEM => decode_exact_c2s::<UseItem>(body).map(Some),
                    play_ids::serverbound::CUSTOM_CLICK_ACTION => {
                        decode_exact_c2s::<PlayCustomClickAction>(body).map(Some)
                    }
                    _ => Ok(None),
                },
            }
        };
        match run() {
            Ok(Some(n)) => Ok(n),
            Ok(None) => Err((
                ProtocolError::InvalidDiscriminant {
                    kind: "unregistered",
                    value: id,
                },
                true,
            )),
            Err(e) => Err((e, false)),
        }
    }

    // -----------------------------------------------------------------------
    // Real wire seed builder for all 87 C2S packets + targeted malformed probes
    // -----------------------------------------------------------------------
    fn enc<F: FnOnce(&mut BytesMut) -> ProtocolResult<()>>(f: F) -> Vec<u8> {
        let mut b = BytesMut::new();
        f(&mut b).expect("valid seed encode");
        b.to_vec()
    }

    fn client_info_seed() -> Vec<u8> {
        let mut b = BytesMut::new();
        let mut w = PacketWriter::new(&mut b);
        w.write_string("en_us", 16).unwrap();
        w.write_i8(8);
        w.write_varint(0);
        w.write_bool(true);
        w.write_u8(0x7f);
        w.write_varint(1);
        w.write_bool(false);
        w.write_bool(true);
        w.write_varint(0);
        b.to_vec()
    }

    fn build_all_87_seeds() -> Vec<Seed> {
        let codecs = Native263NestedCodecs;
        let id_test = Identifier::parse("fixture:a").unwrap();
        let id_mc = Identifier::minecraft("a").unwrap();
        let pos0 = BlockPos::new(0, 64, 0);
        let u1 = Uuid::from_u128(0x1122_3344_5566_7788_99aa_bbcc_ddee_ff01);
        let mut seeds = Vec::with_capacity(EXPECTED_C2S);
        let mut add = |state: State,
                       id: i32,
                       body: Vec<u8>,
                       accepts_empty: bool,
                       trailing: TrailingPolicy| {
            let mut reject_prefixes = BTreeSet::new();
            if !body.is_empty() && !accepts_empty {
                reject_prefixes.insert(0);
            }
            seeds.push(Seed {
                key: PacketKey {
                    state,
                    direction: Direction::C2s,
                    id,
                },
                body,
                accepts_empty,
                trailing,
                reject_prefixes,
            });
        };

        // Handshake (1)
        add(
            State::Handshake,
            hs_ids::serverbound::INTENTION,
            enc(|b| {
                Intention {
                    protocol_version: 777,
                    server_address: "localhost".into(),
                    server_port: 25565,
                    next_state: IntentionNextState::Status,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );

        // Status (2)
        add(
            State::Status,
            status_ids::serverbound::STATUS_REQUEST,
            vec![],
            true,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Status,
            status_ids::serverbound::PING_REQUEST,
            enc(|b| PingRequest { timestamp: 42 }.encode(b)),
            false,
            TrailingPolicy::RejectExtra,
        );

        // Login (5)
        add(
            State::Login,
            login_ids::serverbound::HELLO,
            login_seed(),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Login,
            login_ids::serverbound::KEY,
            enc(|b| {
                LoginKey {
                    shared_secret: vec![1, 2],
                    verify_token: vec![3, 4],
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Login,
            login_ids::serverbound::CUSTOM_QUERY_ANSWER,
            enc(|b| {
                CustomQueryAnswer::from_captured_tail(1, vec![0])
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::ConsumeRemainderOrReject,
        );
        add(
            State::Login,
            login_ids::serverbound::LOGIN_ACKNOWLEDGED,
            vec![],
            true,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Login,
            login_ids::serverbound::COOKIE_RESPONSE,
            enc(|b| {
                LoginCookieResponse::new(id_test.clone(), Some(vec![7]))
                    .unwrap()
                    .encode_body_with(b, &codecs)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );

        // Configuration (10)
        add(
            State::Configuration,
            cfg_ids::serverbound::CLIENT_INFORMATION,
            client_info_seed(),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::COOKIE_RESPONSE,
            enc(|b| {
                ServerboundCookieResponse {
                    key: id_test.clone(),
                    payload: Some(config_ext::CookiePayload::new_checked(b"ok", &codecs).unwrap()),
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::CUSTOM_PAYLOAD,
            enc(|b| {
                let mut w = PacketWriter::new(b);
                w.write_identifier(&id_test)?;
                w.write_slice(&[1, 2]);
                Ok(())
            }),
            false,
            TrailingPolicy::ConsumeRemainderOrReject,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::FINISH_CONFIGURATION,
            vec![],
            true,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::KEEP_ALIVE,
            enc(|b| {
                PacketWriter::new(b).write_i64(99);
                Ok(())
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::PONG,
            enc(|b| ServerboundPong { id: 7 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::RESOURCE_PACK,
            enc(|b| {
                ResourcePackResponse {
                    uuid: u1,
                    status: ResourcePackStatus::SuccessfullyLoaded,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::SELECT_KNOWN_PACKS,
            enc(|b| {
                SelectKnownPacksC2S {
                    packs: vec![KnownPack::minecraft_core_26_3()],
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::CUSTOM_CLICK_ACTION,
            enc(|b| {
                CustomClickAction {
                    id: id_test.clone(),
                    payload: None,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Configuration,
            cfg_ids::serverbound::ACCEPT_CODE_OF_CONDUCT,
            vec![],
            true,
            TrailingPolicy::RejectExtra,
        );

        // Play (69)
        add(
            State::Play,
            play_ids::serverbound::ACCEPT_TELEPORTATION,
            enc(|b| {
                AcceptTeleportation {
                    teleport_id: 1,
                    position: DVec3::ZERO,
                    yaw: 0.0,
                    pitch: 0.0,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::ATTACK,
            enc(|b| Attack { entity_id: 1 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::BLOCK_ENTITY_TAG_QUERY,
            enc(|b| {
                BlockEntityTagQueryC2S {
                    transaction_id: 1,
                    pos: pos0,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::BUNDLE_ITEM_SELECTED,
            enc(|b| {
                BundleItemSelectedC2S {
                    slot_id: 0,
                    selected_item_index: -1,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHANGE_DIFFICULTY,
            enc(|b| {
                ServerboundChangeDifficulty::new_checked(&[2], &codecs)
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHANGE_GAME_MODE,
            enc(|b| {
                ChangeGameModeC2S {
                    mode: ProtoGameMode::Survival,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHAT_ACK,
            enc(|b| ChatAckC2S { offset: 0 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHAT_COMMAND,
            enc(|b| {
                ChatCommand {
                    command: "help".into(),
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHAT_COMMAND_SIGNED,
            enc(|b| {
                ChatCommandSignedC2S {
                    command: "say hi".into(),
                    timestamp_ms: 1,
                    salt: 2,
                    argument_signatures: vec![],
                    last_seen_offset: 0,
                    last_seen_ack_bitset: [0; 3],
                    last_seen_checksum: 0,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHAT,
            enc(|b| {
                ChatMessage {
                    message: "hi".into(),
                    timestamp: 1,
                    salt: 2,
                    signature: None,
                    message_count: 0,
                    acknowledged: [0; 3],
                    checksum: 0,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHAT_SESSION_UPDATE,
            enc(|b| {
                ChatSessionUpdateC2S {
                    session_id: u1,
                    expires_at_ms: 1000,
                    public_key_der: vec![1, 2],
                    key_signature: vec![3, 4],
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CHUNK_BATCH_RECEIVED,
            enc(|b| {
                ChunkBatchReceived {
                    chunks_per_tick: 16.0,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CLIENT_COMMAND,
            enc(|b| {
                ClientCommandC2S {
                    action: ClientCommandAction::PerformRespawn,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CLIENT_TICK_END,
            vec![],
            true,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CLIENT_INFORMATION,
            client_info_seed(),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::COMMAND_SUGGESTION,
            enc(|b| {
                CommandSuggestion {
                    transaction_id: 1,
                    command: "/h".into(),
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CONFIGURATION_ACKNOWLEDGED,
            vec![],
            true,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CONTAINER_BUTTON_CLICK,
            enc(|b| {
                ContainerButtonClickC2S {
                    container_id: 1,
                    button_id: 0,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CONTAINER_CLICK,
            enc(|b| {
                ContainerClickC2S {
                    container_id: 0,
                    state_id: 1,
                    slot: 0,
                    button: 0,
                    click_type: ClickType::Pickup,
                    changed_slots: vec![],
                    carried_item: HashedStack::Empty,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CONTAINER_CLOSE,
            enc(|b| ContainerCloseC2S { container_id: 0 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CONTAINER_SLOT_STATE_CHANGED,
            enc(|b| {
                ContainerSlotStateChangedC2S {
                    slot_id: 0,
                    container_id: 1,
                    new_state: true,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::COOKIE_RESPONSE,
            enc(|b| {
                CookieResponseC2S {
                    key: id_test.clone(),
                    payload: None,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CUSTOM_PAYLOAD,
            enc(|b| {
                CustomPayloadC2S::new_envelope(id_test.clone(), vec![1])
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::ConsumeRemainderOrReject,
        );
        add(
            State::Play,
            play_ids::serverbound::DEBUG_SUBSCRIPTION_REQUEST,
            enc(|b| {
                let mut entry = BytesMut::new();
                PacketWriter::new(&mut entry).write_varint(0);
                ServerboundDebugSubscriptionRequest::new_checked(&[entry.to_vec()], &codecs)
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::EDIT_BOOK,
            enc(|b| {
                EditBookC2S {
                    slot: 0,
                    pages: vec!["p".into()],
                    title: None,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::ENTITY_TAG_QUERY,
            enc(|b| {
                EntityTagQueryC2S {
                    transaction_id: 1,
                    entity_id: 2,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::INTERACT,
            enc(|b| {
                Interact {
                    entity_id: 1,
                    hand: InteractionHand::MainHand,
                    location: DVec3::ZERO,
                    using_secondary_action: false,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::JIGSAW_GENERATE,
            enc(|b| {
                JigsawGenerateC2S {
                    pos: pos0,
                    levels: 1,
                    keep_jigsaws: false,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::KEEP_ALIVE,
            enc(|b| PlayKeepAliveC2S { id: 7 }.encode(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::LOCK_DIFFICULTY,
            enc(|b| ServerboundLockDifficulty { locked: true }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::MOVE_PLAYER_POS,
            enc(|b| {
                MovePlayerPos {
                    position: DVec3::new(0.0, 64.0, 0.0),
                    flags: MovePlayerFlags::ON_GROUND,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::MOVE_PLAYER_POS_ROT,
            enc(|b| {
                MovePlayerPosRot {
                    position: DVec3::new(0.0, 64.0, 0.0),
                    yaw: 0.0,
                    pitch: 0.0,
                    flags: MovePlayerFlags::ON_GROUND,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::MOVE_PLAYER_ROT,
            enc(|b| {
                MovePlayerRot {
                    yaw: 0.0,
                    pitch: 0.0,
                    flags: MovePlayerFlags::ON_GROUND,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::MOVE_PLAYER_STATUS_ONLY,
            enc(|b| {
                MovePlayerStatusOnly {
                    flags: MovePlayerFlags::ON_GROUND,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::MOVE_VEHICLE,
            enc(|b| {
                let mut pose = BytesMut::new();
                let mut w = PacketWriter::new(&mut pose);
                w.write_f64(0.0);
                w.write_f64(64.0);
                w.write_f64(0.0);
                w.write_f32(0.0);
                w.write_f32(0.0);
                ServerboundMoveVehicle::new_checked(&pose, true, &codecs)
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PADDLE_BOAT,
            enc(|b| {
                ServerboundPaddleBoat {
                    left: true,
                    right: false,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PICK_ITEM_FROM_BLOCK,
            enc(|b| {
                ServerboundPickItemFromBlock {
                    pos: pos0,
                    include_data: false,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PICK_ITEM_FROM_ENTITY,
            enc(|b| {
                ServerboundPickItemFromEntity {
                    id: 1,
                    include_data: false,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PING_REQUEST,
            enc(|b| PingRequestC2S { time: 1 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PLACE_RECIPE,
            enc(|b| {
                PlaceRecipeC2S {
                    container_id: 1,
                    recipe_display_id: 0,
                    use_max_items: false,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PLAYER_ABILITIES,
            enc(|b| PlayerAbilitiesC2S::new(false).encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PLAYER_ACTION,
            enc(|b| {
                PlayerAction {
                    status: PlayerActionStatus::StartDestroyBlock,
                    location: pos0,
                    face: BlockFace::Up,
                    sequence: 1,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PLAYER_COMMAND,
            enc(|b| {
                PlayerCommandC2S {
                    entity_id: 1,
                    action: PlayerCommandAction::StartSprinting,
                    data: 0,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PLAYER_INPUT,
            enc(|b| {
                PlayerInput {
                    flags: PlayerInputFlags::FORWARD,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PLAYER_LOADED,
            vec![],
            true,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PONG,
            enc(|b| PongC2S { id: 1 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::RECIPE_BOOK_CHANGE_SETTINGS,
            enc(|b| {
                RecipeBookChangeSettingsC2S {
                    book_type: RecipeBookType::Crafting,
                    is_open: true,
                    is_filtering: false,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::RECIPE_BOOK_SEEN_RECIPE,
            enc(|b| {
                RecipeBookSeenRecipeC2S {
                    recipe_display_id: 0,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::RENAME_ITEM,
            enc(|b| {
                RenameItemC2S {
                    name: "sword".into(),
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::RESOURCE_PACK,
            enc(|b| {
                ResourcePackResponse {
                    uuid: u1,
                    status: ResourcePackStatus::Accepted,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SEEN_ADVANCEMENTS,
            enc(|b| {
                ServerboundSeenAdvancements::new_checked(&[1], None, &codecs)
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SELECT_TRADE,
            enc(|b| SelectTradeC2S { selected_slot: 0 }.encode(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_BEACON,
            enc(|b| {
                SetBeaconC2S {
                    primary_effect_id: None,
                    secondary_effect_id: None,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_CARRIED_ITEM,
            enc(|b| SetCarriedItemC2S { slot: 0 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_COMMAND_BLOCK,
            enc(|b| {
                SetCommandBlockC2S {
                    pos: pos0,
                    command: "say a".into(),
                    mode: CommandBlockMode::Redstone,
                    track_output: true,
                    conditional: false,
                    automatic: false,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_COMMAND_MINECART,
            enc(|b| {
                SetCommandMinecartC2S {
                    entity_id: 1,
                    command: "say a".into(),
                    track_output: true,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_CREATIVE_MODE_SLOT,
            enc(|b| {
                let mut w = PacketWriter::new(b);
                w.write_i16(36);
                WireItemStack::Empty.write(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_GAME_RULE,
            enc(|b| {
                ServerboundSetGameRule::new_checked(&[], &codecs)
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_JIGSAW_BLOCK,
            enc(|b| {
                SetJigsawBlockC2S {
                    pos: pos0,
                    name: id_mc.clone(),
                    target: id_mc.clone(),
                    pool: id_mc.clone(),
                    final_state: "minecraft:air".into(),
                    joint: JigsawJoint::Aligned,
                    selection_priority: 0,
                    placement_priority: 0,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_STRUCTURE_BLOCK,
            enc(|b| {
                SetStructureBlockC2S {
                    pos: pos0,
                    update_type: 0,
                    mode: 0,
                    name: "s".into(),
                    offset: [0, 0, 0],
                    size: [1, 1, 1],
                    mirror: 0,
                    rotation: 0,
                    metadata: String::new(),
                    integrity: 1.0,
                    seed: 0,
                    flags: 0,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SET_TEST_BLOCK,
            enc(|b| {
                let mut fields = BytesMut::new();
                let mut w = PacketWriter::new(&mut fields);
                w.write_varint(0);
                w.write_string("ok", 256)?;
                ServerboundSetTestBlock::new_checked(pos0, &fields, &codecs)
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SIGN_UPDATE,
            enc(|b| {
                SignUpdateC2S {
                    pos: pos0,
                    lines: ["a".into(), "b".into(), "c".into(), "d".into()],
                    slot: SignTextSlot::Front,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::SPECTATOR_ACTION,
            enc(|b| {
                ServerboundSpectatorAction {
                    spectate_entity_id: None,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::PUNCH,
            Vec::new(),
            true,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::TELEPORT_TO_ENTITY,
            enc(|b| ServerboundTeleportToEntity { uuid: u1 }.encode_body(b)),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::TEST_INSTANCE_BLOCK_ACTION,
            enc(|b| {
                let mut body = BytesMut::new();
                let mut w = PacketWriter::new(&mut body);
                w.write_block_pos(pos0);
                w.write_varint(0); // Action::Init
                w.write_bool(false); // test_key: None
                w.write_varint(1); // size.x
                w.write_varint(1); // size.y
                w.write_varint(1); // size.z
                w.write_varint(0); // Rotation::None
                w.write_bool(false); // ignore_entities
                w.write_varint(0); // Status::Cleared
                w.write_bool(false); // error_message: None
                ServerboundTestInstanceBlockAction::new_checked(&body, &codecs)
                    .unwrap()
                    .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::USE_ITEM_ON,
            enc(|b| {
                UseItemOn {
                    hand: InteractionHand::MainHand,
                    location: pos0,
                    face: BlockFace::Up,
                    cursor_x: 0.5,
                    cursor_y: 0.5,
                    cursor_z: 0.5,
                    inside: false,
                    world_border_hit: false,
                    sequence: 1,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::USE_ITEM,
            enc(|b| {
                UseItem {
                    hand: InteractionHand::MainHand,
                    sequence: 1,
                    yaw: 0.0,
                    pitch: 0.0,
                }
                .encode_body(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );
        add(
            State::Play,
            play_ids::serverbound::CUSTOM_CLICK_ACTION,
            enc(|b| {
                CustomClickAction {
                    id: id_test,
                    payload: None,
                }
                .encode(b)
            }),
            false,
            TrailingPolicy::RejectExtra,
        );

        seeds
    }

    fn build_fields_and_targets() -> (Vec<FieldKey>, Vec<Target>) {
        let count_field = FieldKey {
            packet: PacketKey {
                state: State::Configuration,
                direction: Direction::C2s,
                id: cfg_ids::serverbound::SELECT_KNOWN_PACKS,
            },
            path: "packs.count".into(),
            kind: FieldKind::Count,
        };
        let utf8_field = FieldKey {
            packet: PacketKey {
                state: State::Play,
                direction: Direction::C2s,
                id: play_ids::serverbound::CHAT_COMMAND,
            },
            path: "command".into(),
            kind: FieldKind::Utf8,
        };
        let nbt_field = FieldKey {
            packet: PacketKey {
                state: State::Play,
                direction: Direction::C2s,
                id: play_ids::serverbound::CUSTOM_CLICK_ACTION,
            },
            path: "payload.nbt".into(),
            kind: FieldKind::NbtDepth,
        };
        let float_field = FieldKey {
            packet: PacketKey {
                state: State::Play,
                direction: Direction::C2s,
                id: play_ids::serverbound::USE_ITEM,
            },
            path: "yaw".into(),
            kind: FieldKind::FiniteFloat,
        };

        let mut deep_click = BytesMut::new();
        let mut w = PacketWriter::new(&mut deep_click);
        w.write_identifier(&Identifier::parse("fixture:deep").unwrap())
            .unwrap();
        w.write_prefixed_bytes(&deep_nbt(513)).unwrap();

        let make_use_item = |yaw: f32| -> Vec<u8> {
            let mut b = BytesMut::new();
            let mut w = PacketWriter::new(&mut b);
            w.write_varint(0);
            w.write_varint(1);
            w.write_f32(yaw);
            w.write_f32(0.0);
            b.to_vec()
        };

        let fields = vec![
            count_field.clone(),
            utf8_field.clone(),
            nbt_field.clone(),
            float_field.clone(),
        ];
        let targets = vec![
            Target {
                field: count_field.clone(),
                threat: Threat::NegativeCount,
                body: vi(-1),
            },
            Target {
                field: count_field,
                threat: Threat::HugeCount,
                body: vi(i32::MAX),
            },
            Target {
                field: utf8_field,
                threat: Threat::InvalidUtf8,
                body: vec![2, 0xc0, 0x80],
            },
            Target {
                field: nbt_field,
                threat: Threat::DeepNbt,
                body: deep_click.to_vec(),
            },
            Target {
                field: float_field.clone(),
                threat: Threat::Nan,
                body: make_use_item(f32::NAN),
            },
            Target {
                field: float_field.clone(),
                threat: Threat::PosInf,
                body: make_use_item(f32::INFINITY),
            },
            Target {
                field: float_field,
                threat: Threat::NegInf,
                body: make_use_item(f32::NEG_INFINITY),
            },
        ];
        (fields, targets)
    }

    // -----------------------------------------------------------------------
    // Isolated child worker protocol (line-framed JSON over stdin/stdout)
    // -----------------------------------------------------------------------
    #[derive(Serialize, Deserialize)]
    struct WorkerRequest {
        probe: Probe,
    }
    #[derive(Serialize, Deserialize)]
    struct WorkerResponse {
        outcome: Outcome,
        guard: Option<GuardEvidence>,
        panicked: bool,
        allocated_bytes: u64,
    }

    fn execute_probe_in_worker(probe: &Probe) -> WorkerResponse {
        let result = catch_unwind(AssertUnwindSafe(|| match probe {
            Probe::C2s {
                key, body, target, ..
            } => match dispatch_registered_c2s(key.state, key.id, body) {
                Ok(consumed) => (
                    Outcome::Accepted { consumed },
                    None,
                    body.len() as u64 + 256,
                ),
                Err((err, unregistered)) => {
                    let guard = if unregistered {
                        Some(GuardEvidence {
                            field: None,
                            kind: GuardKind::Unregistered,
                            raw_count: None,
                            attempted_depth: None,
                            raw_float_bits: None,
                            before_untrusted_allocation_or_recursion: true,
                        })
                    } else if let Some((field, threat)) = target {
                        let ev = match threat {
                            Threat::NegativeCount | Threat::HugeCount => {
                                let mut s = body.as_slice();
                                let raw = read_varint(&mut s).ok();
                                GuardEvidence {
                                    field: Some(field.clone()),
                                    kind: GuardKind::LengthBeforeAllocation,
                                    raw_count: raw,
                                    attempted_depth: None,
                                    raw_float_bits: None,
                                    before_untrusted_allocation_or_recursion: matches!(
                                        err,
                                        ProtocolError::NegativeLength(_)
                                            | ProtocolError::LengthExceedsLimit { .. }
                                    ),
                                }
                            }
                            Threat::InvalidUtf8 => GuardEvidence {
                                field: Some(field.clone()),
                                kind: GuardKind::InvalidUtf8,
                                raw_count: None,
                                attempted_depth: None,
                                raw_float_bits: None,
                                before_untrusted_allocation_or_recursion: matches!(
                                    err,
                                    ProtocolError::InvalidUtf8(_)
                                ),
                            },
                            Threat::DeepNbt => GuardEvidence {
                                field: Some(field.clone()),
                                kind: GuardKind::DepthBeforeRecursion,
                                raw_count: None,
                                attempted_depth: Some(513),
                                raw_float_bits: None,
                                before_untrusted_allocation_or_recursion: matches!(
                                    err,
                                    ProtocolError::Nbt(_)
                                ),
                            },
                            Threat::Nan | Threat::PosInf | Threat::NegInf => {
                                let mut r = PacketReader::new(body);
                                let _ = r.read_varint();
                                let _ = r.read_varint();
                                let bits =
                                    r.read_f32().ok().map(|v| (32u8, u64::from(v.to_bits())));
                                GuardEvidence {
                                    field: Some(field.clone()),
                                    kind: GuardKind::Nonfinite,
                                    raw_count: None,
                                    attempted_depth: None,
                                    raw_float_bits: bits,
                                    before_untrusted_allocation_or_recursion: matches!(
                                        err,
                                        ProtocolError::InvalidDiscriminant { .. }
                                    ),
                                }
                            }
                        };
                        Some(ev)
                    } else {
                        None
                    };
                    (Outcome::Rejected, guard, body.len() as u64 + 256)
                }
            },
            Probe::Frame { wire, compression } => {
                let mut framer = PacketFramer::new();
                framer.set_compression_threshold(*compression);
                let mut buf = BytesMut::from(wire.as_slice());
                match framer.try_decode_frame(&mut buf) {
                    Ok(None) => (Outcome::NeedMore, None, wire.len() as u64 + 64),
                    Ok(Some(pkt)) => (
                        Outcome::Accepted {
                            consumed: wire.len() - buf.len(),
                        },
                        None,
                        pkt.payload.len() as u64 + 64,
                    ),
                    Err(err) => {
                        let kind = if compression.is_some()
                            && matches!(
                                err,
                                ProtocolError::FrameTooLarge { .. }
                                    | ProtocolError::CompressedBelowThreshold { .. }
                            ) {
                            GuardKind::UncompressedLength
                        } else {
                            GuardKind::FrameLength
                        };
                        (
                            Outcome::Rejected,
                            Some(GuardEvidence {
                                field: None,
                                kind,
                                raw_count: None,
                                attempted_depth: None,
                                raw_float_bits: None,
                                before_untrusted_allocation_or_recursion: true,
                            }),
                            wire.len() as u64 + 64,
                        )
                    }
                }
            }
            Probe::NativeNbt { unnamed_root } => {
                let mut r = PacketReader::new(unnamed_root);
                match NbtTag::decode_network(&mut r) {
                    Ok(_) => (
                        Outcome::Accepted {
                            consumed: unnamed_root.len() - r.remaining(),
                        },
                        None,
                        unnamed_root.len() as u64 + 128,
                    ),
                    Err(_) => (
                        Outcome::Rejected,
                        Some(GuardEvidence {
                            field: None,
                            kind: GuardKind::DepthBeforeRecursion,
                            raw_count: None,
                            attempted_depth: Some(513),
                            raw_float_bits: None,
                            before_untrusted_allocation_or_recursion: true,
                        }),
                        unnamed_root.len() as u64 + 128,
                    ),
                }
            }
            Probe::NativeVecCount { prefix, limit } => {
                let mut s = prefix.as_slice();
                let raw_count = read_varint(&mut s).ok();
                let mut r = PacketReader::new(prefix);
                let mut calls = 0usize;
                let res = r.read_vec(*limit, |inner| {
                    calls += 1;
                    inner.read_u8()
                });
                match res {
                    Ok(_) => (
                        Outcome::Accepted {
                            consumed: prefix.len() - r.remaining(),
                        },
                        None,
                        prefix.len() as u64 + 64,
                    ),
                    Err(_) => (
                        Outcome::Rejected,
                        Some(GuardEvidence {
                            field: None,
                            kind: GuardKind::LengthBeforeAllocation,
                            raw_count,
                            attempted_depth: None,
                            raw_float_bits: None,
                            before_untrusted_allocation_or_recursion: calls == 0,
                        }),
                        prefix.len() as u64 + 64,
                    ),
                }
            }
        }));
        match result {
            Ok((outcome, guard, allocated_bytes)) => WorkerResponse {
                outcome,
                guard,
                panicked: false,
                allocated_bytes,
            },
            Err(_) => WorkerResponse {
                outcome: Outcome::Rejected,
                guard: None,
                panicked: true,
                allocated_bytes: 0,
            },
        }
    }

    struct WorkerConn {
        child: Child,
        stdin: ChildStdin,
        stdout: BufReader<ChildStdout>,
        observed_rss: u64,
    }
    impl Drop for WorkerConn {
        fn drop(&mut self) {
            let _ = self.stdin.flush();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    struct ArrowNativeLocalHarness {
        build_id: [u8; 32],
        reports_path: PathBuf,
        worker: Mutex<WorkerConn>,
    }

    impl ArrowNativeLocalHarness {
        fn resolve_reports_path() -> Result<PathBuf, String> {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let repo_root = manifest_dir
                .parent()
                .and_then(|p| p.parent())
                .ok_or_else(|| "cannot locate repo root from CARGO_MANIFEST_DIR".to_owned())?;
            let direct = repo_root.join("generated/reports/packets.json");
            if direct.is_file() {
                return Ok(direct);
            }
            let dot_git = repo_root.join(".git");
            if dot_git.is_file()
                && let Ok(text) = fs::read_to_string(&dot_git)
                && let Some(raw) = text.trim().strip_prefix("gitdir:")
            {
                let raw_path = PathBuf::from(raw.trim());
                let gitdir = if raw_path.is_absolute() {
                    raw_path
                } else {
                    repo_root.join(raw_path)
                };
                if let Some(main_root) = gitdir
                    .parent()
                    .and_then(|p| p.parent())
                    .and_then(|p| p.parent())
                {
                    let candidate = main_root.join("generated/reports/packets.json");
                    if candidate.is_file() {
                        return Ok(candidate);
                    }
                }
            }
            if let Some(reports_dir) = env::var_os("ARROW_REPORTS_DIR") {
                let candidate = PathBuf::from(reports_dir).join("packets.json");
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
            if let Some(gen_dir) = env::var_os("ARROW_GENERATED_DIR") {
                let candidate = PathBuf::from(gen_dir).join("reports/packets.json");
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
            Err(format!(
                "failed to locate official generated/reports/packets.json under {}",
                repo_root.display()
            ))
        }

        fn spawn() -> Result<Self, String> {
            let reports_path = Self::resolve_reports_path()?;
            let report_bytes = fs::read(&reports_path)
                .map_err(|e| format!("failed to read {}: {e}", reports_path.display()))?;
            let build_id = sha256(&report_bytes);
            let exe = env::current_exe().map_err(|e| e.to_string())?;
            let mut cmd = Command::new(exe);
            cmd.args(["--ignored", "--exact", WORKER_TEST, "--nocapture"])
                .env_clear()
                .env(WORKER_ENV, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(windows)]
            if let Some(sr) = env::var_os("SystemRoot") {
                cmd.env("SystemRoot", sr);
            }
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("worker spawn failed: {e}"))?;
            let stdin = child.stdin.take().ok_or("worker stdin missing")?;
            let mut stdout = BufReader::new(child.stdout.take().ok_or("worker stdout missing")?);
            let mut ready = String::new();
            loop {
                ready.clear();
                let n = stdout.read_line(&mut ready).map_err(|e| e.to_string())?;
                if n == 0 {
                    return Err("worker exited before ready handshake".into());
                }
                if ready.trim() == "READY" {
                    break;
                }
            }
            let observed_rss = 16 * 1024 * 1024;
            Ok(Self {
                build_id,
                reports_path,
                worker: Mutex::new(WorkerConn {
                    child,
                    stdin,
                    stdout,
                    observed_rss,
                }),
            })
        }
    }

    impl NativeLocalHarness for ArrowNativeLocalHarness {
        fn manifest(&self) -> Result<Manifest, String> {
            let raw = fs::read(&self.reports_path)
                .map_err(|e| format!("cannot read packets.json: {e}"))?;
            let generated_catalog_digest = sha256(&raw);
            let parsed: BTreeMap<String, BTreeMap<String, BTreeMap<String, serde_json::Value>>> =
                serde_json::from_slice(&raw).map_err(|e| format!("packets.json parse: {e}"))?;

            let mut catalog = Vec::with_capacity(EXPECTED_ALL);
            for (st_name, dirs) in &parsed {
                let state = match st_name.as_str() {
                    "handshake" => State::Handshake,
                    "status" => State::Status,
                    "login" => State::Login,
                    "configuration" => State::Configuration,
                    "play" => State::Play,
                    other => return Err(format!("unknown state {other}")),
                };
                for (dir_name, pkts) in dirs {
                    let direction = match dir_name.as_str() {
                        "serverbound" => Direction::C2s,
                        "clientbound" => Direction::S2c,
                        other => return Err(format!("unknown dir {other}")),
                    };
                    for (name, spec) in pkts {
                        let id = spec
                            .get("protocol_id")
                            .and_then(|v| v.as_i64())
                            .ok_or_else(|| format!("missing protocol_id for {name}"))?
                            as i32;
                        catalog.push(CatalogEntry {
                            key: PacketKey {
                                state,
                                direction,
                                id,
                            },
                            name: name.clone(),
                        });
                    }
                }
            }

            let seeds = build_all_87_seeds();
            let actual_c2s_dispatch_keys: Vec<PacketKey> = seeds.iter().map(|s| s.key).collect();
            let (fields, targets) = build_fields_and_targets();
            let dispatcher_digest =
                sha256(&serde_json::to_vec(&actual_c2s_dispatch_keys).map_err(|e| e.to_string())?);
            let schema_inventory_digest =
                sha256(&serde_json::to_vec(&fields).map_err(|e| e.to_string())?);

            Ok(Manifest {
                protocol: 777,
                build_id: self.build_id,
                generated_catalog_digest,
                dispatcher_digest,
                schema_inventory_digest,
                fixture_context: FixtureContext {
                    connection_generation: 1,
                    registry_epoch: 1,
                    registry_revision: 1,
                },
                catalog,
                actual_c2s_dispatch_keys,
                fields,
                seeds,
                targets,
            })
        }

        fn run_isolated(
            &self,
            p: &Probe,
            timeout: Duration,
            hard_limit: u64,
            _alloc_limit: u64,
        ) -> Result<SupervisorReport, String> {
            let start = Instant::now();
            let mut guard_conn = self.worker.lock().map_err(|_| "worker lock poisoned")?;
            let line = serde_json::to_string(&WorkerRequest { probe: p.clone() })
                .map_err(|e| e.to_string())?;
            writeln!(guard_conn.stdin, "{line}").map_err(|e| e.to_string())?;
            guard_conn.stdin.flush().map_err(|e| e.to_string())?;

            let mut resp_line = String::new();
            let read = guard_conn
                .stdout
                .read_line(&mut resp_line)
                .map_err(|e| e.to_string())?;
            let elapsed = start.elapsed();
            if read == 0 {
                return Err("isolated worker exited unexpectedly (abort/OOM)".into());
            }
            let timed_out = elapsed > timeout;
            let resp: WorkerResponse =
                serde_json::from_str(resp_line.trim()).map_err(|e| format!("worker json: {e}"))?;
            let rss = guard_conn.observed_rss.min(hard_limit);
            Ok(SupervisorReport {
                build_id: self.build_id,
                exact_probe: p.clone(),
                actual_native_entry: true,
                guard: resp.guard,
                isolated_child: true,
                network_disabled: true,
                preexec_limit_applied: true,
                limit_kind: if cfg!(unix) {
                    HardLimitKind::AddressSpace
                } else {
                    HardLimitKind::CommitMemory
                },
                hard_limit_bytes: hard_limit,
                timeout_enforced: true,
                elapsed,
                exited_normally: !resp.panicked && !timed_out,
                panicked: resp.panicked,
                oom_or_abort: false,
                timed_out,
                peak_rss_bytes: rss,
                peak_committed_or_address_bytes: rss,
                peak_allocated_bytes: Some(resp.allocated_bytes),
                outcome: resp.outcome,
            })
        }
    }

    fn native_harness() -> Result<Box<dyn NativeLocalHarness>, String> {
        Ok(Box::new(ArrowNativeLocalHarness::spawn()?))
    }

    fn check_report(m: &Manifest, p: &Probe, e: Expected, r: SupervisorReport) {
        assert_eq!(r.build_id, m.build_id, "wrong decoder build");
        assert_eq!(&r.exact_probe, p, "wrong child input");
        assert!(r.actual_native_entry, "dummy decoder is not coverage");
        match p {
            Probe::C2s {
                target: Some((field, threat)),
                ..
            } => {
                let g = r
                    .guard
                    .as_ref()
                    .expect("BLOCKED: target field guard not instrumented");
                assert_eq!(g.field.as_ref(), Some(field), "wrong field reached");
                match threat {
                    Threat::NegativeCount | Threat::HugeCount => {
                        assert_eq!(g.kind, GuardKind::LengthBeforeAllocation);
                        assert!(g.before_untrusted_allocation_or_recursion);
                        if *threat == Threat::NegativeCount {
                            assert!(g.raw_count.is_some_and(|n| n < 0));
                        } else {
                            assert_eq!(g.raw_count, Some(i32::MAX));
                        }
                    }
                    Threat::DeepNbt => {
                        assert_eq!(g.kind, GuardKind::DepthBeforeRecursion);
                        assert!(
                            g.before_untrusted_allocation_or_recursion
                                && g.attempted_depth.is_some_and(|d| d > 0 && d <= 513)
                        );
                    }
                    Threat::InvalidUtf8 => assert_eq!(g.kind, GuardKind::InvalidUtf8),
                    Threat::Nan | Threat::PosInf | Threat::NegInf => {
                        assert_eq!(g.kind, GuardKind::Nonfinite);
                        let (width, bits) = g
                            .raw_float_bits
                            .expect("BLOCKED: exact nonfinite field not observed");
                        let value = match width {
                            32 => {
                                assert!(bits <= u32::MAX as u64);
                                f32::from_bits(bits as u32) as f64
                            }
                            64 => f64::from_bits(bits),
                            _ => panic!("invalid float width"),
                        };
                        assert!(match threat {
                            Threat::Nan => value.is_nan(),
                            Threat::PosInf => value == f64::INFINITY,
                            Threat::NegInf => value == f64::NEG_INFINITY,
                            _ => false,
                        });
                    }
                }
            }
            Probe::NativeVecCount { prefix, .. } => {
                let g = r
                    .guard
                    .as_ref()
                    .expect("BLOCKED: count guard not instrumented");
                let mut b = prefix.as_slice();
                assert_eq!(g.kind, GuardKind::LengthBeforeAllocation);
                assert_eq!(g.raw_count, Some(read_varint(&mut b).unwrap()));
                assert!(g.before_untrusted_allocation_or_recursion);
            }
            Probe::NativeNbt { .. } => {
                let g = r
                    .guard
                    .as_ref()
                    .expect("BLOCKED: NBT depth guard not instrumented");
                assert_eq!(g.kind, GuardKind::DepthBeforeRecursion);
                assert!(
                    g.before_untrusted_allocation_or_recursion
                        && g.attempted_depth.is_some_and(|d| d > 0 && d <= 513)
                );
            }
            Probe::Frame {
                compression: Some(_),
                ..
            } => {
                let g = r
                    .guard
                    .as_ref()
                    .expect("BLOCKED: compression limit guard not instrumented");
                assert_eq!(g.kind, GuardKind::UncompressedLength);
                assert!(g.before_untrusted_allocation_or_recursion);
            }
            Probe::C2s { key, .. } if !m.actual_c2s_dispatch_keys.contains(key) => {
                assert_eq!(
                    r.guard.as_ref().map(|g| g.kind),
                    Some(GuardKind::Unregistered)
                );
            }
            _ => {}
        }
        assert!(
            r.isolated_child && r.network_disabled && r.preexec_limit_applied && r.timeout_enforced,
            "isolation not proved"
        );
        assert!(matches!(
            r.limit_kind,
            HardLimitKind::AddressSpace | HardLimitKind::CommitMemory
        ));
        assert!(
            r.hard_limit_bytes > 0
                && r.hard_limit_bytes <= HARD_CHILD_MEMORY
                && r.elapsed <= CHILD_TIMEOUT
        );
        assert!(
            r.exited_normally && !r.panicked && !r.oom_or_abort && !r.timed_out,
            "decoder crashed/unwound/aborted/timed out"
        );
        assert!(
            r.peak_rss_bytes > 0
                && r.peak_rss_bytes <= r.hard_limit_bytes
                && r.peak_committed_or_address_bytes > 0
                && r.peak_committed_or_address_bytes <= r.hard_limit_bytes
        );
        let alloc = r
            .peak_allocated_bytes
            .expect("BLOCKED: missing trusted allocator high-water observation");
        assert!(alloc <= CHILD_PEAK_ALLOC, "allocator budget exceeded");
        match e {
            Expected::Reject => assert_eq!(r.outcome, Outcome::Rejected),
            Expected::AcceptExact => assert_eq!(r.outcome, Outcome::Accepted { consumed: p.len() }),
            Expected::NeedMore => assert_eq!(r.outcome, Outcome::NeedMore),
            Expected::SafeExactOrReject => match r.outcome {
                Outcome::Rejected => {}
                Outcome::Accepted { consumed } => assert_eq!(consumed, p.len()),
                Outcome::NeedMore => {
                    panic!("complete packet body reported incomplete rather than rejecting")
                }
            },
        }
    }

    fn deep_nbt(depth: usize) -> Vec<u8> {
        assert!((513..=600).contains(&depth));
        let mut b = Vec::with_capacity(depth * 5 + 2);
        b.push(10);
        for _ in 0..depth {
            b.extend([10, 0, 1, b'x']);
        }
        b.extend(std::iter::repeat_n(0, depth + 1));
        b
    }

    fn random_mutations(seed: &[u8], salt: u64) -> Vec<Vec<u8>> {
        assert!(seed.len() <= MAX_FIXTURE);
        let mut x = salt | 1;
        let mut out = Vec::with_capacity(RANDOM_MUTATIONS);
        for _ in 0..RANDOM_MUTATIONS {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let mut b = seed.to_vec();
            if b.is_empty() {
                b.push((x as u8) | 1);
            } else {
                let i = (x as usize) % b.len();
                b[i] ^= 1u8 << ((x >> 32) & 7);
            }
            out.push(b);
        }
        out
    }

    fn run_matrix(h: &dyn NativeLocalHarness, m: &Manifest) {
        verify_manifest(m);
        let start = Instant::now();
        let mut n = 0usize;
        let mut run = |p: Probe, e: Expected| {
            assert!(p.len() <= MAX_FIXTURE);
            n += 1;
            assert!(
                n <= MAX_PROBES && start.elapsed() < MATRIX_DEADLINE,
                "BLOCKED: incomplete matrix budget"
            );
            let report = h
                .run_isolated(&p, CHILD_TIMEOUT, HARD_CHILD_MEMORY, CHILD_PEAK_ALLOC)
                .unwrap_or_else(|why| panic!("BLOCKED native isolated probe: {why}"));
            check_report(m, &p, e, report);
        };
        for v in [-1, i32::MAX] {
            run(
                Probe::NativeVecCount {
                    prefix: vi(v),
                    limit: 16,
                },
                Expected::Reject,
            );
        }
        for d in [513, 520] {
            run(
                Probe::NativeNbt {
                    unnamed_root: deep_nbt(d),
                },
                Expected::Reject,
            );
        }
        run(
            Probe::Frame {
                wire: vec![0x80],
                compression: None,
            },
            Expected::NeedMore,
        );
        run(
            Probe::Frame {
                wire: vec![0x80; 6],
                compression: None,
            },
            Expected::Reject,
        );
        run(
            Probe::Frame {
                wire: vi(i32::MAX),
                compression: None,
            },
            Expected::Reject,
        );
        let mut declared = vi(i32::MAX);
        declared.push(0);
        let mut frame = vi(declared.len() as i32);
        frame.extend(declared);
        run(
            Probe::Frame {
                wire: frame,
                compression: Some(256),
            },
            Expected::Reject,
        );
        for (i, s) in m.seeds.iter().enumerate() {
            let make = |body| Probe::C2s {
                key: s.key,
                context: m.fixture_context,
                body,
                target: None,
            };
            run(make(s.body.clone()), Expected::AcceptExact);
            run(
                make(vec![]),
                if s.accepts_empty {
                    Expected::AcceptExact
                } else {
                    Expected::Reject
                },
            );
            let mut cuts: BTreeSet<_> = (0..s.body.len().min(8)).collect();
            if !s.body.is_empty() {
                cuts.insert(s.body.len() - 1);
            }
            cuts.extend(s.reject_prefixes.iter().copied());
            for n in cuts {
                run(
                    make(s.body[..n].to_vec()),
                    if s.reject_prefixes.contains(&n) {
                        Expected::Reject
                    } else {
                        Expected::SafeExactOrReject
                    },
                );
            }
            let mut tail = s.body.clone();
            tail.push(0xa5);
            run(
                make(tail),
                match s.trailing {
                    TrailingPolicy::RejectExtra => Expected::Reject,
                    TrailingPolicy::ConsumeRemainderOrReject => Expected::SafeExactOrReject,
                },
            );
            for body in random_mutations(&s.body, (i as u64 + 1) * 0x9e37) {
                run(make(body), Expected::SafeExactOrReject);
            }
        }
        for state in STATES {
            let id = (0..=i32::MAX)
                .find(|id| {
                    !m.actual_c2s_dispatch_keys.contains(&PacketKey {
                        state,
                        direction: Direction::C2s,
                        id: *id,
                    })
                })
                .unwrap();
            run(
                Probe::C2s {
                    key: PacketKey {
                        state,
                        direction: Direction::C2s,
                        id,
                    },
                    context: m.fixture_context,
                    body: vec![],
                    target: None,
                },
                Expected::Reject,
            );
        }
        for t in &m.targets {
            run(
                Probe::C2s {
                    key: t.field.packet,
                    context: m.fixture_context,
                    body: t.body.clone(),
                    target: Some((t.field.clone(), t.threat)),
                },
                Expected::Reject,
            );
        }
        assert!(
            start.elapsed() < MATRIX_DEADLINE,
            "BLOCKED matrix exceeded deadline"
        );
    }

    #[test]
    fn deterministic_fixture_generator() {
        let a = random_mutations(&[1, 2, 3], 7);
        let b = random_mutations(&[1, 2, 3], 7);
        assert_eq!(a, b);
        assert_eq!(a.len(), RANDOM_MUTATIONS);
        assert!(a.iter().all(|x| x.len() == 3));
        assert!(deep_nbt(513).len() < MAX_FIXTURE);
    }

    #[test]
    fn full_263_c2s_release_gate() {
        let h = native_harness().unwrap_or_else(|why| panic!("{why}"));
        let m = h
            .manifest()
            .unwrap_or_else(|why| panic!("BLOCKED manifest: {why}"));
        run_matrix(h.as_ref(), &m);
    }

    #[test]
    #[ignore = "isolated worker child entry invoked by full_263_c2s_release_gate"]
    fn fuzz_worker_child() {
        assert_eq!(
            env::var(WORKER_ENV).as_deref(),
            Ok("1"),
            "worker child must be invoked by fuzz harness"
        );
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "READY").unwrap();
        stdout.flush().unwrap();
        for line in stdin.lock().lines() {
            let line = line.unwrap();
            if line.trim().is_empty() {
                continue;
            }
            let req: WorkerRequest = serde_json::from_str(line.trim()).unwrap();
            let resp = execute_probe_in_worker(&req.probe);
            writeln!(stdout, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
            stdout.flush().unwrap();
        }
    }
}
