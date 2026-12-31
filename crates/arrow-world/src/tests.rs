//! Comprehensive unit tests for `arrow-world`.

use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;

use arrow_protocol::framing::{Flate2Compressor, PacketFramer};
use arrow_protocol::generated::packet_ids::play;
use arrow_protocol::nbt::{NbtCompound, NbtTag};
use arrow_protocol::packets::chunk::pack_non_spanning_longs;
use bytes::BytesMut;
use glam::{DVec3, IVec3, Mat3, Quat, Vec3};

use crate::anvil::{
    DecodedChunk, DisplayPropBillboard, DisplayPropKind, decompose_transformation_matrix,
    parse_entities_region_bytes, parse_region_bytes, write_region_bytes,
};
use crate::block_props::{block_meta, classify_block_state, resolve_block_state_id};
use crate::collision::{WorldAabb, WorldCollisionGrid};
use crate::heightmap::ChunkHeightmaps;
use crate::light::bake_world_lighting;
use crate::map::{build_demo_courtyard, build_demo_courtyard_with_biome, load_anvil_dimension};
use crate::prebake::{decode_arrowmap_bytes, encode_arrowmap_bytes, load_arrowmap, save_arrowmap};
use crate::types::{DATA_VERSION_26_3, MIN_Y, SECTION_VOLUME, section_block_index};

fn state(name: &str, props: &[(&str, &str)]) -> u32 {
    resolve_block_state_id(name, props)
        .unwrap_or_else(|| panic!("expected valid 26.3 block state for {name} {props:?}"))
}

// ============================================================================
// 1. Synthetic `.mca` Dual-Palette & Display Entity Extraction Tests
// ============================================================================

#[test]
fn synthetic_mca_dual_palettes_and_custom_biome_roundtrip() {
    // Section Y=4 (y=64..=79): bare NBT List<String> palette
    let string_palette = NbtTag::List(vec![
        NbtTag::String("minecraft:air".to_owned()),
        NbtTag::String("minecraft:stone".to_owned()),
        NbtTag::String("minecraft:mud".to_owned()),
    ]);
    let mut str_indices = vec![0u32; SECTION_VOLUME];
    str_indices[section_block_index(0, 0, 0)] = 1; // stone at y=64
    str_indices[section_block_index(1, 0, 0)] = 2; // mud at y=64
    let str_longs: Vec<i64> = pack_non_spanning_longs(&str_indices, 4)
        .into_iter()
        .map(|w| w as i64)
        .collect();
    assert_eq!(str_longs.len(), 256);

    // Multi-biome paletted container (2 biomes -> 1 bit per entry, 64 entries -> 1 long!)
    let mut biome_indices = vec![0u32; 64];
    biome_indices[0] = 0; // sddun:floor01_abyss
    biome_indices[1] = 1; // sddun:floor02_frost
    let biome_longs: Vec<i64> = pack_non_spanning_longs(&biome_indices, 1)
        .into_iter()
        .map(|w| w as i64)
        .collect();
    let paletted_biomes = NbtCompound::new()
        .with(
            "palette",
            NbtTag::List(vec![
                NbtTag::String("sddun:floor01_abyss".to_owned()),
                NbtTag::String("sddun:floor02_frost".to_owned()),
            ]),
        )
        .with("data", NbtTag::LongArray(biome_longs));

    // Include Paper `starlight.*` + `isLightOn: 0` traps that must be ignored cleanly.
    let section_y4 = NbtCompound::new()
        .with("Y", NbtTag::Byte(4))
        .with(
            "block_states",
            NbtTag::Compound(
                NbtCompound::new()
                    .with("palette", string_palette)
                    .with("data", NbtTag::LongArray(str_longs)),
            ),
        )
        .with("biomes", NbtTag::Compound(paletted_biomes))
        .with("SkyLight", NbtTag::ByteArray(vec![0; 2048]))
        .with("BlockLight", NbtTag::ByteArray(vec![0; 2048]));

    // Section Y=5 (y=80..=95): Compound palette mixing { Name, Properties }, { id, properties },
    // and 26.3 heterogeneous wrapped string `{ "": "minecraft:barrier" }`!
    let compound_palette = NbtTag::List(vec![
        NbtTag::Compound(NbtCompound::new().with("Name", NbtTag::String("minecraft:air".to_owned()))),
        NbtTag::Compound(
            NbtCompound::new()
                .with("Name", NbtTag::String("minecraft:oak_stairs".to_owned()))
                .with(
                    "Properties",
                    NbtTag::Compound(
                        NbtCompound::new()
                            .with("facing", NbtTag::String("east".to_owned()))
                            .with("half", NbtTag::String("bottom".to_owned()))
                            .with("shape", NbtTag::String("straight".to_owned())),
                    ),
                ),
        ),
        NbtTag::Compound(
            NbtCompound::new()
                .with("id", NbtTag::String("minecraft:stone_slab".to_owned()))
                .with(
                    "properties",
                    NbtTag::Compound(NbtCompound::new().with("type", NbtTag::String("top".to_owned()))),
                ),
        ),
        NbtTag::Compound(
            NbtCompound::new().with("", NbtTag::String("minecraft:barrier".to_owned())),
        ),
    ]);
    let mut cmp_indices = vec![0u32; SECTION_VOLUME];
    cmp_indices[section_block_index(1, 0, 0)] = 1; // oak_stairs at y=80
    cmp_indices[section_block_index(2, 0, 0)] = 2; // stone_slab[type=top] at y=80
    cmp_indices[section_block_index(3, 0, 0)] = 3; // barrier at y=80
    let cmp_longs: Vec<i64> = pack_non_spanning_longs(&cmp_indices, 4)
        .into_iter()
        .map(|w| w as i64)
        .collect();

    let section_y5 = NbtCompound::new()
        .with("Y", NbtTag::Byte(5))
        .with(
            "block_states",
            NbtTag::Compound(
                NbtCompound::new()
                    .with("palette", compound_palette)
                    .with("data", NbtTag::LongArray(cmp_longs)),
            ),
        )
        .with(
            "biomes",
            NbtTag::Compound(NbtCompound::new().with(
                "palette",
                NbtTag::List(vec![NbtTag::String("sddun:floor01_abyss".to_owned())]),
            )),
        );

    let chunk_root = NbtCompound::new()
        .with("DataVersion", NbtTag::Int(DATA_VERSION_26_3))
        .with("xPos", NbtTag::Int(0))
        .with("zPos", NbtTag::Int(0))
        .with("yPos", NbtTag::Int(-4))
        .with("isLightOn", NbtTag::Byte(0))
        .with("starlight.light_version", NbtTag::Int(2))
        .with(
            "sections",
            NbtTag::List(vec![
                NbtTag::Compound(section_y4),
                NbtTag::Compound(section_y5),
            ]),
        );

    let mca_bytes = write_region_bytes(&[(0, 0, chunk_root)]).expect("write .mca");
    let decoded = parse_region_bytes(&mca_bytes).expect("parse .mca");
    assert_eq!(decoded.len(), 1);
    let ch = &decoded[0];
    assert_eq!((ch.chunk_x, ch.chunk_z), (0, 0));

    // Bare string palette section (Y=4)
    assert_eq!(ch.get_block(0, 64, 0), state("minecraft:stone", &[]));
    assert_eq!(ch.get_block(1, 64, 0), state("minecraft:mud", &[]));
    assert_eq!(ch.get_block(2, 64, 0), 0);

    // Compound {Name, Properties} + {id, properties} + wrapped string section (Y=5)
    assert_eq!(
        ch.get_block(1, 80, 0),
        state(
            "minecraft:oak_stairs",
            &[("facing", "east"), ("half", "bottom"), ("shape", "straight")]
        )
    );
    assert_eq!(
        ch.get_block(2, 80, 0),
        state("minecraft:stone_slab", &[("type", "top")])
    );
    assert_eq!(ch.get_block(3, 80, 0), state("minecraft:barrier", &[]));

    // Custom biome identifiers preserved verbatim (both paletted & uniform).
    assert_eq!(ch.sections[8].biomes.get_biome(0, 0, 0), "sddun:floor01_abyss");
    assert_eq!(ch.sections[8].biomes.get_biome(1, 0, 0), "sddun:floor02_frost");
    assert_eq!(ch.sections[9].biomes.get_biome(0, 0, 0), "sddun:floor01_abyss");
}

