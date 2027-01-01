# Startup area radius-1 legacy fixture

Produced by the unmodified pre-field Arrow-MC commit
`78cbe37e2705c71860225538b0161a41ac64c82f` (tree
`5f816334d08039160f6eb617b643887cff26a2f9`), using pinned
Rust 1.101.0 and the official generated registry data.

Command in a private detached old checkout, with a private target and the
pinned official-data environment:

```sh
cargo run --locked -p arrow-engine --example startup_area_legacy_fixture_gen -- "$OUT/world"
```

The temporary, untracked public-runner wrapper is deliberately excluded
from this patch (source SHA-256
`8013c80a1670ced6104052fb7ab871872cd2afbe69312000e2f8e6bb235d02d5`).
It booted and cleanly stopped the old ArrowEngine; submitted actual old
PersistHandle SaveCoupled tx1 (generation1) to set dirt at (1,-64,1) and
a chest at (1,65,1) containing exactly seven stone in slot0; required
CoupledSaved with the actual chunk key and generation; then successfully
reopened the old world, checked the data and cleanly stopped it again.
This is an old public persistence-owner fixture, not a gameplay TCP capture.
The command exited 0 and emitted ARROW_OLD_STARTUP_AREA_FIXTURE_OK
(log SHA-256 `a2bf7b3550b7c618fc202a1482b90d3f40bc36b8f89bc8dab211bcf448a40455`).

All 25 regular world files, 20508 bytes, retained unchanged.
The old producer also leaves the empty `world/arw_v2_staging/` directory;
Git does not encode empty directories, and normal boot recreates it.
The gate copies the fixture into a temporary world and never opens the
checked-in files directly.

Per-file SHA-256, bytes, and path relative to this README:

```text
dd8a6e114e0c1a82d2f61030dd497216ec8e17a72d8ada716fec1f7d92c6344c  307  world/arw_v2.mode
dd8a6e114e0c1a82d2f61030dd497216ec8e17a72d8ada716fec1f7d92c6344c  307  world/arw_v2.ready
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  0  world/coupled.wal
59ccdaff0aeaa6cea2ba2fc86d7ca1cf45359c37aae3b26f94504f9f928c5afd  42  world/world_incarnation.json
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  0  world/world_incarnation.lock
c87d419dcaac5e442a97a788cb6e2702dceced9191f84f4049060250da496ffe  4118  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.-1.arw
1cd862c9b9d29b4988c94e58f230a6e413ade21088b7b421951bdcb1afac2793  935  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.-1.arw.g00000000000000000000.manifest
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  0  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.-1.arw.lock
024f05e4f508778c5e6f4d139843d61534056d3a08459f710b7c8c3aba1a431f  56  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.-1.arw.wal
00f1aa4e7ad0376b94c5e0f68a6d397aed0cc1a8927b8e9e9421b6f94de59a71  24  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.-1.arw.wal.ack
0b5abd1d0181f605cec48e015c0787f44ea06f55ac2bf9f305d31a036928883c  3800  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.0.arw
74e2227b5dd5631e1e891c534481bd2a5d955f0b598f3ca6feff82868d8703a6  926  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.0.arw.g00000000000000000000.manifest
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  0  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.0.arw.lock
d8b60f3683dc0a29b03d47eb498f5175da56113fca571b10d43e72b6fcbd3381  56  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.0.arw.wal
21ec0f9e1b70799faed393a12b1e67afe059ccd494396238854775dd1dac6f40  24  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.-1.0.arw.wal.ack
1883d886889e7c954ba99516bfdb5f4a3aa7662a9647644a7959d5f62802a72a  3717  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.-1.arw
dd308462590abe58f052d9144360d454fed7918024debed373a98d1242195022  935  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.-1.arw.g00000000000000000000.manifest
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  0  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.-1.arw.lock
c4ab68b153fa9ac6e85ae2ea0e00b9642604688108f5cd4e90eb82738cb5decc  56  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.-1.arw.wal
7099114d0ddfcb0d5bcbf9e3932a1d6f2d61f80e3d88a5b17eacae8bfd0b86ed  24  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.-1.arw.wal.ack
f24c44b3ff2fc61d9d2978a799dab4d3aa4a4fd75a03216409a086a93982d5df  3824  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.0.arw
e600421f1a5ec7f911220196db15b69e20ae4ec48040773028018168025f9c97  942  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.0.arw.g00000000000000000000.manifest
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  0  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.0.arw.lock
aa51545d98e5c8a1739de449716d5faeb9c5bbc0f2988871114a60af34a5a9a9  339  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.0.arw.wal
9e8815b8601107b9cbcb7c8d6b7c2d357fad00005c18681ed2441196a451c756  76  world/worlds/6d696e6563726166743a6f766572776f726c64/region_wal/r.0.0.arw.wal.ack
```
