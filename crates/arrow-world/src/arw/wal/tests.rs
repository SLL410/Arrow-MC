use super::*;
#[test]
fn negatives() {
    assert_eq!(
        RegionCoord::from_chunk(-1, -33),
        RegionCoord { rx: -1, rz: -2 }
    );
}
#[test]
fn header_twenty() {
    assert_eq!(header(RegionCoord { rx: -1, rz: 2 }).len(), 20);
}
#[test]
fn crc_standard() {
    assert_eq!(crc32(b"123456789"), 0xcbf43926);
}
#[test]
fn region_mismatch() {
    let c = RegionCoord { rx: 0, rz: 0 };
    assert!(WalOp::DeleteChunk { cx: -1, cz: 0 }.validate(c).is_err());
}
#[test]
fn block_bounds() {
    let c = RegionCoord { rx: 0, rz: 0 };
    assert!(
        WalOp::SetBlock {
            cx: 0,
            cz: 0,
            lx: 16,
            y: 64,
            lz: 0,
            block_state: "air".into()
        }
        .validate(c)
        .is_err()
    );
    assert!(
        WalOp::RemoveBlockEntity {
            cx: 0,
            cz: 0,
            x: 16,
            y: 64,
            z: 0
        }
        .validate(c)
        .is_err()
    );
}
#[test]
fn strict_record() {
    let c = RegionCoord { rx: 0, rz: 0 };
    let r = WalRecord {
        seq: 1,
        op: WalOp::DeleteChunk { cx: 0, cz: 0 },
    };
    let mut b = encode_record(c, &r).unwrap();
    assert_eq!(decode_record(c, &b).unwrap(), r);
    b.push(0);
    assert!(decode_record(c, &b).is_err());
}
#[cfg(unix)]
mod disk {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    // Synthetic byte fixtures, not valid Minecraft containers or actual
    // durability-power-loss evidence. Real adapter must prove semantics.
    struct Fixture;
    impl WalValidation for Fixture {
        fn validate_base_bytes(&self, _: RegionCoord, b: &[u8]) -> Result<()> {
            if b.is_empty() {
                invalid("fixture base")
            } else {
                Ok(())
            }
        }
        fn validate_base_file(&self, _: RegionCoord, p: &Path) -> Result<()> {
            if regular(p)? == 0 {
                invalid("fixture base")
            } else {
                Ok(())
            }
        }
        fn validate_op(
            &self,
            _: RegionCoord,
            _: &Path,
            _: &RegionWalOverlay,
            _: &WalOp,
        ) -> Result<()> {
            Ok(())
        }
        fn validate_compaction(
            &self,
            _: RegionCoord,
            _: &Path,
            plan: &CompactionPlan,
            b: &[u8],
        ) -> Result<()> {
            if b == &plan.snapshot_through_seq.to_le_bytes()[..] {
                Ok(())
            } else {
                invalid("fixture compaction witness")
            }
        }
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            loop {
                let p = std::env::temp_dir().join(format!(
                    "arw-wal-fixture-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&p) {
                    Ok(()) => return Self(p),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{e}"),
                }
            }
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn c() -> RegionCoord {
        RegionCoord { rx: 0, rz: 0 }
    }
    fn create(t: &Temp) -> RegionWalWriter {
        RegionWalWriter::create(
            &t.0,
            c(),
            b"base",
            Arc::new(Fixture),
            Arc::new(StdDirectorySync),
        )
        .unwrap()
        .0
    }
    fn open(t: &Temp) -> Result<(RegionWalWriter, WalReplayReport)> {
        RegionWalWriter::open(&t.0, c(), Arc::new(Fixture), Arc::new(StdDirectorySync))
    }
    fn block(x: u8, name: &str) -> WalOp {
        WalOp::SetBlock {
            cx: 0,
            cz: 0,
            lx: x,
            y: 64,
            lz: 0,
            block_state: name.into(),
        }
    }
    #[test]
    fn append_reload() {
        let t = Temp::new();
        let mut w = create(&t);
        assert_eq!(w.append(block(0, "stone")).unwrap(), 1);
        drop(w);
        let (w, r) = open(&t).unwrap();
        assert_eq!(r.last_seq, 1);
        assert_eq!(w.overlay.block_edits[&(0, 0)][&(0, 64, 0)], "stone");
    }
    #[test]
    fn batch_last_wins() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(WalOp::SetBlockBatch {
            cx: 0,
            cz: 0,
            palette: vec!["a".into(), "b".into()],
            edits: vec![(0, 64, 0, 0), (0, 64, 0, 1)],
        })
        .unwrap();
        assert_eq!(w.overlay.block_edits[&(0, 0)][&(0, 64, 0)], "b");
    }
    #[test]
    fn delete_replace_precedence() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        w.append(WalOp::DeleteChunk { cx: 0, cz: 0 }).unwrap();
        assert!(w.append(block(1, "b")).is_err());
        w.append(WalOp::ReplaceChunkRaw {
            cx: 0,
            cz: 0,
            chunk_blob: vec![1],
        })
        .unwrap();
        w.append(block(1, "b")).unwrap();
        assert!(!w.overlay.deleted_chunks.contains(&(0, 0)));
        assert!(!w.overlay.block_edits[&(0, 0)].contains_key(&(0, 64, 0)));
        assert_eq!(w.overlay.ordered_records.len(), 4);
    }
    #[test]
    fn be_and_display_order() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(WalOp::SetBlockEntity {
            cx: 0,
            cz: 0,
            x: 0,
            y: 64,
            z: 0,
            id: "be".into(),
            nbt_bytes: vec![1],
        })
        .unwrap();
        w.append(WalOp::UpsertDisplay {
            id: [1; 16],
            entity_bytes: vec![2],
        })
        .unwrap();
        w.append(WalOp::ReplaceChunkRaw {
            cx: 0,
            cz: 0,
            chunk_blob: vec![3],
        })
        .unwrap();
        w.append(WalOp::RemoveDisplay { id: [1; 16] }).unwrap();
        assert!(w.overlay.block_entity_edits.is_empty());
        assert_eq!(w.overlay.display_edits[&[1; 16]], None);
        drop(w);
        assert_eq!(open(&t).unwrap().0.overlay.ordered_records.len(), 4);
    }
    fn suffix(w: &mut RegionWalWriter, flip: bool) {
        let mut b = encode_record(
            c(),
            &WalRecord {
                seq: 2,
                op: block(1, "b"),
            },
        )
        .unwrap();
        if flip {
            let n = b.len();
            b[n - 1] ^= 1;
        } else {
            b.truncate(b.len() - 2);
        }
        w.wal.seek(SeekFrom::End(0)).unwrap();
        w.wal.write_all(&b).unwrap();
        w.wal.sync_all().unwrap();
    }
    #[test]
    fn torn_unacked() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        suffix(&mut w, false);
        drop(w);
        let (w, r) = open(&t).unwrap();
        assert_eq!(r.last_seq, 1);
        assert!(r.corrupt_tail_detected && r.truncated_tail_bytes > 0);
        assert_eq!(regular(w.active_wal_path()).unwrap(), w.wal_bytes());
    }
    #[test]
    fn crc_bad_unacked() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        suffix(&mut w, true);
        drop(w);
        let (_, r) = open(&t).unwrap();
        assert_eq!(r.last_seq, 1);
        assert!(r.corrupt_tail_detected);
    }
    #[test]
    fn zero_unacknowledged_wal_tail_recovers_and_appends() {
        for len in [REC_HEAD, ACK_LEN, MAX_PAYLOAD + REC_OVERHEAD + 1] {
            let t = Temp::new();
            let mut w = create(&t);
            assert_eq!(w.append(block(0, "a")).unwrap(), 1);
            let wal_path = w.paths.base.with_extension("arw.wal");
            let ack_path = w.paths.ack.clone();
            let wal_prefix = fs::read(&wal_path).unwrap();
            let ack_prefix = fs::read(&ack_path).unwrap();
            w.wal.seek(SeekFrom::End(0)).unwrap();
            w.wal.write_all(&vec![0; len]).unwrap();
            w.wal.sync_all().unwrap();
            drop(w);

            let (mut w, r) = open(&t).unwrap();
            assert_eq!(
                (r.valid_records, r.last_seq, r.truncated_tail_bytes),
                (1, 1, len)
            );
            assert!(r.corrupt_tail_detected);
            assert_eq!(w.overlay.block_edits[&(0, 0)][&(0, 64, 0)], "a");
            assert_eq!(fs::read(&wal_path).unwrap(), wal_prefix);
            assert_eq!(fs::read(&ack_path).unwrap(), ack_prefix);
            assert_eq!(w.append(block(1, "b")).unwrap(), 2);
            drop(w);
            let (w, r) = open(&t).unwrap();
            assert_eq!(
                (r.valid_records, r.last_seq, r.truncated_tail_bytes),
                (2, 2, 0)
            );
            assert!(!r.corrupt_tail_detected);
            assert_eq!(w.overlay.block_edits[&(0, 0)][&(0, 64, 0)], "a");
            assert_eq!(w.overlay.block_edits[&(0, 0)][&(1, 64, 0)], "b");
        }

        // A zero header is not enough: reject a nonzero byte later in the
        // suffix, and do not modify either physical file on failure.
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        let mut mixed = vec![0; 65_537];
        *mixed.last_mut().unwrap() = 1;
        w.wal.seek(SeekFrom::End(0)).unwrap();
        w.wal.write_all(&mixed).unwrap();
        w.wal.sync_all().unwrap();
        let wal_path = w.paths.wal.clone();
        let ack_path = w.paths.ack.clone();
        let before = (fs::read(&wal_path).unwrap(), fs::read(&ack_path).unwrap());
        drop(w);
        assert!(matches!(open(&t), Err(WalError::Corrupt(_))));
        assert_eq!(
            (fs::read(&wal_path).unwrap(), fs::read(&ack_path).unwrap()),
            before
        );
    }

    #[test]
    fn zero_last_receipt_recovers_exact_next_record_and_appends() {
        // The same physical state can be an interrupted receipt write or
        // damage to the previously acknowledged last receipt. In both cases
        // the exact valid WAL record is preserved, never discarded.
        for already_acknowledged in [false, true] {
            let t = Temp::new();
            let mut w = create(&t);
            assert_eq!(w.append(block(0, "a")).unwrap(), 1);
            let ack_offset = w.ack_end;
            let wal_end = w.wal_end;
            let wal_path = w.paths.wal.clone();
            let ack_path = w.paths.ack.clone();
            let ack_prefix = fs::read(&ack_path).unwrap();
            let next = encode_record(
                c(),
                &WalRecord {
                    seq: 2,
                    op: block(1, "b"),
                },
            )
            .unwrap();
            if already_acknowledged {
                assert_eq!(w.append(block(1, "b")).unwrap(), 2);
            } else {
                w.wal.seek(SeekFrom::End(0)).unwrap();
                w.wal.write_all(&next).unwrap();
                w.wal.sync_all().unwrap();
            }
            let expected_receipt = receipt(2, wal_end + next.len() as u64, &next);
            w.ack.seek(SeekFrom::Start(ack_offset)).unwrap();
            w.ack.write_all(&[0; ACK_LEN]).unwrap();
            w.ack.sync_all().unwrap();
            let wal_before = fs::read(&wal_path).unwrap();
            drop(w);

            let (mut w, r) = open(&t).unwrap();
            assert_eq!(
                (r.valid_records, r.last_seq, r.truncated_tail_bytes),
                (2, 2, 0)
            );
            assert!(r.corrupt_tail_detected);
            assert_eq!(fs::read(&wal_path).unwrap(), wal_before);
            assert_eq!(
                fs::read(&ack_path).unwrap(),
                [ack_prefix, expected_receipt].concat()
            );
            assert_eq!(w.overlay.block_edits[&(0, 0)][&(0, 64, 0)], "a");
            assert_eq!(w.overlay.block_edits[&(0, 0)][&(1, 64, 0)], "b");
            assert_eq!(w.append(block(2, "c")).unwrap(), 3);
            drop(w);
            let (w, r) = open(&t).unwrap();
            assert_eq!(
                (r.valid_records, r.last_seq, r.truncated_tail_bytes),
                (3, 3, 0)
            );
            assert!(!r.corrupt_tail_detected);
            for (x, name) in [(0, "a"), (1, "b"), (2, "c")] {
                assert_eq!(w.overlay.block_edits[&(0, 0)][&(x, 64, 0)], name);
            }
        }

        // Invalid earlier receipt, more than one next WAL record, bad WAL
        // CRC, and a CRC-valid receipt binding different bytes all refuse.
        #[derive(Debug)]
        enum Damage {
            EarlierReceipt,
            TwoRecords,
            BadWalCrc,
            WrongReceiptDigest,
        }
        for damage in [
            Damage::EarlierReceipt,
            Damage::TwoRecords,
            Damage::BadWalCrc,
            Damage::WrongReceiptDigest,
        ] {
            let t = Temp::new();
            let mut w = create(&t);
            w.append(block(0, "a")).unwrap();
            let wal_path = w.paths.wal.clone();
            let ack_path = w.paths.ack.clone();
            if matches!(damage, Damage::EarlierReceipt) {
                w.append(block(1, "b")).unwrap();
                w.ack.seek(SeekFrom::Start(ACK_HEADER as u64)).unwrap();
                w.ack.write_all(&[0; ACK_LEN]).unwrap();
            } else {
                let mut next = encode_record(
                    c(),
                    &WalRecord {
                        seq: 2,
                        op: block(1, "b"),
                    },
                )
                .unwrap();
                if matches!(damage, Damage::BadWalCrc) {
                    *next.last_mut().unwrap() ^= 1;
                }
                w.wal.seek(SeekFrom::End(0)).unwrap();
                w.wal.write_all(&next).unwrap();
                if matches!(damage, Damage::TwoRecords) {
                    let extra = encode_record(
                        c(),
                        &WalRecord {
                            seq: 3,
                            op: block(2, "c"),
                        },
                    )
                    .unwrap();
                    w.wal.write_all(&extra).unwrap();
                }
                w.wal.sync_all().unwrap();
                w.ack.seek(SeekFrom::End(0)).unwrap();
                if matches!(damage, Damage::WrongReceiptDigest) {
                    let wrong = encode_record(
                        c(),
                        &WalRecord {
                            seq: 2,
                            op: block(1, "x"),
                        },
                    )
                    .unwrap();
                    assert_eq!(wrong.len(), next.len());
                    w.ack
                        .write_all(&receipt(2, w.wal_end + next.len() as u64, &wrong))
                        .unwrap();
                } else {
                    w.ack.write_all(&[0; ACK_LEN]).unwrap();
                }
            }
            w.ack.sync_all().unwrap();
            let before = (fs::read(&wal_path).unwrap(), fs::read(&ack_path).unwrap());
            drop(w);
            assert!(matches!(open(&t), Err(WalError::Corrupt(_))), "{damage:?}");
            assert_eq!(
                (fs::read(&wal_path).unwrap(), fs::read(&ack_path).unwrap()),
                before
            );
        }
    }

    #[test]
    fn crc_bad_acked_quarantine() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        let len = w.wal_end;
        let byte = read_exact_at(&mut w.wal, len - 1, 1).unwrap()[0] ^ 1;
        w.wal.seek(SeekFrom::Start(len - 1)).unwrap();
        w.wal.write_all(&[byte]).unwrap();
        w.wal.sync_all().unwrap();
        drop(w);
        assert!(matches!(open(&t), Err(WalError::Corrupt(_))));
        assert_eq!(regular(&region_wal_path(&t.0, c())).unwrap(), len);
    }
    #[test]
    fn compact_concurrent_tail() {
        let t = Temp::new();
        let mut w = create(&t);
        for n in 0..5 {
            w.append(block(n, "a")).unwrap();
        }
        let p = w.begin_compaction().unwrap();
        assert_eq!(p.snapshot_through_seq, 5);
        w.append(block(5, "b")).unwrap();
        w.append(block(6, "c")).unwrap();
        let result = w
            .commit_compaction(&region_arw_path(&t.0, c()), &5u64.to_le_bytes(), 5)
            .unwrap();
        assert_eq!(
            (
                result.compacted_through_seq,
                result.last_seq,
                result.retained_records
            ),
            (5, 7, 2)
        );
        assert_ne!(result.active_base_path, region_arw_path(&t.0, c()));
        drop(w);
        let (mut w, r) = open(&t).unwrap();
        assert_eq!((r.compacted_through_seq, r.last_seq), (5, 7));
        assert_eq!(
            w.overlay
                .ordered_records
                .iter()
                .map(|r| r.seq)
                .collect::<Vec<_>>(),
            vec![6, 7]
        );
        assert_eq!(w.append(block(7, "d")).unwrap(), 8);
    }
    #[test]
    fn stale_plan() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        w.begin_compaction().unwrap();
        assert!(
            w.commit_compaction(&region_arw_path(&t.0, c()), &2u64.to_le_bytes(), 2)
                .is_err()
        );
        assert_eq!(w.generation(), 0);
    }
    #[test]
    fn partial_receipt_suffix() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        let b = encode_record(
            c(),
            &WalRecord {
                seq: 2,
                op: block(1, "b"),
            },
        )
        .unwrap();
        let a = receipt(2, w.wal_end + b.len() as u64, &b);
        w.wal.seek(SeekFrom::End(0)).unwrap();
        w.wal.write_all(&b).unwrap();
        w.wal.sync_all().unwrap();
        w.ack.seek(SeekFrom::End(0)).unwrap();
        w.ack.write_all(&a[..11]).unwrap();
        w.ack.sync_all().unwrap();
        drop(w);
        let (_, r) = open(&t).unwrap();
        assert_eq!(r.last_seq, 1);
        assert!(r.truncated_tail_bytes > 0 && r.corrupt_tail_detected);
    }
    #[test]
    fn two_unack_records_quarantine() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        for seq in 2..=3 {
            let b = encode_record(
                c(),
                &WalRecord {
                    seq,
                    op: block(1, "b"),
                },
            )
            .unwrap();
            w.wal.seek(SeekFrom::End(0)).unwrap();
            w.wal.write_all(&b).unwrap();
        }
        w.wal.sync_all().unwrap();
        let len = w.wal.metadata().unwrap().len();
        drop(w);
        assert!(matches!(open(&t), Err(WalError::Corrupt(_))));
        assert_eq!(regular(&region_wal_path(&t.0, c())).unwrap(), len);
    }
    #[test]
    fn corrupt_highest_no_rollback() {
        let t = Temp::new();
        let mut w = create(&t);
        w.append(block(0, "a")).unwrap();
        w.begin_compaction().unwrap();
        w.commit_compaction(&region_arw_path(&t.0, c()), &1u64.to_le_bytes(), 1)
            .unwrap();
        w.append(block(1, "b")).unwrap();
        drop(w);
        let path = manifest_path(&t.0, c(), 1);
        let mut f = OpenOptions::new().write(true).open(path).unwrap();
        f.write_all(b"!").unwrap();
        f.sync_all().unwrap();
        assert!(matches!(open(&t), Err(WalError::Corrupt(_))));
    }
    #[test]
    fn unsupported_sync_before_write() {
        struct Nope;
        impl DirectorySync for Nope {
            fn sync_dir(&self, _: &Path) -> WalResult<()> {
                Err(WalError::DurabilityUnavailable("fixture"))
            }
        }
        let t = Temp::new();
        assert!(
            RegionWalWriter::create(&t.0, c(), b"base", Arc::new(Fixture), Arc::new(Nope)).is_err()
        );
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 0);
    }
    #[test]
    fn wrong_region_header() {
        let t = Temp::new();
        let mut w = create(&t);
        w.wal.seek(SeekFrom::Start(12)).unwrap();
        w.wal.write_all(&1i32.to_le_bytes()).unwrap();
        w.wal.sync_all().unwrap();
        drop(w);
        assert!(matches!(open(&t), Err(WalError::Corrupt(_))));
    }
}