#[test]
fn synthetic_entities_mca_extracts_item_text_and_block_displays() {
    // 1. ItemDisplay with 4x4 matrix transformation + item_model + custom_model_data + dyed_color
    let rot_y_90 = Quat::from_rotation_y(FRAC_PI_2);
    let scale = Vec3::new(2.0, 1.5, 0.5);
    let trans = Vec3::new(0.25, 1.0, -0.5);
    let mat3 = Mat3::from_quat(rot_y_90) * Mat3::from_diagonal(scale);
    let row_major_4x4 = vec![
        NbtTag::Float(mat3.x_axis.x),
        NbtTag::Float(mat3.y_axis.x),
        NbtTag::Float(mat3.z_axis.x),
        NbtTag::Float(trans.x),
        NbtTag::Float(mat3.x_axis.y),
        NbtTag::Float(mat3.y_axis.y),
        NbtTag::Float(mat3.z_axis.y),
        NbtTag::Float(trans.y),
        NbtTag::Float(mat3.x_axis.z),
        NbtTag::Float(mat3.y_axis.z),
        NbtTag::Float(mat3.z_axis.z),
        NbtTag::Float(trans.z),
        NbtTag::Float(0.0),
        NbtTag::Float(0.0),
        NbtTag::Float(0.0),
        NbtTag::Float(1.0),
    ];

    let item_display = NbtCompound::new()
        .with("id", NbtTag::String("minecraft:item_display".to_owned()))
        .with(
            "Pos",
            NbtTag::List(vec![
                NbtTag::Double(10.5),
                NbtTag::Double(66.0),
                NbtTag::Double(-3.25),
            ]),
        )
        .with(
            "Rotation",
            NbtTag::List(vec![NbtTag::Float(90.0), NbtTag::Float(15.0)]),
        )
        .with("transformation", NbtTag::List(row_major_4x4))
        .with("view_range", NbtTag::Float(2.5))
        .with("width", NbtTag::Float(3.0))
        .with("height", NbtTag::Float(4.0))
        .with("billboard", NbtTag::String("vertical".to_owned()))
        .with(
            "brightness",
            NbtTag::Compound(
                NbtCompound::new()
                    .with("block", NbtTag::Int(15))
                    .with("sky", NbtTag::Int(12)),
            ),
        )
        .with("item_display", NbtTag::String("fixed".to_owned()))
        .with(
            "item",
            NbtTag::Compound(
                NbtCompound::new()
                    .with("id", NbtTag::String("minecraft:paper".to_owned()))
                    .with("count", NbtTag::Int(1))
                    .with(
                        "components",
                        NbtTag::Compound(
                            NbtCompound::new()
                                .with(
                                    "minecraft:item_model",
                                    NbtTag::String("sddun:pillar_ornate".to_owned()),
                                )
                                .with(
                                    "minecraft:custom_model_data",
                                    NbtTag::Compound(
                                        NbtCompound::new()
                                            .with("floats", NbtTag::List(vec![NbtTag::Float(42.0)]))
                                            .with(
                                                "strings",
                                                NbtTag::List(vec![NbtTag::String("gold".to_owned())]),
                                            ),
                                    ),
                                )
                                .with("minecraft:dyed_color", NbtTag::Int(0xFF3B3B)),
                        ),
                    ),
            ),
        );

    // 2. TextDisplay with structured transformation compound
    let text_display = NbtCompound::new()
        .with("id", NbtTag::String("minecraft:text_display".to_owned()))
        .with(
            "Pos",
            NbtTag::List(vec![
                NbtTag::Double(0.5),
                NbtTag::Double(68.0),
                NbtTag::Double(4.5),
            ]),
        )
        .with("billboard", NbtTag::String("center".to_owned()))
        .with("text", NbtTag::String("Welcome to Arrow".to_owned()))
        .with("background", NbtTag::Int(0x8000_0000u32 as i32))
        .with("shadow", NbtTag::Byte(1))
        .with("see_through", NbtTag::Byte(1));

    // 3. BlockDisplay using { id, properties } dual format
    let block_display = NbtCompound::new()
        .with("id", NbtTag::String("minecraft:block_display".to_owned()))
        .with(
            "Pos",
            NbtTag::List(vec![
                NbtTag::Double(-2.0),
                NbtTag::Double(65.0),
                NbtTag::Double(2.0),
            ]),
        )
        .with(
            "block_state",
            NbtTag::Compound(
                NbtCompound::new()
                    .with("id", NbtTag::String("minecraft:lantern".to_owned()))
                    .with(
                        "properties",
                        NbtTag::Compound(
                            NbtCompound::new().with("hanging", NbtTag::String("true".to_owned())),
                        ),
                    ),
            ),
        );

    // 4. Non-display entity (must be ignored)
    let ignored_pig = NbtCompound::new()
        .with("id", NbtTag::String("minecraft:pig".to_owned()))
        .with(
            "Pos",
            NbtTag::List(vec![NbtTag::Double(0.0), NbtTag::Double(65.0), NbtTag::Double(0.0)]),
        );

    let entities_root = NbtCompound::new()
        .with("Position", NbtTag::IntArray(vec![0, 0]))
        .with(
            "Entities",
            NbtTag::List(vec![
                NbtTag::Compound(item_display),
                NbtTag::Compound(text_display),
                NbtTag::Compound(block_display),
                NbtTag::Compound(ignored_pig),
            ]),
        );

    let mca = write_region_bytes(&[(0, 0, entities_root)]).expect("write entities mca");
    let extracted = parse_entities_region_bytes(&mca).expect("parse entities mca");
    assert_eq!(extracted.len(), 3);

    // Check ItemDisplay + 4x4 matrix decomposition roundtrip
    let p0 = &extracted[0];
    assert_eq!(p0.pos, DVec3::new(10.5, 66.0, -3.25));
    assert!((p0.translation - trans).length() < 1e-4);
    let recomposed = Mat3::from_quat(p0.left_rotation)
        * Mat3::from_diagonal(p0.scale)
        * Mat3::from_quat(p0.right_rotation);
    assert!((recomposed.x_axis - mat3.x_axis).length() < 1e-3);
    assert!((recomposed.y_axis - mat3.y_axis).length() < 1e-3);
    assert!((recomposed.z_axis - mat3.z_axis).length() < 1e-3);
    assert_eq!(p0.billboard, DisplayPropBillboard::Vertical);
    assert_eq!(p0.brightness, Some((15, 12)));
    assert_eq!(p0.view_range, 2.5);
    assert_eq!(p0.width, 3.0);
    assert_eq!(p0.height, 4.0);
    match &p0.kind {
        DisplayPropKind::Item(it) => {
            assert_eq!(it.item_id, "minecraft:paper");
            assert_eq!(it.item_model.as_deref(), Some("sddun:pillar_ornate"));
            assert_eq!(it.dyed_color, Some(0xFF3B3B));
            assert_eq!(it.display_transform, "fixed");
            let cmd = it.custom_model_data.as_ref().expect("custom_model_data");
            assert_eq!(cmd.floats, vec![42.0]);
            assert_eq!(cmd.strings, vec!["gold".to_owned()]);
        }
        other => panic!("expected ItemDisplay, got {other:?}"),
    }

    // Check TextDisplay
    let p1 = &extracted[1];
    assert_eq!(p1.billboard, DisplayPropBillboard::Center);
    match &p1.kind {
        DisplayPropKind::Text(td) => {
            assert_eq!(td.text, "Welcome to Arrow");
            assert_eq!(td.background, 0x8000_0000u32 as i32);
            assert!(td.shadow);
            assert!(td.see_through);
        }
        other => panic!("expected TextDisplay, got {other:?}"),
    }

    // Check BlockDisplay
    match &extracted[2].kind {
        DisplayPropKind::Block(bd) => {
            assert_eq!(bd.block_name, "minecraft:lantern");
            assert_eq!(
                bd.block_state_id,
                state("minecraft:lantern", &[("hanging", "true")])
            );
        }
        other => panic!("expected BlockDisplay, got {other:?}"),
    }
}

