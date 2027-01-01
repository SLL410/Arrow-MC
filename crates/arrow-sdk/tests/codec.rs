//! The wire format, checked against hand-written bytes and against damaged frames.

use arrow_sdk::abi::codec::{
    self, DecodeError, EncodeError, HEADER_LEN, MAX_COMMANDS, MAX_PAYLOAD,
};
use arrow_sdk::abi::{EventReply, FrameHeader, FrameKind, SCHEMA_HASH, opcode};
use arrow_sdk::{
    ChatText, EventAction, GetPlayer, HostCommand, HostCommandBatch, HostEvent, HostQuery,
    HostReply, JavaRng, Location, PlayerRef, SendMessage, Teleport,
};

const UUID: [u8; 16] = *b"0123456789abcdef";

fn frame(kind: u8, code: u16, request: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = b"ARW1\x01\x00\x00\x00".to_vec();
    out.extend([kind, 0]);
    out.extend(code.to_le_bytes());
    out.extend(request.to_le_bytes());
    out.extend(SCHEMA_HASH.to_le_bytes());
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    out
}

fn chat(text: &str) -> Vec<u8> {
    let mut p = UUID.to_vec();
    p.extend(9u64.to_le_bytes());
    for t in ["Alex", text] {
        p.extend((t.len() as u32).to_le_bytes());
        p.extend(t.as_bytes());
    }
    p
}

/// A `PlayerRef` as a plugin gets one: out of an event.
fn player() -> PlayerRef {
    match codec::decode_event(&frame(4, 0x0402, 0, &chat("hi"))).unwrap() {
        HostEvent::PlayerChat(c) => c.player,
        other => panic!("expected a chat event, got {}", other.name()),
    }
}

fn teleport(x: f64) -> HostCommand {
    HostCommand::Teleport(Teleport {
        player: player(),
        to: Location::new(x, 70.5, -3.25, 90.0, -45.0),
    })
}

#[test]
fn hand_written_frames_decode_and_encode_to_the_same_bytes() {
    let query = frame(1, 0x0101, 77, &UUID);
    let decoded = codec::decode_query(&query).unwrap();
    assert_eq!(
        decoded,
        (77, HostQuery::GetPlayer(GetPlayer { uuid: UUID }))
    );
    assert_eq!(
        codec::encode_query(&decoded.1, 77).unwrap().as_bytes(),
        query
    );

    let mut body = vec![1];
    body.extend(UUID);
    body.extend(9u64.to_le_bytes());
    body.extend(4u32.to_le_bytes());
    body.extend(b"Alex");
    for v in [1.5f64, 64.0, -2.25] {
        body.extend(v.to_le_bytes());
    }
    for v in [180.0f32, 12.5] {
        body.extend(v.to_le_bytes());
    }
    body.push(1);
    body.extend(3u64.to_le_bytes());
    let bytes = frame(2, 0x0101, 77, &body);
    let reply = codec::decode_reply(&bytes, opcode::GET_PLAYER, 77).unwrap();
    let HostReply::GetPlayer(Some(found)) = &reply else {
        panic!("{reply:?}")
    };
    assert_eq!((found.player.uuid(), found.player.generation()), (UUID, 9));
    assert_eq!(
        (
            found.name.as_str(),
            found.on_ground,
            found.messages_delivered
        ),
        ("Alex", true, 3)
    );
    assert_eq!(found.location, Location::new(1.5, 64.0, -2.25, 180.0, 12.5));
    assert_eq!(codec::encode_reply(&reply, 77).unwrap().as_bytes(), bytes);
    assert_eq!(
        codec::decode_reply(&bytes, opcode::GET_PLAYER, 78),
        Err(DecodeError::WrongRequestId(77))
    );

    let bytes = frame(4, 0x0402, 0, &chat("안녕 👋"));
    let event = codec::decode_event(&bytes).unwrap();
    let HostEvent::PlayerChat(c) = &event else {
        panic!("{event:?}")
    };
    assert_eq!((c.name.as_str(), c.message.as_str()), ("Alex", "안녕 👋"));
    assert_eq!(codec::encode_event(&event).unwrap().as_bytes(), bytes);
}

#[test]
fn an_event_reply_keeps_command_order() {
    let mut batch = HostCommandBatch::default();
    batch.push(teleport(1.0)).unwrap();
    let text = ChatText::new("done").unwrap();
    batch
        .push(HostCommand::SendMessage(SendMessage {
            player: player(),
            text,
        }))
        .unwrap();
    batch.push(teleport(2.0)).unwrap();
    let reply = EventReply {
        action: EventAction::Cancel,
        batch,
    };
    let bytes = codec::encode_event_reply(&reply, opcode::PLAYER_CHAT).unwrap();
    assert_eq!(
        codec::decode_event_reply(bytes.as_bytes(), opcode::PLAYER_CHAT),
        Ok(reply.clone())
    );
    assert_eq!(
        codec::decode_event_reply(bytes.as_bytes(), opcode::PLAYER_JOIN),
        Err(DecodeError::WrongOpcode(0x0402))
    );
    let bytes = codec::encode_batch(&reply.batch).unwrap();
    assert_eq!(codec::decode_batch(bytes.as_bytes()), Ok(reply.batch));
}