mod verified_validator_and_digest {
    use super::*;
    use crate::arw::container::{
        ArwArchiveInput, ArwChunkInput, ArwFlags, ChunkBiomeSectionInput, ChunkBlockSectionInput,
        InternedBlockEntity, ZlibCompressor, build_archive,
    };
    use arrow_protocol::nbt::{
        NbtCompound, NbtTag, encode_named_compound, encode_network_compound,
    };
    use bytes::BytesMut;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
    struct CrossTemp(PathBuf);
    impl CrossTemp {
        fn new() -> Self {
            loop {
                let p = std::env::temp_dir().join(format!(
                    "arw-wal-verified-{}-{}",
                    std::process::id(),
                    NEXT_DIR.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&p) {
                    Ok(()) => return Self(p),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{e}"),
                }
            }
        }
    }
    impl Drop for CrossTemp {
        fn drop(&mut self) {
            if let Err(e) = fs::remove_dir_all(&self.0) {
                eprintln!("wal test cleanup: {e}");
            }
        }
    }
    struct TestDirSync;
    impl DirectorySync for TestDirSync {
        fn sync_dir(&self, dir: &Path) -> WalResult<()> {
            if !fs::symlink_metadata(dir)?.is_dir() {
                return Err(WalError::Invalid("test dir sync target"));
            }
            Ok(())
        }
    }
    fn test_fingerprint() -> Hash {
        [0x5A; 32]
    }
    fn test_biomes() -> BTreeSet<String> {
        BTreeSet::from(["minecraft:plains".into(), "minecraft:desert".into()])
    }
    fn make_validator(nbt: BlockEntityNbtEncoding) -> Arc<ArchiveWalValidator> {
        Arc::new(
            ArchiveWalValidator::new(
                Arc::new(ZlibCompressor::default()),
                test_fingerprint(),
                test_biomes(),
                nbt,
                ArchiveMutationProfile::ArwChunkAndDisplayScene,
            )
            .unwrap(),
        )
    }
    fn be_nbt_bytes(
        id: Option<&str>,
        pos: Option<(i32, i32, i32)>,
        extra: Option<(&str, &str)>,
        encoding: BlockEntityNbtEncoding,
    ) -> Vec<u8> {
        let mut c = NbtCompound::new();
        if let Some(id) = id {
            c.insert("id", NbtTag::String(id.to_owned()));
        }
        if let Some((x, y, z)) = pos {
            c.insert("x", NbtTag::Int(x));
            c.insert("y", NbtTag::Int(y));
            c.insert("z", NbtTag::Int(z));
        }
        if let Some((k, v)) = extra {
            c.insert(k, NbtTag::String(v.to_owned()));
        }
        let mut buf = BytesMut::new();
        match encoding {
            BlockEntityNbtEncoding::NamedFull => encode_named_compound("", &c, &mut buf).unwrap(),
            BlockEntityNbtEncoding::NetworkPayload => {
                encode_network_compound(&c, &mut buf).unwrap()
            }
        }
        buf.to_vec()
    }
    fn make_archive_bytes(
        block_palette: Vec<String>,
        biome_palette: Vec<String>,
        block_entities: Vec<InternedBlockEntity>,
        dense_edits: &[(usize, usize, usize)],
    ) -> Vec<u8> {
        let mut block_sections: Vec<ChunkBlockSectionInput> = (0..24)
            .map(|_| ChunkBlockSectionInput::Uniform(0))
            .collect();
        for &(sec_idx, cell_idx, pal_idx) in dense_edits {
            match &mut block_sections[sec_idx] {
                ChunkBlockSectionInput::Uniform(prev) => {
                    let mut arr = Box::new([*prev; 4096]);
                    arr[cell_idx] = pal_idx;
                    block_sections[sec_idx] = ChunkBlockSectionInput::Dense(arr);
                }
                ChunkBlockSectionInput::Dense(arr) => {
                    arr[cell_idx] = pal_idx;
                }
            }
        }
        let input = ArwArchiveInput {
            flags: ArwFlags::SHARDED_REGION | ArwFlags::HAS_SOURCE_FINGERPRINT,
            data_version: 5023,
            section_min_y: -4,
            section_count: 24,
            source_fingerprint: test_fingerprint(),
            chunks: vec![ArwChunkInput {
                cx: 0,
                cz: 0,
                block_palette,
                block_sections,
                biome_palette,
                biome_sections: (0..24)
                    .map(|_| ChunkBiomeSectionInput::Uniform(0))
                    .collect(),
                block_entities,
                light_payload: None,
                wire_payload: None,
            }],
            display_scene_bytes: None,
        };
        build_archive(&input, &ZlibCompressor::default()).unwrap().0
    }