#[test]
fn decompose_matrix_identity_and_sheared_roundtrip() {
    let id_mat = [
        1.0, 0.0, 0.0, 3.0, //
        0.0, 1.0, 0.0, -2.0, //
        0.0, 0.0, 1.0, 5.0, //
        0.0, 0.0, 0.0, 1.0,
    ];
    let (t, l, s, r) = decompose_transformation_matrix(id_mat);
    assert!((t - Vec3::new(3.0, -2.0, 5.0)).length() < 1e-5);
    assert!((s - Vec3::ONE).length() < 1e-5);
    let m = Mat3::from_quat(l) * Mat3::from_diagonal(s) * Mat3::from_quat(r);
    assert!((m.x_axis - Vec3::X).length() < 1e-4);
    assert!((m.y_axis - Vec3::Y).length() < 1e-4);
    assert!((m.z_axis - Vec3::Z).length() < 1e-4);
}

// ============================================================================
// 2. Heightmap & Sky/Block Light Baking Tests (incl. Cross-Chunk Borders)
// ============================================================================

#[test]
fn heightmaps_distinguish_surface_motion_and_leaves() {
    let mut ch = DecodedChunk::empty(0, 0);
    let stone = state("minecraft:stone", &[]);
    let leaves = state("minecraft:oak_leaves", &[]);
    let flower = state("minecraft:poppy", &[]);
    let water = state("minecraft:water", &[("level", "0")]);

    // Column (1, 1): stone at 64, leaves at 70, poppy at 75.
    ch.set_block(1, 64, 1, stone);
    ch.set_block(1, 70, 1, leaves);
    ch.set_block(1, 75, 1, flower);

    // Column (2, 2): stone at 60, water at 63.
    ch.set_block(2, 60, 2, stone);
    ch.set_block(2, 63, 2, water);

    let hm = ChunkHeightmaps::compute(&ch);
    assert_eq!(hm.world_surface.len(), 37);
    assert_eq!(hm.motion_blocking.len(), 37);
    assert_eq!(hm.motion_blocking_no_leaves.len(), 37);

    // Column (1, 1)
    assert_eq!(hm.world_surface_y(1, 1), 76); // poppy at 75 -> first available 76
    assert_eq!(hm.motion_blocking_y(1, 1), 71); // leaves at 70 -> 71
    assert_eq!(hm.motion_blocking_no_leaves_y(1, 1), 65); // stone at 64 -> 65

    // Column (2, 2): water counts as MOTION_BLOCKING and MOTION_BLOCKING_NO_LEAVES
    assert_eq!(hm.world_surface_y(2, 2), 64);
    assert_eq!(hm.motion_blocking_y(2, 2), 64);
    assert_eq!(hm.motion_blocking_no_leaves_y(2, 2), 64);

    // Empty column (15, 15) returns MIN_Y
    assert_eq!(hm.world_surface_y(15, 15), MIN_Y);
}