#[test]
fn each_header_rule_has_its_own_error() {
    let good = frame(4, 0x0402, 0, &chat("hi"));
    let with = |at: usize, value: u8| {
        let mut bad = good.clone();
        bad[at] = value;
        codec::decode_event(&bad)
    };
    assert_eq!(with(0, b'X'), Err(DecodeError::BadMagic));
    assert_eq!(with(4, 2), Err(DecodeError::AbiMajor(2)));
    assert_eq!(with(6, 1), Err(DecodeError::AbiMinor(1)));
    assert_eq!(with(8, 9), Err(DecodeError::UnknownKind(9)));
    assert_eq!(with(8, 1), Err(DecodeError::WrongKind(FrameKind::Query)));
    assert_eq!(with(9, 0x80), Err(DecodeError::UnknownFlags(0x80)));
    assert_eq!(with(10, 0x03), Err(DecodeError::UnknownOpcode(0x0403)));
    assert!(matches!(
        with(16, good[16] ^ 1),
        Err(DecodeError::SchemaHash(_))
    ));
    assert_eq!(
        with(23, 0xFF),
        Err(DecodeError::PayloadTooLarge(
            0xFF00_0000 | (good.len() - HEADER_LEN) as u32
        ))
    );

    let mut long = good.clone();
    long.push(0);
    assert_eq!(
        codec::decode_event(&long),
        Err(DecodeError::TrailingBytes(1))
    );
    let mut inner = chat("hi");
    inner.push(0);
    assert_eq!(
        codec::decode_event(&frame(4, 0x0402, 0, &inner)),
        Err(DecodeError::TrailingBytes(1))
    );
    for cut in 0..good.len() {
        let expected = if cut < HEADER_LEN {
            DecodeError::Truncated
        } else {
            DecodeError::TruncatedPayload
        };
        assert_eq!(
            codec::decode_event(&good[..cut]),
            Err(expected),
            "cut at {cut}"
        );
    }
}

#[test]
fn values_outside_their_type_are_rejected() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            HostCommandBatch::default().push(teleport(bad)),
            Err(EncodeError::NotFinite)
        );
        let mut batch = HostCommandBatch::default();
        batch.push(teleport(1.0)).unwrap();
        let mut bytes = codec::encode_batch(&batch).unwrap().as_bytes().to_vec();
        // header, dropped, count, opcode, length, uuid, generation
        let x = HEADER_LEN + 4 + 4 + 2 + 4 + 16 + 8;
        assert_eq!(bytes[x..x + 8], 1.0f64.to_le_bytes());
        bytes[x..x + 8].copy_from_slice(&bad.to_le_bytes());
        assert_eq!(codec::decode_batch(&bytes), Err(DecodeError::NotFinite));
    }
    assert_eq!(
        codec::decode_event(&frame(4, 0x0402, 0, &chat(&"x".repeat(4097)))),
        Err(DecodeError::TextTooLong(4097))
    );
    let mut utf8 = chat("hi");
    *utf8.last_mut().unwrap() = 0xFF;
    assert_eq!(
        codec::decode_event(&frame(4, 0x0402, 0, &utf8)),
        Err(DecodeError::NotUtf8)
    );
    assert_eq!(
        codec::decode_reply(&frame(2, 0x0101, 1, &[2]), 0x0101, 1),
        Err(DecodeError::NonCanonical(2))
    );
    let many = [0u32.to_le_bytes(), (MAX_COMMANDS as u32 + 1).to_le_bytes()].concat();
    assert_eq!(
        codec::decode_batch(&frame(3, 0, 0, &many)),
        Err(DecodeError::TooManyCommands(4097))
    );
}

#[test]
fn a_full_batch_counts_what_it_drops_and_still_encodes() {
    let mut batch = HostCommandBatch::default();
    for i in 0..MAX_COMMANDS + 3 {
        batch.push(teleport(i as f64)).unwrap();
    }
    assert_eq!((batch.commands().len(), batch.dropped()), (MAX_COMMANDS, 3));

    // 4096 commands of the largest text exceed 16 MiB.
    let mut batch = HostCommandBatch::default();
    let text = ChatText::new("x".repeat(4096)).unwrap();
    for _ in 0..MAX_COMMANDS {
        batch
            .push(HostCommand::SendMessage(SendMessage {
                player: player(),
                text: text.clone(),
            }))
            .unwrap();
    }
    assert!(batch.dropped() > 0);
    batch.push(teleport(0.0)).unwrap();
    assert_eq!(
        batch.commands().len() + batch.dropped() as usize,
        MAX_COMMANDS + 1,
        "a small later command may not overtake"
    );
    let bytes = codec::encode_event_reply(
        &EventReply {
            action: EventAction::Continue,
            batch: batch.clone(),
        },
        0x0402,
    )
    .unwrap();
    assert!(bytes.as_bytes().len() <= HEADER_LEN + MAX_PAYLOAD);
    assert_eq!(
        codec::decode_event_reply(bytes.as_bytes(), 0x0402)
            .unwrap()
            .batch,
        batch
    );
}