    #[test]
    fn archive_wal_validator_block_states_and_biomes() {
        let coord = RegionCoord { rx: 0, rz: 0 };
        let v = make_validator(BlockEntityNbtEncoding::NamedFull);
        let canonical_stairs =
            "minecraft:oak_stairs[facing=north,half=bottom,shape=straight,waterlogged=false]";
        let valid = make_archive_bytes(
            vec!["minecraft:air".into(), canonical_stairs.into()],
            vec!["minecraft:plains".into()],
            vec![],
            &[(0, 0, 1)],
        );
        assert!(v.validate_base_bytes(coord, &valid).is_ok());

        let bad_block = make_archive_bytes(
            vec!["minecraft:air".into(), "minecraft:nonexistent_block".into()],
            vec!["minecraft:plains".into()],
            vec![],
            &[(0, 0, 1)],
        );
        assert!(matches!(
            v.validate_base_bytes(coord, &bad_block),
            Err(WalError::Invalid(_))
        ));

        let incomplete_props = make_archive_bytes(
            vec![
                "minecraft:air".into(),
                "minecraft:oak_stairs[facing=north]".into(),
            ],
            vec!["minecraft:plains".into()],
            vec![],
            &[(0, 0, 1)],
        );
        assert!(matches!(
            v.validate_base_bytes(coord, &incomplete_props),
            Err(WalError::Invalid(_))
        ));

        let bad_biome = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:unregistered_biome".into()],
            vec![],
            &[],
        );
        assert!(matches!(
            v.validate_base_bytes(coord, &bad_biome),
            Err(WalError::Invalid(_))
        ));