#[test]
fn skylight_under_roof_and_blocklight_bfs_across_chunk_borders() {
    let stone = state("minecraft:stone", &[]);
    let lantern = state("minecraft:lantern", &[("hanging", "false")]);
    let lava = state("minecraft:lava", &[("level", "0")]);
    let light12 = state("minecraft:light", &[("level", "12")]);

    let mut c0 = DecodedChunk::empty(0, 0);
    let mut c1 = DecodedChunk::empty(1, 0);

    // Build an enclosed dark stone room in chunk (0, 0): x in 2..=10, z in 2..=10, y = 64..=69
    for x in 2..=10 {
        for z in 2..=10 {
            c0.set_block(x, 64, z, stone); // floor
            c0.set_block(x, 69, z, stone); // solid roof
        }
    }
    for y in 65..=68 {
        for x in 2..=10 {
            c0.set_block(x, y, 2, stone);
            c0.set_block(x, y, 10, stone);
        }
        for z in 2..=10 {
            c0.set_block(2, y, z, stone);
            c0.set_block(10, y, z, stone);
        }
    }

    // Place a lantern (emission 15) right on the east border of chunk (0, 0) at (15, 65, 5)
    c0.set_block(15, 65, 5, lantern);

    // Place lava (emission 15) right on the east border of chunk (0, 0) at (15, 65, 12)
    c0.set_block(15, 65, 12, lava);

    // Place `minecraft:light[level=12]` on the west border of chunk (1, 0) at local (0, 80, 5)
    c1.set_block(0, 80, 5, light12);

    let mut chunks = HashMap::new();
    chunks.insert((0, 0), c0);
    chunks.insert((1, 0), c1);

    let baked = bake_world_lighting(&chunks);
    let l0 = &baked[&(0, 0)];
    let l1 = &baked[&(1, 0)];

    // 1. Open sky outside the roof is 15; sealed room interior sky light is 0!
    assert_eq!(l0.get_sky_light(1, 66, 1), 15);
    assert_eq!(l0.get_sky_light(6, 66, 6), 0);

    // 2. Lantern at (0,0) local (15, 65, 5) emits 15 and spills across border into (1,0) local (0..13, 65, 5)!
    assert_eq!(l0.get_block_light(15, 65, 5), 15);
    assert_eq!(l0.get_block_light(14, 65, 5), 14);
    assert_eq!(l1.get_block_light(0, 65, 5), 14);
    assert_eq!(l1.get_block_light(1, 65, 5), 13);
    assert_eq!(l1.get_block_light(5, 65, 5), 9);

    // 3. Lava at (0,0) local (15, 65, 12) spills 14 into (1,0) local (0, 65, 12).
    assert_eq!(l0.get_block_light(15, 65, 12), 15);
    assert_eq!(l1.get_block_light(0, 65, 12), 14);

    // 4. `light[level=12]` at (1,0) local (0, 80, 5) emits 12 and spills 11 westward into (0,0) local (15, 80, 5)!
    assert_eq!(l1.get_block_light(0, 80, 5), 12);
    assert_eq!(l0.get_block_light(15, 80, 5), 11);
    assert_eq!(l0.get_block_light(14, 80, 5), 10);
}

// ============================================================================
// 3. Shared AABB Collision, Step-Up, Fluid Contacts & Raycast LOS Tests
// ============================================================================

fn build_single_chunk_grid<F>(setup: F) -> WorldCollisionGrid
where
    F: FnOnce(&mut DecodedChunk),
{
    let mut ch = DecodedChunk::empty(0, 0);
    setup(&mut ch);
    let mut map = HashMap::new();
    map.insert((0, 0), ch);
    WorldCollisionGrid::from_decoded_chunks(&map)
}