fn decode_all(bytes: &[u8]) -> usize {
    let mut accepted = 0;
    if let Ok((id, q)) = codec::decode_query(bytes) {
        assert_eq!(codec::encode_query(&q, id).unwrap().as_bytes(), bytes);
        accepted += 1;
    }
    if let Ok(e) = codec::decode_event(bytes)
        && bytes[12..16] == [0; 4]
    {
        assert_eq!(codec::encode_event(&e).unwrap().as_bytes(), bytes);
        accepted += 1;
    }
    if let Ok(b) = codec::decode_batch(bytes)
        && bytes[12..16] == [0; 4]
    {
        assert_eq!(codec::encode_batch(&b).unwrap().as_bytes(), bytes);
        accepted += 1;
    }
    accepted
        + usize::from(codec::decode_reply(bytes, 0x0101, 1).is_ok())
        + usize::from(codec::decode_event_reply(bytes, 0x0402).is_ok())
}

/// Random bytes, and valid frames with random damage. Whatever is accepted must encode back to the
/// same bytes.
#[test]
fn fuzzed_bytes_never_panic_and_accepted_frames_are_canonical() {
    let mut batch = HostCommandBatch::default();
    batch.push(teleport(4.0)).unwrap();
    batch
        .push(HostCommand::SendMessage(SendMessage {
            player: player(),
            text: ChatText::new("fuzz").unwrap(),
        }))
        .unwrap();
    let reply = EventReply {
        action: EventAction::Cancel,
        batch,
    };
    let seeds = [
        frame(1, 0x0101, 1, &UUID),
        frame(4, 0x0402, 0, &chat("seed")),
        codec::encode_batch(&reply.batch)
            .unwrap()
            .as_bytes()
            .to_vec(),
        codec::encode_event_reply(&reply, 0x0402)
            .unwrap()
            .as_bytes()
            .to_vec(),
        frame(2, 0x0101, 1, &[0]),
    ];
    assert!(seeds.iter().all(|s| decode_all(s) == 1));
    let mut rng = JavaRng::new(0x4152_5731);
    let mut accepted = 0;
    for round in 0..200_000 {
        let mut bytes = if round % 4 == 0 {
            (0..rng.next_int_bound(96))
                .map(|_| rng.next_int() as u8)
                .collect()
        } else {
            seeds[rng.next_int_bound(seeds.len() as i32) as usize].clone()
        };
        for _ in 0..rng.next_int_bound(4) {
            if bytes.is_empty() {
                break;
            }
            let at = rng.next_int_bound(bytes.len() as i32) as usize;
            match rng.next_int_bound(4) {
                0 => bytes.truncate(at),
                1 => bytes.insert(at, rng.next_int() as u8),
                2 => bytes[at] = 0xFF,
                _ => bytes[at] ^= 1 << rng.next_int_bound(8),
            }
        }
        accepted += decode_all(&bytes);
    }
    assert!(
        accepted > 10_000,
        "only {accepted} frames reached the canonical check"
    );
}

/// The golden vectors are written independently of this codec.
#[test]
fn golden_header_vectors() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../verify/vectors/v1.json");
    let file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let vectors = file["vectors"].as_array().unwrap();
    assert!(vectors.len() >= 11);
    for v in vectors {
        let hex = v["hex"].as_str().unwrap();
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let result = FrameHeader::decode(&bytes);
        if v["expect"] == "ok_header" {
            let (h, payload) = result.unwrap();
            let actual = serde_json::json!({
                "abi_major": h.abi_major, "abi_minor": h.abi_minor, "kind": h.kind as u8, "flags": 0, "opcode": h.opcode,
                "request_id": h.request_id, "schema_hash": h.schema_hash, "payload_len": h.payload_len,
            });
            assert_eq!(actual, v["fields"], "{}", v["name"]);
            assert_eq!(payload.len(), h.payload_len as usize);
            continue;
        }
        let reason = match result.unwrap_err() {
            DecodeError::BadMagic => "bad_magic",
            DecodeError::AbiMajor(_) => "unsupported_major",
            DecodeError::UnknownFlags(_) => "invalid_flags",
            DecodeError::UnknownKind(_) => "unknown_kind",
            DecodeError::Truncated => "truncated",
            DecodeError::TruncatedPayload => "truncated_payload",
            DecodeError::PayloadTooLarge(_) => "payload_too_large",
            DecodeError::TrailingBytes(_) => "trailing_bytes",
            DecodeError::UnknownOpcode(_) => "unknown_opcode",
            other => panic!("{}: {other:?}", v["name"]),
        };
        assert_eq!(v["reason"], reason, "{}", v["name"]);
    }
}