        let t = CrossTemp::new();
        let (mut w, _) =
            RegionWalWriter::create(&t.0, coord, &valid, v.clone(), Arc::new(TestDirSync)).unwrap();
        assert_eq!(
            w.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 1,
                y: 64,
                lz: 1,
                block_state: "minecraft:stone".into(),
            })
            .unwrap(),
            1
        );
        assert!(matches!(
            w.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 2,
                y: 64,
                lz: 2,
                block_state: "minecraft:not_a_block".into(),
            }),
            Err(WalError::Invalid(_))
        ));
        assert!(matches!(
            w.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 2,
                y: 64,
                lz: 2,
                block_state: "minecraft:oak_stairs".into(),
            }),
            Err(WalError::Invalid(_))
        ));
        assert!(matches!(
            w.append(WalOp::SetBlockBatch {
                cx: 0,
                cz: 0,
                palette: vec!["minecraft:stone".into()],
                edits: vec![(3, 64, 3, 0), (3, 64, 3, 0)],
            }),
            Err(WalError::Invalid(_))
        ));
    }

    #[test]
    fn archive_wal_validator_block_entity_nbt() {
        let coord = RegionCoord { rx: 0, rz: 0 };
        let v_named = make_validator(BlockEntityNbtEncoding::NamedFull);
        let good_chest = InternedBlockEntity {
            x: 4,
            y: 64,
            z: 5,
            id: "minecraft:chest".into(),
            nbt_payload: be_nbt_bytes(
                Some("minecraft:chest"),
                Some((4, 64, 5)),
                Some(("CustomName", "\"Vault\"")),
                BlockEntityNbtEncoding::NamedFull,
            ),
        };
        let base = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![good_chest.clone()],
            &[],
        );
        assert!(v_named.validate_base_bytes(coord, &base).is_ok());

        // Unregistered block entity type rejected.
        let bad_type = InternedBlockEntity {
            id: "minecraft:bogus_block_entity".into(),
            nbt_payload: be_nbt_bytes(
                Some("minecraft:bogus_block_entity"),
                Some((4, 64, 5)),
                None,
                BlockEntityNbtEncoding::NamedFull,
            ),
            ..good_chest.clone()
        };
        let bad_type_archive = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![bad_type],
            &[],
        );
        assert!(matches!(
            v_named.validate_base_bytes(coord, &bad_type_archive),
            Err(WalError::Invalid(_))
        ));

        // Mismatched NBT coordinates rejected.
        let wrong_coord = InternedBlockEntity {
            nbt_payload: be_nbt_bytes(
                Some("minecraft:chest"),
                Some((9, 64, 5)),
                None,
                BlockEntityNbtEncoding::NamedFull,
            ),
            ..good_chest.clone()
        };
        let wrong_coord_archive = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![wrong_coord],
            &[],
        );
        assert!(matches!(
            v_named.validate_base_bytes(coord, &wrong_coord_archive),
            Err(WalError::Invalid(_))
        ));

        // Trailing bytes / corrupt NBT rejected.
        let mut trailing_nbt = good_chest.nbt_payload.clone();
        trailing_nbt.push(0xFF);
        let trailing_be = InternedBlockEntity {
            nbt_payload: trailing_nbt,
            ..good_chest.clone()
        };
        let trailing_archive = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![trailing_be],
            &[],
        );
        assert!(matches!(
            v_named.validate_base_bytes(coord, &trailing_archive),
            Err(WalError::Invalid(_))
        ));

        // Valid WAL SetBlockEntity update succeeds; type change and corrupt NBT fail.
        let t = CrossTemp::new();
        let (mut w, _) =
            RegionWalWriter::create(&t.0, coord, &base, v_named.clone(), Arc::new(TestDirSync))
                .unwrap();
        assert_eq!(
            w.append(WalOp::SetBlockEntity {
                cx: 0,
                cz: 0,
                x: 4,
                y: 64,
                z: 5,
                id: "minecraft:chest".into(),
                nbt_bytes: be_nbt_bytes(
                    Some("minecraft:chest"),
                    Some((4, 64, 5)),
                    Some(("CustomName", "\"Updated\"")),
                    BlockEntityNbtEncoding::NamedFull,
                ),
            })
            .unwrap(),
            1
        );
        assert!(matches!(
            w.append(WalOp::SetBlockEntity {
                cx: 0,
                cz: 0,
                x: 4,
                y: 64,
                z: 5,
                id: "minecraft:barrel".into(),
                nbt_bytes: be_nbt_bytes(
                    Some("minecraft:barrel"),
                    Some((4, 64, 5)),
                    None,
                    BlockEntityNbtEncoding::NamedFull,
                ),
            }),
            Err(WalError::Invalid(_))
        ));
        assert!(matches!(
            w.append(WalOp::SetBlockEntity {
                cx: 0,
                cz: 0,
                x: 4,
                y: 64,
                z: 5,
                id: "minecraft:chest".into(),
                nbt_bytes: vec![0x01, 0x02, 0x03],
            }),
            Err(WalError::Invalid(_))
        ));

        // NetworkPayload encoding: payload without id/x/y/z accepted; wrong embedded x rejected.
        let v_net = make_validator(BlockEntityNbtEncoding::NetworkPayload);
        let net_ok = InternedBlockEntity {
            x: 4,
            y: 64,
            z: 5,
            id: "minecraft:chest".into(),
            nbt_payload: be_nbt_bytes(
                None,
                None,
                Some(("CustomName", "\"NetChest\"")),
                BlockEntityNbtEncoding::NetworkPayload,
            ),
        };
        let net_ok_archive = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![net_ok],
            &[],
        );
        assert!(v_net.validate_base_bytes(coord, &net_ok_archive).is_ok());

        let net_bad = InternedBlockEntity {
            x: 4,
            y: 64,
            z: 5,
            id: "minecraft:chest".into(),
            nbt_payload: be_nbt_bytes(
                None,
                Some((8, 64, 5)),
                None,
                BlockEntityNbtEncoding::NetworkPayload,
            ),
        };
        let net_bad_archive = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![net_bad],
            &[],
        );
        assert!(matches!(
            v_net.validate_base_bytes(coord, &net_bad_archive),
            Err(WalError::Invalid(_))
        ));
    }

    #[test]
    fn archive_wal_validator_compaction_semantic_match_and_mismatch() {
        let coord = RegionCoord { rx: 0, rz: 0 };
        let v = make_validator(BlockEntityNbtEncoding::NamedFull);
        let base = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![],
            &[],
        );
        let t = CrossTemp::new();
        let (mut w, _) =
            RegionWalWriter::create(&t.0, coord, &base, v.clone(), Arc::new(TestDirSync)).unwrap();
        assert_eq!(
            w.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 1,
                y: 64,
                lz: 1,
                block_state: "minecraft:stone".into(),
            })
            .unwrap(),
            1
        );
        assert_eq!(
            w.append(WalOp::SetBlock {
                cx: 0,
                cz: 0,
                lx: 2,
                y: 64,
                lz: 2,
                block_state: "minecraft:dirt".into(),
            })
            .unwrap(),
            2
        );
        let plan = w.begin_compaction().unwrap();
        let exact_compacted = v
            .build_compaction(coord, w.active_base_path(), &plan)
            .unwrap();
        assert!(
            v.validate_compaction(coord, w.active_base_path(), &plan, &exact_compacted)
                .is_ok()
        );

        // Syntactically valid archive with one wrong block at (2, 64, 2): sand instead of dirt.
        let sec_idx = ((64i32.div_euclid(16)) + 4) as usize;
        let cell_1 = crate::section_block_index(1, 0, 1);
        let cell_2 = crate::section_block_index(2, 0, 2);
        let mismatched = make_archive_bytes(
            vec![
                "minecraft:air".into(),
                "minecraft:stone".into(),
                "minecraft:sand".into(),
            ],
            vec!["minecraft:plains".into()],
            vec![],
            &[(sec_idx, cell_1, 1), (sec_idx, cell_2, 2)],
        );
        assert!(matches!(
            v.validate_compaction(coord, w.active_base_path(), &plan, &mismatched),
            Err(WalError::Corrupt(_))
        ));
        assert!(matches!(
            w.commit_compaction(&region_arw_path(&t.0, coord), &mismatched, 2),
            Err(WalError::Corrupt(_))
        ));
        assert_eq!(w.generation(), 0);

        let committed = w
            .commit_compaction(&region_arw_path(&t.0, coord), &exact_compacted, 2)
            .unwrap();
        assert_eq!(
            (
                committed.generation,
                committed.compacted_through_seq,
                committed.last_seq
            ),
            (1, 2, 2)
        );
    }

    #[test]
    fn flush_verified_digest_rejects_physical_tampering() {
        let coord = RegionCoord { rx: 0, rz: 0 };
        let v = make_validator(BlockEntityNbtEncoding::NamedFull);
        let base = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![],
            &[],
        );

        // Clean flush produces deterministic verified digest.
        let t0 = CrossTemp::new();
        let (mut w0, _) =
            RegionWalWriter::create(&t0.0, coord, &base, v.clone(), Arc::new(TestDirSync)).unwrap();
        w0.append(WalOp::SetBlock {
            cx: 0,
            cz: 0,
            lx: 0,
            y: 64,
            lz: 0,
            block_state: "minecraft:stone".into(),
        })
        .unwrap();
        let cut_a = w0.flush_verified_digest().unwrap();
        let cut_b = w0.flush_verified_digest().unwrap();
        assert_eq!(cut_a.region(), coord);
        assert_eq!(cut_a.generation(), 0);
        assert_eq!(cut_a.durable_seq(), 1);
        assert_eq!(cut_a.sha256(), cut_b.sha256());
        assert_ne!(cut_a.sha256(), [0; 32]);

        // Case A: tamper active base file byte in place (same length).
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(w0.active_base_path())
                .unwrap();
            let last_off = f.metadata().unwrap().len() - 1;
            let byte = read_exact_at(&mut f, last_off, 1).unwrap()[0] ^ 0x01;
            f.seek(SeekFrom::Start(last_off)).unwrap();
            f.write_all(&[byte]).unwrap();
            f.sync_all().unwrap();
        }
        assert!(matches!(
            w0.flush_verified_digest(),
            Err(WalError::Corrupt(_))
        ));
        assert!(w0.is_poisoned());

        // Case B: tamper acknowledged WAL record byte in place.
        let t1 = CrossTemp::new();
        let (mut w1, _) =
            RegionWalWriter::create(&t1.0, coord, &base, v.clone(), Arc::new(TestDirSync)).unwrap();
        w1.append(WalOp::SetBlock {
            cx: 0,
            cz: 0,
            lx: 0,
            y: 64,
            lz: 0,
            block_state: "minecraft:stone".into(),
        })
        .unwrap();
        {
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(w1.active_wal_path())
                .unwrap();
            let off = w1.wal_end - 1;
            let byte = read_exact_at(&mut f, off, 1).unwrap()[0] ^ 0x01;
            f.seek(SeekFrom::Start(off)).unwrap();
            f.write_all(&[byte]).unwrap();
            f.sync_all().unwrap();
        }
        assert!(matches!(
            w1.flush_verified_digest(),
            Err(WalError::Corrupt(_))
        ));
        assert!(w1.is_poisoned());

        // Case C: tamper ACK sidecar byte in place.
        let t2 = CrossTemp::new();
        let (mut w2, _) =
            RegionWalWriter::create(&t2.0, coord, &base, v.clone(), Arc::new(TestDirSync)).unwrap();
        w2.append(WalOp::SetBlock {
            cx: 0,
            cz: 0,
            lx: 0,
            y: 64,
            lz: 0,
            block_state: "minecraft:stone".into(),
        })
        .unwrap();
        {
            let ack_path = w2.active_wal_path().with_extension("wal.ack");
            let mut f = OpenOptions::new()
                .read(true)
                .write(true)
                .open(ack_path)
                .unwrap();
            let off = w2.ack_end - 1;
            let byte = read_exact_at(&mut f, off, 1).unwrap()[0] ^ 0x01;
            f.seek(SeekFrom::Start(off)).unwrap();
            f.write_all(&[byte]).unwrap();
            f.sync_all().unwrap();
        }
        assert!(matches!(
            w2.flush_verified_digest(),
            Err(WalError::Corrupt(_))
        ));
        assert!(w2.is_poisoned());

        // Case D: tamper generation manifest on disk.
        let t3 = CrossTemp::new();
        let (mut w3, _) =
            RegionWalWriter::create(&t3.0, coord, &base, v, Arc::new(TestDirSync)).unwrap();
        w3.append(WalOp::SetBlock {
            cx: 0,
            cz: 0,
            lx: 0,
            y: 64,
            lz: 0,
            block_state: "minecraft:stone".into(),
        })
        .unwrap();
        {
            let mp = manifest_path(&t3.0, coord, 0);
            let mut bytes = fs::read(&mp).unwrap();
            bytes[0] ^= 0x01;
            fs::write(&mp, bytes).unwrap();
        }
        assert!(matches!(
            w3.flush_verified_digest(),
            Err(WalError::Corrupt(_))
        ));
        assert!(w3.is_poisoned());
    }

    #[cfg(not(unix))]
    #[test]
    fn std_directory_sync_windows_fails_closed_before_mutation() {
        let t = CrossTemp::new();
        let coord = RegionCoord { rx: 0, rz: 0 };
        let v = make_validator(BlockEntityNbtEncoding::NamedFull);
        let base = make_archive_bytes(
            vec!["minecraft:air".into()],
            vec!["minecraft:plains".into()],
            vec![],
            &[],
        );
        assert!(matches!(
            RegionWalWriter::create(&t.0, coord, &base, v, Arc::new(StdDirectorySync)),
            Err(WalError::DurabilityUnavailable(_))
        ));
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 0);
    }
}