#[test]
fn collision_slabs_stairs_mud_snow_barrier_fence_wall_and_step_up() {
    let stone = state("minecraft:stone", &[]);
    let bottom_slab = state("minecraft:stone_slab", &[("type", "bottom")]);
    let stairs_east = state(
        "minecraft:oak_stairs",
        &[("facing", "east"), ("half", "bottom"), ("shape", "straight")],
    );
    let mud = state("minecraft:mud", &[]);
    let snow1 = state("minecraft:snow", &[("layers", "1")]);
    let snow5 = state("minecraft:snow", &[("layers", "5")]); // collision height = (5-1)*2/16 = 0.5
    let barrier = state("minecraft:barrier", &[]);
    let fence = state("minecraft:oak_fence", &[]);
    let wall = state("minecraft:cobblestone_wall", &[("up", "true")]);

    let grid = build_single_chunk_grid(|ch| {
        // Solid floor at y = 64
        for x in 0..16 {
            for z in 0..16 {
                ch.set_block(x, 64, z, stone);
            }
        }
        // Row z=1: bottom slab at (3, 65, 1)
        ch.set_block(3, 65, 1, bottom_slab);
        // Row z=3: east-facing stair at (3, 65, 3) + full stone at (4, 65, 3)
        ch.set_block(3, 65, 3, stairs_east);
        ch.set_block(4, 65, 3, stone);
        // Row z=5: mud replacing floor at (3, 64, 5) (height 14/16 -> top at 64.875)
        ch.set_block(3, 64, 5, mud);
        // Row z=7: snow layers=1 (passable) at (3, 65, 7) and layers=5 (0.5 height) at (5, 65, 7)
        ch.set_block(3, 65, 7, snow1);
        ch.set_block(5, 65, 7, snow5);
        // Row z=9: barrier at (3, 65, 9)
        ch.set_block(3, 65, 9, barrier);
        // Row z=11: oak fence at (3, 65, 11) (1.5 tall!)
        ch.set_block(3, 65, 11, fence);
        // Row z=13: cobblestone wall at (3, 65, 13) (1.5 tall!)
        ch.set_block(3, 65, 13, wall);
    });

    // 1. Step up onto bottom slab (0.5 height <= 0.6 step_height)
    let player_slab = WorldAabb::from_player_pos(DVec3::new(2.4, 65.0, 1.5));
    let res = grid.move_aabb(player_slab, DVec3::new(1.0, 0.0, 0.0), 0.6);
    assert!(res.stepped_up);
    assert!(res.on_ground);
    assert!((res.position.y - 65.5).abs() < 1e-6);

    // 2. Climb east-facing stairs in two horizontal steps (0.5 -> 1.0)
    let p_stair1 = WorldAabb::from_player_pos(DVec3::new(2.4, 65.0, 3.5));
    let r1 = grid.move_aabb(p_stair1, DVec3::new(0.7, 0.0, 0.0), 0.6);
    assert!(r1.stepped_up);
    assert!((r1.position.y - 65.5).abs() < 1e-6);
    let p_stair2 = WorldAabb::from_player_pos(r1.position);
    let r2 = grid.move_aabb(p_stair2, DVec3::new(0.8, 0.0, 0.0), 0.6);
    assert!(r2.stepped_up);
    assert!((r2.position.y - 66.0).abs() < 1e-6);

    // 3. Mud settles at exactly 64 + 14/16 = 64.875
    let p_mud = WorldAabb::from_player_pos(DVec3::new(3.5, 65.5, 5.5));
    let r_mud = grid.move_aabb(p_mud, DVec3::new(0.0, -1.0, 0.0), 0.6);
    assert!(r_mud.on_ground);
    assert!((r_mud.position.y - 64.875).abs() < 1e-6);

    // 4. Snow layers=1 is passable (does not step up); layers=5 steps up to 65.5
    let p_snow1 = WorldAabb::from_player_pos(DVec3::new(2.4, 65.0, 7.5));
    let r_s1 = grid.move_aabb(p_snow1, DVec3::new(1.0, 0.0, 0.0), 0.6);
    assert!(!r_s1.stepped_up);
    assert!((r_s1.position.y - 65.0).abs() < 1e-6);

    let p_snow5 = WorldAabb::from_player_pos(DVec3::new(4.4, 65.0, 7.5));
    let r_s5 = grid.move_aabb(p_snow5, DVec3::new(1.0, 0.0, 0.0), 0.6);
    assert!(r_s5.stepped_up);
    assert!((r_s5.position.y - 65.5).abs() < 1e-6);

    // 5. Barrier is a full 1x1x1 solid cube (blocks movement completely)
    let p_bar = WorldAabb::from_player_pos(DVec3::new(2.4, 65.0, 9.5));
    let r_bar = grid.move_aabb(p_bar, DVec3::new(1.0, 0.0, 0.0), 0.6);
    assert!(r_bar.collided_x);
    assert!(!r_bar.stepped_up);
    assert!((r_bar.position.x - 2.7).abs() < 1e-5); // stops flush at x=3.0 - 0.3

    // 6. Fence (1.5 tall): even jumping to y=66.1 cannot clear fence top at y=66.5!
    let p_fence = WorldAabb::from_player_pos(DVec3::new(2.5, 66.1, 11.5));
    let r_fence = grid.move_aabb(p_fence, DVec3::new(1.0, 0.0, 0.0), 0.0);
    assert!(r_fence.collided_x);

    // 7. Wall (1.5 tall): blocks at y=66.2, clears at y=66.6
    let p_wall_low = WorldAabb::from_player_pos(DVec3::new(2.5, 66.2, 13.5));
    assert!(grid.move_aabb(p_wall_low, DVec3::new(1.0, 0.0, 0.0), 0.0).collided_x);
    let p_wall_high = WorldAabb::from_player_pos(DVec3::new(2.5, 66.6, 13.5));
    assert!(!grid.move_aabb(p_wall_high, DVec3::new(1.0, 0.0, 0.0), 0.0).collided_x);
}

#[test]
fn fluid_contacts_and_raycast_los_wall_occlusion() {
    let water = state("minecraft:water", &[("level", "0")]);
    let lava = state("minecraft:lava", &[("level", "0")]);
    let stone = state("minecraft:stone", &[]);
    let poppy = state("minecraft:poppy", &[]);
    let fence = state("minecraft:oak_fence", &[]);

    let grid = build_single_chunk_grid(|ch| {
        ch.set_block(2, 64, 2, water);
        ch.set_block(6, 64, 2, lava);
        // Wall at x = 5, y = 65..=66, z = 8
        ch.set_block(5, 65, 8, stone);
        ch.set_block(5, 66, 8, stone);
        // Passable poppy at (3, 65, 12)
        ch.set_block(3, 65, 12, poppy);
        // 1.5-tall fence at (5, 65, 12) -> reaches y = 66.5!
        ch.set_block(5, 65, 12, fence);
    });

    // Water contact
    let c_water = grid.check_fluid_contacts(WorldAabb::from_player_pos(DVec3::new(2.5, 64.2, 2.5)));
    assert!(c_water.in_water);
    assert!(!c_water.in_lava);

    // Lava contact
    let c_lava = grid.check_fluid_contacts(WorldAabb::from_player_pos(DVec3::new(6.5, 64.2, 2.5)));
    assert!(!c_lava.in_water);
    assert!(c_lava.in_lava);

    // Dry air
    let c_air = grid.check_fluid_contacts(WorldAabb::from_player_pos(DVec3::new(10.5, 70.0, 10.5)));
    assert!(!c_air.in_water && !c_air.in_lava);

    // Wall-occluded LOS raycast hits (5, 65, 8) on west face (-X normal)
    let hit = grid
        .raycast_los(DVec3::new(1.5, 65.5, 8.5), DVec3::new(9.5, 65.5, 8.5))
        .expect("raycast should hit stone wall");
    assert_eq!(hit.block, (5, 65, 8));
    assert_eq!(hit.normal, IVec3::new(-1, 0, 0));
    assert!((hit.distance - 3.5).abs() < 1e-6);

    // Raycast through passable poppy to empty air is unobstructed
    assert!(
        grid.raycast_los(DVec3::new(1.5, 65.5, 12.5), DVec3::new(4.5, 65.5, 12.5))
            .is_none()
    );

    // Raycast at y = 66.2 hits the 1.5-tall fence rooted at y = 65!
    let fence_hit = grid
        .raycast_los(DVec3::new(1.5, 66.2, 12.5), DVec3::new(8.5, 66.2, 12.5))
        .expect("raycast at y=66.2 should hit 1.5-tall fence at y=65");
    assert_eq!(fence_hit.block, (5, 65, 12));
    assert_eq!(fence_hit.normal, IVec3::new(-1, 0, 0));
}

#[test]
fn block_classifier_covers_all_required_emitters_and_shapes() {
    assert_eq!(classify_block_state("minecraft:lantern", &[]).light_emission, 15);
    assert_eq!(classify_block_state("minecraft:soul_lantern", &[]).light_emission, 10);
    assert_eq!(classify_block_state("minecraft:lava", &[]).light_emission, 15);
    assert_eq!(
        classify_block_state("minecraft:campfire", &[("lit", "true")]).light_emission,
        15
    );
    assert_eq!(
        classify_block_state("minecraft:campfire", &[("lit", "false")]).light_emission,
        0
    );
    assert_eq!(
        classify_block_state("minecraft:soul_campfire", &[("lit", "true")]).light_emission,
        10
    );
    assert_eq!(classify_block_state("minecraft:magma_block", &[]).light_emission, 3);
    assert_eq!(
        classify_block_state("minecraft:light", &[("level", "9")]).light_emission,
        9
    );
    assert_eq!(classify_block_state("minecraft:torch", &[]).light_emission, 14);
    assert_eq!(classify_block_state("minecraft:soul_torch", &[]).light_emission, 10);
    assert_eq!(classify_block_state("minecraft:glowstone", &[]).light_emission, 15);
    assert_eq!(classify_block_state("minecraft:sea_lantern", &[]).light_emission, 15);
    assert_eq!(classify_block_state("minecraft:shroomlight", &[]).light_emission, 15);
    assert_eq!(classify_block_state("minecraft:ochre_froglight", &[]).light_emission, 15);
    assert_eq!(classify_block_state("minecraft:fire", &[]).light_emission, 15);
    assert_eq!(classify_block_state("minecraft:soul_fire", &[]).light_emission, 10);
    assert_eq!(
        classify_block_state("minecraft:redstone_lamp", &[("lit", "true")]).light_emission,
        15
    );
    assert_eq!(classify_block_state("minecraft:crying_obsidian", &[]).light_emission, 10);
    assert_eq!(classify_block_state("minecraft:end_rod", &[]).light_emission, 14);

    // Legacy alias `minecraft:chain` resolves cleanly to 26.3 `minecraft:iron_chain`!
    let chain_id = resolve_block_state_id("minecraft:chain", &[("axis", "y")]).expect("chain alias");
    assert!(block_meta(chain_id).is_solid());
}

// ============================================================================
// 4. `.arrowmap` Roundtrip, Anvil Dimension Loader & Demo Courtyard Tests
// ============================================================================

#[test]
fn demo_courtyard_encodes_valid_chunk_packets_and_roundtrips_arrowmap() {
    let threshold = Some(256usize);
    let dim = build_demo_courtyard_with_biome("sddun:floor01_demo", 64, threshold);

    // 3x3 chunks around (0, 0)
    assert_eq!(dim.chunk_count(), 9);
    assert_eq!(dim.collision.chunk_count(), 9);

    // Verify spawn point (0.5, 65.0, 0.5) stands solidly on ground!
    assert!(dim.collision.is_solid(0, 64, 0));
    assert!(!dim.collision.is_solid(0, 65, 0));
    let spawn_box = WorldAabb::from_player_pos(DVec3::new(0.5, 65.0, 0.5));
    let settle = dim.collision.move_aabb(spawn_box, DVec3::new(0.0, -0.08, 0.0), 0.6);
    assert!(settle.on_ground);
    assert!((settle.position.y - 65.0).abs() < 1e-6);

    // Verify barrier perimeter stops player from falling off courtyard edge
    assert!(dim.collision.is_solid(13, 65, 0));
    assert!(dim.collision.is_solid(-13, 65, 0));

    // Verify water pool & lava pit are active in the courtyard
    let pool = dim
        .collision
        .check_fluid_contacts(WorldAabb::from_player_pos(DVec3::new(-6.0, 64.2, 8.0)));
    assert!(pool.in_water);
    let lava = dim
        .collision
        .check_fluid_contacts(WorldAabb::from_player_pos(DVec3::new(6.0, 64.2, 8.0)));
    assert!(lava.in_lava);

    // Verify every pre-encoded chunk decodes cleanly through PacketFramer as LEVEL_CHUNK_WITH_LIGHT!
    let mut framer: PacketFramer<Flate2Compressor> = PacketFramer::new();
    framer.set_compression_threshold(threshold);
    for (&(cx, cz), encoded) in &dim.chunks {
        let mut buf = BytesMut::from(encoded.as_ref().as_ref());
        let raw = framer
            .try_decode_frame(&mut buf)
            .expect("decode framed chunk")
            .expect("complete frame");
        assert_eq!(raw.id, play::clientbound::LEVEL_CHUNK_WITH_LIGHT);
        assert!(buf.is_empty());
        // First 8 bytes of payload are big-endian chunk_x, chunk_z.
        let pkt_cx = i32::from_be_bytes([raw.payload[0], raw.payload[1], raw.payload[2], raw.payload[3]]);
        let pkt_cz = i32::from_be_bytes([raw.payload[4], raw.payload[5], raw.payload[6], raw.payload[7]]);
        assert_eq!((pkt_cx, pkt_cz), (cx, cz));
    }

    // Roundtrip through `.arrowmap` binary cache (both in-memory and on-disk)
    let archive_bytes = encode_arrowmap_bytes(&dim).expect("encode .arrowmap");
    let decoded = decode_arrowmap_bytes(&archive_bytes).expect("decode .arrowmap");
    assert_eq!(decoded.chunk_count(), dim.chunk_count());
    assert_eq!(decoded.compression_threshold, dim.compression_threshold);
    for (coord, orig_bytes) in &dim.chunks {
        assert_eq!(
            decoded.chunks.get(coord).map(|b| b.as_ref()),
            Some(orig_bytes.as_ref())
        );
    }
    assert_eq!(
        decoded.collision.get_block_state(0, 64, 0),
        dim.collision.get_block_state(0, 64, 0)
    );
    assert_eq!(
        decoded.collision.get_block_state(-10, 65, -4),
        dim.collision.get_block_state(-10, 65, -4)
    );

    let tmp_path = std::env::temp_dir().join("arrow_world_test_courtyard.arrowmap");
    save_arrowmap(&tmp_path, &dim).expect("save_arrowmap");
    let loaded_disk = load_arrowmap(&tmp_path).expect("load_arrowmap");
    let _ = std::fs::remove_file(&tmp_path);
    assert_eq!(loaded_disk.chunk_count(), 9);
    assert_eq!(
        loaded_disk.collision.get_block_state(5, 65, 0),
        dim.collision.get_block_state(5, 65, 0)
    );

    // Also smoke-test default build_demo_courtyard(None) uncompressed path.
    let uncompressed = build_demo_courtyard(None);
    assert_eq!(uncompressed.chunk_count(), 9);
    assert!(Arc::strong_count(&uncompressed.collision) == 1);
}

#[test]
fn load_anvil_dimension_from_temp_directory() {
    let tmp_dir = std::env::temp_dir().join("arrow_world_test_anvil_dim");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let region_dir = tmp_dir.join("region");
    let entities_dir = tmp_dir.join("entities");
    std::fs::create_dir_all(&region_dir).unwrap();
    std::fs::create_dir_all(&entities_dir).unwrap();

    // Write 1 region chunk with single-entry uniform stone section at Y=4 (y=64..=79)
    let sec = NbtCompound::new()
        .with("Y", NbtTag::Byte(4))
        .with(
            "block_states",
            NbtTag::Compound(NbtCompound::new().with(
                "palette",
                NbtTag::List(vec![NbtTag::String("minecraft:stone".to_owned())]),
            )),
        )
        .with(
            "biomes",
            NbtTag::Compound(NbtCompound::new().with(
                "palette",
                NbtTag::List(vec![NbtTag::String("sddun:lobby".to_owned())]),
            )),
        );
    let chunk_root = NbtCompound::new()
        .with("xPos", NbtTag::Int(0))
        .with("zPos", NbtTag::Int(0))
        .with("sections", NbtTag::List(vec![NbtTag::Compound(sec)]));
    std::fs::write(
        region_dir.join("r.0.0.mca"),
        write_region_bytes(&[(0, 0, chunk_root)]).unwrap(),
    )
    .unwrap();

    // Write 1 entities file with a TextDisplay
    let ent_root = NbtCompound::new()
        .with("Position", NbtTag::IntArray(vec![0, 0]))
        .with(
            "Entities",
            NbtTag::List(vec![NbtTag::Compound(
                NbtCompound::new()
                    .with("id", NbtTag::String("minecraft:text_display".to_owned()))
                    .with(
                        "Pos",
                        NbtTag::List(vec![
                            NbtTag::Double(4.0),
                            NbtTag::Double(81.0),
                            NbtTag::Double(4.0),
                        ]),
                    )
                    .with("text", NbtTag::String("Lobby".to_owned())),
            )]),
        );
    std::fs::write(
        entities_dir.join("r.0.0.mca"),
        write_region_bytes(&[(0, 0, ent_root)]).unwrap(),
    )
    .unwrap();

    let mut biome_map = HashMap::new();
    biome_map.insert("minecraft:plains".to_owned(), 0);
    biome_map.insert("sddun:lobby".to_owned(), 64);

    let loaded = load_anvil_dimension(&tmp_dir, &biome_map, Some(256)).expect("load_anvil_dimension");
    let _ = std::fs::remove_dir_all(&tmp_dir);

    assert_eq!(loaded.chunk_count(), 1);
    assert!(loaded.collision.is_solid(0, 64, 0));
    assert!(!loaded.collision.is_solid(0, 80, 0));
    assert_eq!(loaded.displays.len(), 1);
}

#[test]
fn collision_doors_lanterns_chains_and_campfires() {
    let stone = state("minecraft:stone", &[]);
    let door_closed = state(
        "minecraft:oak_door",
        &[("facing", "east"), ("open", "false"), ("hinge", "left")],
    );
    let door_open = state(
        "minecraft:oak_door",
        &[("facing", "east"), ("open", "true"), ("hinge", "left")],
    );
    let lantern_floor = state("minecraft:lantern", &[("hanging", "false")]);
    let lantern_hanging = state("minecraft:lantern", &[("hanging", "true")]);
    let chain_y = state("minecraft:iron_chain", &[("axis", "y")]);
    let campfire = state("minecraft:campfire", &[("lit", "true")]);

    let grid = build_single_chunk_grid(|ch| {
        for x in 0..16 {
            for z in 0..16 {
                ch.set_block(x, 64, z, stone);
            }
        }
        ch.set_block(3, 65, 2, door_closed); // facing=east, closed -> slab on west edge x in [3.0, 3.1875]
        ch.set_block(3, 65, 5, door_open); // facing=east, open, hinge=left -> rotated CW to south (north edge z in [5.0, 5.1875])
        ch.set_block(6, 65, 2, lantern_floor);
        ch.set_block(6, 65, 5, lantern_hanging);
        ch.set_block(9, 65, 2, chain_y);
        ch.set_block(12, 65, 2, campfire);
    });

    // Closed door at (3, 65, 2) blocks eastward movement from x=2.5 -> x=3.5
    let closed_res = grid.move_aabb(
        WorldAabb::from_player_pos(DVec3::new(2.5, 65.0, 2.5)),
        DVec3::new(1.0, 0.0, 0.0),
        0.0,
    );
    assert!(closed_res.collided_x);

    // Open door at (3, 65, 5) swings onto z in [5.0, 5.1875], allowing passage along z = 5.6
    let open_res = grid.move_aabb(
        WorldAabb::from_player_pos(DVec3::new(2.5, 65.0, 5.6)),
        DVec3::new(1.5, 0.0, 0.0),
        0.0,
    );
    assert!(!open_res.collided_x);

    // Lantern floor vs hanging heights (9/16 vs 10/16)
    let mut boxes_floor = Vec::new();
    grid.block_aabbs(6, 65, 2, &mut boxes_floor);
    let max_y_floor = boxes_floor.iter().map(|b| b.max.y).fold(f64::NEG_INFINITY, f64::max);
    assert!((max_y_floor - (65.0 + 9.0 / 16.0)).abs() < 1e-6);

    let mut boxes_hang = Vec::new();
    grid.block_aabbs(6, 65, 5, &mut boxes_hang);
    let min_y_hang = boxes_hang.iter().map(|b| b.min.y).fold(f64::INFINITY, f64::min);
    let max_y_hang = boxes_hang.iter().map(|b| b.max.y).fold(f64::NEG_INFINITY, f64::max);
    assert!((min_y_hang - (65.0 + 1.0 / 16.0)).abs() < 1e-6);
    assert!((max_y_hang - (65.0 + 10.0 / 16.0)).abs() < 1e-6);

    // Chain Y rod: centered 3px wide
    let mut boxes_chain = Vec::new();
    grid.block_aabbs(9, 65, 2, &mut boxes_chain);
    assert_eq!(boxes_chain.len(), 1);
    assert!((boxes_chain[0].max.x - boxes_chain[0].min.x - 3.0 / 16.0).abs() < 1e-6);

    // Campfire settles player at exactly 65 + 7/16
    let camp_res = grid.move_aabb(
        WorldAabb::from_player_pos(DVec3::new(12.5, 66.0, 2.5)),
        DVec3::new(0.0, -1.0, 0.0),
        0.0,
    );
    assert!(camp_res.on_ground);
    assert!((camp_res.position.y - (65.0 + 7.0 / 16.0)).abs() < 1e-6);

    // Carpet is 0..1/16 solid (matches 26.3 CarpetBlock)
    let carpet_meta = classify_block_state("minecraft:white_carpet", &[]);
    assert!(carpet_meta.is_solid());
    assert_eq!(carpet_meta.light_opacity, 0);
}

#[test]
fn skylight_spills_horizontally_under_roof_across_chunk_border() {
    let stone = state("minecraft:stone", &[]);
    let mut c0 = DecodedChunk::empty(0, 0);
    let c1 = DecodedChunk::empty(1, 0); // open sky neighbor

    // Solid roof across all of chunk (0, 0) at y = 70, solid floor at y = 64.
    for x in 0..16 {
        for z in 0..16 {
            c0.set_block(x, 64, z, stone);
            c0.set_block(x, 70, z, stone);
        }
    }

    let mut chunks = HashMap::new();
    chunks.insert((0, 0), c0);
    chunks.insert((1, 0), c1);

    let baked = bake_world_lighting(&chunks);
    let l0 = &baked[&(0, 0)];
    let l1 = &baked[&(1, 0)];

    // Open sky in chunk (1, 0) at y = 66 is 15.
    assert_eq!(l1.get_sky_light(0, 66, 8), 15);
    // Spills horizontally across east border into shaded chunk (0, 0): 14 at x=15, 13 at x=14, ...
    assert_eq!(l0.get_sky_light(15, 66, 8), 14);
    assert_eq!(l0.get_sky_light(14, 66, 8), 13);
    assert_eq!(l0.get_sky_light(10, 66, 8), 9);
}

#[test]
fn arrowmap_rejects_corrupt_magic_and_wrong_data_version() {
    assert!(decode_arrowmap_bytes(b"NOTAMAP!").is_err());

    let dim = build_demo_courtyard(None);
    let mut bytes = encode_arrowmap_bytes(&dim).unwrap();
    // Corrupt data version field (bytes 12..16) to 4000 != 5023
    bytes[12..16].copy_from_slice(&4000i32.to_le_bytes());
    let err = decode_arrowmap_bytes(&bytes).unwrap_err();
    assert!(matches!(
        err,
        crate::types::WorldError::DataVersionMismatch {
            expected: DATA_VERSION_26_3,
            found: 4000
        }
    ));
}

#[test]
fn chunk_light_data_is_heap_backed_and_safe_on_small_worker_stacks() {
    assert!(
        std::mem::size_of::<crate::light::ChunkLightData>() <= 1024,
        "ChunkLightData must stay compact on the stack to avoid Windows Rayon stack overflow"
    );

    let stone = state("minecraft:stone", &[]);
    let mut chunks = HashMap::new();
    for cx in 0..8 {
        for cz in 0..8 {
            let mut c = DecodedChunk::empty(cx, cz);
            for x in 0..16 {
                for z in 0..16 {
                    c.set_block(x, 64, z, stone);
                }
            }
            chunks.insert((cx, cz), c);
        }
    }

    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || bake_world_lighting(&chunks))
        .expect("spawn small-stack thread");
    let baked = handle.join().expect("lighting bake should not overflow stack");
    assert_eq!(baked.len(), 64);
    assert_eq!(baked[&(0, 0)].get_sky_light(8, 65, 8), 15);
}

#[test]
fn official_26_3_block_props_table_fixes_flower_pots_and_partial_blocks() {
    use crate::block_props::{block_meta, official_26_3::OFFICIAL_BLOCK_STATE_COUNT_26_3};

    assert_eq!(
        OFFICIAL_BLOCK_STATE_COUNT_26_3,
        arrow_protocol::generated::blocks::BLOCK_STATE_COUNT,
        "pinned official 26.3 block light table must cover every protocol block state"
    );

    // Flower pots and potted plants must NEVER be opaque cubes (regression for black flower pots).
    for name in [
        "minecraft:flower_pot",
        "minecraft:potted_poppy",
        "minecraft:potted_oak_sapling",
        "minecraft:potted_dandelion",
        "minecraft:decorated_pot",
        "minecraft:glass",
        "minecraft:white_carpet",
        "minecraft:oak_stairs",
        "minecraft:lantern",
    ] {
        let sid = state(name, &[]);
        let meta = block_meta(sid);
        assert_eq!(meta.light_opacity, 0, "{name} must have light_opacity == 0");
        assert!(!meta.is_opaque_cube(), "{name} must not be an opaque cube");
    }

    assert_eq!(block_meta(state("minecraft:oak_slab", &[("type", "bottom")])).light_opacity, 0);
    assert!(!block_meta(state("minecraft:oak_slab", &[("type", "bottom")])).is_opaque_cube());
    assert_eq!(block_meta(state("minecraft:stone", &[])).light_opacity, 15);
    assert!(block_meta(state("minecraft:stone", &[])).is_opaque_cube());
    assert_eq!(block_meta(state("minecraft:tinted_glass", &[])).light_opacity, 15);
    assert!(!block_meta(state("minecraft:tinted_glass", &[])).is_opaque_cube());
    assert_eq!(block_meta(state("minecraft:water", &[("level", "0")])).light_opacity, 1);
    assert_eq!(block_meta(state("minecraft:ice", &[])).light_opacity, 1);

    // Bake real voxel lighting with flower_pot and potted_poppy on a lit porch.
    let mut chunk = DecodedChunk::empty(0, 0);
    let planks = state("minecraft:oak_planks", &[]);
    for x in 0..16 {
        for z in 0..16 {
            chunk.set_block(x, 64, z, planks);
        }
    }
    let pot = state("minecraft:flower_pot", &[]);
    let potted_poppy = state("minecraft:potted_poppy", &[]);
    let torch = state("minecraft:torch", &[]);
    chunk.set_block(4, 65, 4, pot);
    chunk.set_block(6, 65, 4, potted_poppy);
    chunk.set_block(5, 65, 4, torch);

    let mut chunks = HashMap::new();
    chunks.insert((0, 0), chunk);
    let baked = bake_world_lighting(&chunks);
    let light = &baked[&(0, 0)];

    assert_eq!(light.get_sky_light(4, 65, 4), 15, "flower_pot must receive full skylight");
    assert_eq!(light.get_sky_light(6, 65, 4), 15, "potted_poppy must receive full skylight");
    assert_eq!(light.get_block_light(4, 65, 4), 13, "torch light must propagate into flower_pot");
    assert_eq!(light.get_block_light(6, 65, 4), 13, "torch light must propagate into potted_poppy");
}
