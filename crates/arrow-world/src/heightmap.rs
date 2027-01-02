//! Minecraft 26.3 heightmap predicates and column computation directly from decoded
//! chunk sections. OCEAN_FLOOR is LIVE_WORLD, not part of the three CLIENT maps.
//!
//! Matches `net.minecraft.world.level.levelgen.Heightmap` bit-packing:
//! - `bits_per_entry = ceil(log2(WORLD_HEIGHT + 1)) = 9` (for 384 blocks, `-64..=319`)
//! - 256 columns indexed by `z * 16 + x`
//! - Non-spanning `u64` words: `7` values per `u64`, `ceil(256 / 7) = 37` longs
//! - Stored value = `(highest_matching_y + 1) - MIN_Y`, or `0` if the column has none.

use crate::anvil::DecodedChunk;
use crate::block_props::block_meta;
use crate::types::{CHUNK_WIDTH, MIN_Y, SECTION_COUNT, WORLD_HEIGHT, section_block_index};

/// Number of bits per heightmap column entry for 384-block world height (`ceil(log2(385)) = 9`).
pub const HEIGHTMAP_BITS_PER_ENTRY: usize = 9;

/// Number of 9-bit entries stored in each 64-bit word (`64 / 9 = 7`).
pub const HEIGHTMAP_VALUES_PER_LONG: usize = 64 / HEIGHTMAP_BITS_PER_ENTRY;

/// Number of 64-bit words required for 256 columns (`ceil(256 / 7) = 37`).
pub const HEIGHTMAP_LONGS_LEN: usize =
    (CHUNK_WIDTH * CHUNK_WIDTH).div_ceil(HEIGHTMAP_VALUES_PER_LONG);

/// Minecraft 26.3 `Heightmap$Types` network enum IDs sent to clients.
pub mod heightmap_type_id {
    pub const WORLD_SURFACE: i32 = 1;
    pub const OCEAN_FLOOR: i32 = 3; // LIVE_WORLD, not sent to client
    pub const MOTION_BLOCKING: i32 = 4;
    pub const MOTION_BLOCKING_NO_LEAVES: i32 = 5;
}

/// The four live heightmap predicates. Heightmap.Types 26.3 uses
/// NOT_AIR, BLOCKS_MOTION_IN_HEIGHTMAP, and the two tag OR fluid predicates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HeightmapKind {
    WorldSurface,
    OceanFloor,
    MotionBlocking,
    MotionBlockingNoLeaves,
}
impl HeightmapKind {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "WORLD_SURFACE" => Some(Self::WorldSurface),
            "WORLD_SURFACE_WG" => Some(Self::WorldSurface),
            "OCEAN_FLOOR" => Some(Self::OceanFloor),
            "OCEAN_FLOOR_WG" => Some(Self::OceanFloor),
            "MOTION_BLOCKING" => Some(Self::MotionBlocking),
            "MOTION_BLOCKING_NO_LEAVES" => Some(Self::MotionBlockingNoLeaves),
            _ => None,
        }
    }
    pub(crate) fn matches_state(self, id: u32) -> Option<bool> {
        let p = crate::block_props::official_block_physics_26_3(id)?;
        Some(match self {
            Self::WorldSurface => p.is_world_surface(),
            Self::OceanFloor => p.is_ocean_floor(),
            Self::MotionBlocking => p.is_motion_blocking(),
            Self::MotionBlockingNoLeaves => p.is_motion_blocking_no_leaves(),
        })
    }
}

/// `WORLD_SURFACE_WG` and `OCEAN_FLOOR_WG` of one chunk.
///
/// Vanilla updates these two while it builds terrain and never again: blocks
/// placed by features, in this chunk or by a neighbour, do not change them.
/// Capture them after carving, before any decoration touches the chunk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorldgenHeights {
    world_surface: [i16; 256],
    ocean_floor: [i16; 256],
}
impl WorldgenHeights {
    /// `None` if the chunk holds an unknown block state.
    #[must_use]
    pub fn capture(chunk: &DecodedChunk) -> Option<Self> {
        Some(Self {
            world_surface: first_free(chunk, HeightmapKind::WorldSurface)?,
            ocean_floor: first_free(chunk, HeightmapKind::OceanFloor)?,
        })
    }
    /// First free Y above the chunk-local column, `MIN_Y` if it has no match.
    #[must_use]
    pub fn world_surface(&self, x: usize, z: usize) -> i32 {
        i32::from(self.world_surface[(z << 4) | x])
    }
    #[must_use]
    pub fn ocean_floor(&self, x: usize, z: usize) -> i32 {
        i32::from(self.ocean_floor[(z << 4) | x])
    }
}
fn first_free(chunk: &DecodedChunk, kind: HeightmapKind) -> Option<[i16; 256]> {
    let mut out = [MIN_Y as i16; 256];
    let mut open: Vec<usize> = (0..256).collect();
    for s in (0..SECTION_COUNT).rev() {
        let section = &chunk.sections[s];
        if section.is_all_air() {
            continue;
        }
        for y in (0..16).rev() {
            let mut rest = Vec::with_capacity(open.len());
            for column in open {
                if kind.matches_state(section.get_block_by_index((y << 8) | column))? {
                    out[column] = (MIN_Y + (s * 16 + y) as i32 + 1) as i16;
                } else {
                    rest.push(column);
                }
            }
            if rest.is_empty() {
                return Some(out);
            }
            open = rest;
        }
    }
    Some(out)
}

/// First-available Y offsets from MIN_Y for all four types. OCEAN_FLOOR
/// remains a local non-client result; the existing wire/archive layout is
/// deliberately unchanged.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColumnHeightmaps {
    pub world_surface: u16,
    pub ocean_floor: u16,
    pub motion_blocking: u16,
    pub motion_blocking_no_leaves: u16,
}

fn highest_non_air_section(chunk: &DecodedChunk) -> Option<usize> {
    (0..SECTION_COUNT)
        .rev()
        .find(|&i| !chunk.sections[i].is_all_air())
}

fn scan_column(chunk: &DecodedChunk, x: usize, z: usize, top: Option<usize>) -> ColumnHeightmaps {
    let mut out = ColumnHeightmaps::default();
    let Some(top) = top else {
        return out;
    };
    for sec_idx in (0..=top).rev() {
        let sec = &chunk.sections[sec_idx];
        if sec.is_all_air() {
            continue;
        }
        for ly in (0..16).rev() {
            let id = sec.get_block_by_index(section_block_index(x, ly, z));
            if id == 0 {
                continue;
            }
            // block_meta uses the pinned official per-state physics table.
            // Retain existing conservative unknown-state semantics for this
            // infallible legacy client-map API.
            let meta = block_meta(id);
            if meta.is_air() {
                continue;
            }
            let h = (sec_idx * 16 + ly + 1) as u16;
            debug_assert!(usize::from(h) <= WORLD_HEIGHT);
            if out.world_surface == 0 {
                out.world_surface = h;
            }
            if out.ocean_floor == 0 && meta.blocks_motion() {
                out.ocean_floor = h;
            }
            if out.motion_blocking == 0 && (meta.blocks_motion() || meta.has_fluid()) {
                out.motion_blocking = h;
            }
            if out.motion_blocking_no_leaves == 0 && meta.is_motion_blocking_no_leaves() {
                out.motion_blocking_no_leaves = h;
            }
            if out.world_surface != 0
                && out.ocean_floor != 0
                && out.motion_blocking != 0
                && out.motion_blocking_no_leaves != 0
            {
                return out;
            }
        }
    }
    out
}

fn set_packed_column(longs: &mut [u64], x: usize, z: usize, value: u16) {
    let idx = z * CHUNK_WIDTH + x;
    let word = idx / HEIGHTMAP_VALUES_PER_LONG;
    let shift = (idx % HEIGHTMAP_VALUES_PER_LONG) * HEIGHTMAP_BITS_PER_ENTRY;
    let mask = ((1u64 << HEIGHTMAP_BITS_PER_ENTRY) - 1) << shift;
    longs[word] = (longs[word] & !mask) | (u64::from(value) << shift);
}

/// Pre-computed 26.3 client heightmaps for a single chunk column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkHeightmaps {
    /// Highest non-air block `(y + 1 - MIN_Y)` per column.
    pub world_surface: Vec<u64>,
    /// Highest motion-blocking or fluid block `(y + 1 - MIN_Y)` per column.
    pub motion_blocking: Vec<u64>,
    /// Highest non-leaf motion-blocking or fluid block `(y + 1 - MIN_Y)` per column.
    pub motion_blocking_no_leaves: Vec<u64>,
}

impl ChunkHeightmaps {
    /// Computes all three client heightmaps directly from `chunk`'s 24 decoded block sections.
    #[must_use]
    pub fn compute(chunk: &DecodedChunk) -> Self {
        let mut ws_vals = [0u16; 256];
        let mut mb_vals = [0u16; 256];
        let mut mbnl_vals = [0u16; 256];

        let top = highest_non_air_section(chunk);
        for z in 0..CHUNK_WIDTH {
            for x in 0..CHUNK_WIDTH {
                let col_idx = z * CHUNK_WIDTH + x;
                let column = scan_column(chunk, x, z, top);
                ws_vals[col_idx] = column.world_surface;
                mb_vals[col_idx] = column.motion_blocking;
                mbnl_vals[col_idx] = column.motion_blocking_no_leaves;
            }
        }

        Self {
            world_surface: pack_heightmap_9bit(&ws_vals),
            motion_blocking: pack_heightmap_9bit(&mb_vals),
            motion_blocking_no_leaves: pack_heightmap_9bit(&mbnl_vals),
        }
    }

    /// Recompute just one changed column from the actual updated chunk.
    /// Return all four heights, replacing only the three client-map entries.
    /// Invalid coordinates or malformed map storage do not mutate anything.
    pub fn recompute_column(
        &mut self,
        chunk: &DecodedChunk,
        x: usize,
        z: usize,
    ) -> Option<ColumnHeightmaps> {
        if x >= CHUNK_WIDTH
            || z >= CHUNK_WIDTH
            || self.world_surface.len() != HEIGHTMAP_LONGS_LEN
            || self.motion_blocking.len() != HEIGHTMAP_LONGS_LEN
            || self.motion_blocking_no_leaves.len() != HEIGHTMAP_LONGS_LEN
        {
            return None;
        }
        let column = scan_column(chunk, x, z, highest_non_air_section(chunk));
        set_packed_column(&mut self.world_surface, x, z, column.world_surface);
        set_packed_column(&mut self.motion_blocking, x, z, column.motion_blocking);
        set_packed_column(
            &mut self.motion_blocking_no_leaves,
            x,
            z,
            column.motion_blocking_no_leaves,
        );
        Some(column)
    }

    /// Reads the stored world Y (`first_available_y`, i.e. `highest_block_y + 1`) for column `(x, z)`.
    /// Returns `MIN_Y` when the column has no matching block.
    #[must_use]
    pub fn world_surface_y(&self, x: usize, z: usize) -> i32 {
        MIN_Y + i32::from(unpack_heightmap_9bit(&self.world_surface, x, z))
    }

    /// Reads `MOTION_BLOCKING` first-available world Y for column `(x, z)`.
    #[must_use]
    pub fn motion_blocking_y(&self, x: usize, z: usize) -> i32 {
        MIN_Y + i32::from(unpack_heightmap_9bit(&self.motion_blocking, x, z))
    }

    /// Reads `MOTION_BLOCKING_NO_LEAVES` first-available world Y for column `(x, z)`.
    #[must_use]
    pub fn motion_blocking_no_leaves_y(&self, x: usize, z: usize) -> i32 {
        MIN_Y + i32::from(unpack_heightmap_9bit(&self.motion_blocking_no_leaves, x, z))
    }

    /// Returns heightmaps as signed `i64` slices compatible with NBT or wire codecs.
    #[must_use]
    pub fn as_i64_entries(&self) -> [(i32, Vec<i64>); 3] {
        [
            (
                heightmap_type_id::WORLD_SURFACE,
                self.world_surface.iter().map(|&v| v as i64).collect(),
            ),
            (
                heightmap_type_id::MOTION_BLOCKING,
                self.motion_blocking.iter().map(|&v| v as i64).collect(),
            ),
            (
                heightmap_type_id::MOTION_BLOCKING_NO_LEAVES,
                self.motion_blocking_no_leaves
                    .iter()
                    .map(|&v| v as i64)
                    .collect(),
            ),
        ]
    }
}

/// Packs 256 9-bit heightmap values into 37 non-spanning `u64` words.
#[must_use]
pub fn pack_heightmap_9bit(values: &[u16; 256]) -> Vec<u64> {
    use crate::optimizable::{HeightmapPack9Bit, OptimizableOp};
    HeightmapPack9Bit::eval_fast(values)
}

/// Unpacks a single column's 9-bit height offset `(0..=384)` from packed 37-long storage.
#[must_use]
pub fn unpack_heightmap_9bit(longs: &[u64], x: usize, z: usize) -> u16 {
    let idx = (z & 0xF) * CHUNK_WIDTH + (x & 0xF);
    let word_idx = idx / HEIGHTMAP_VALUES_PER_LONG;
    let bit_offset = (idx % HEIGHTMAP_VALUES_PER_LONG) * HEIGHTMAP_BITS_PER_ENTRY;
    const MASK: u64 = (1u64 << HEIGHTMAP_BITS_PER_ENTRY) - 1;
    longs
        .get(word_idx)
        .map_or(0, |&w| ((w >> bit_offset) & MASK) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_props::resolve_block_state_id;

    fn state(name: &str, props: &[(&str, &str)]) -> u32 {
        resolve_block_state_id(name, props)
            .unwrap_or_else(|| panic!("expected valid 26.3 block state for {name} {props:?}"))
    }

    #[test]
    fn heightmap_distinguishes_waterlogged_vs_dry_leaves_cobweb_kelp_water_and_lava() {
        let mut chunk = DecodedChunk::empty(0, 0);
        let stone = state("minecraft:stone", &[]);
        let dry_leaves = state(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "false"),
            ],
        );
        let wet_leaves = state(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "true"),
            ],
        );
        let cobweb = state("minecraft:cobweb", &[]);
        let kelp = state("minecraft:kelp", &[("age", "0")]);
        let water = state("minecraft:water", &[("level", "0")]);
        let lava = state("minecraft:lava", &[("level", "0")]);

        // Floor stone at y=60 across columns (0..=5, 0)
        for x in 0..=5 {
            chunk.set_block(x, 60, 0, stone);
        }
        // (0, 0): dry oak_leaves at y=70 -> blocks WS & MB, NOT MB_NO_LEAVES
        chunk.set_block(0, 70, 0, dry_leaves);
        // (1, 0): waterlogged oak_leaves at y=70 -> blocks WS, MB, AND MB_NO_LEAVES (fluid!)
        chunk.set_block(1, 70, 0, wet_leaves);
        // (2, 0): cobweb at y=68 -> blocks WS only (mot=0, no fluid)
        chunk.set_block(2, 68, 0, cobweb);
        // (3, 0): kelp at y=65 -> nonempty fluid blocks WS, MB, AND MB_NO_LEAVES
        chunk.set_block(3, 65, 0, kelp);
        // (4, 0): water at y=66 -> fluid blocks WS, MB, AND MB_NO_LEAVES
        chunk.set_block(4, 66, 0, water);
        // (5, 0): lava at y=64 -> fluid blocks WS, MB, AND MB_NO_LEAVES
        chunk.set_block(5, 64, 0, lava);

        let hm = ChunkHeightmaps::compute(&chunk);

        // Dry oak_leaves
        assert_eq!(hm.world_surface_y(0, 0), 71);
        assert_eq!(hm.motion_blocking_y(0, 0), 71);
        assert_eq!(hm.motion_blocking_no_leaves_y(0, 0), 61);

        // Waterlogged oak_leaves (26.3 Heightmap.Types.MOTION_BLOCKING_NO_LEAVES includes nonempty fluid)
        assert_eq!(hm.world_surface_y(1, 0), 71);
        assert_eq!(hm.motion_blocking_y(1, 0), 71);
        assert_eq!(hm.motion_blocking_no_leaves_y(1, 0), 71);

        // Cobweb
        assert_eq!(hm.world_surface_y(2, 0), 69);
        assert_eq!(hm.motion_blocking_y(2, 0), 61);
        assert_eq!(hm.motion_blocking_no_leaves_y(2, 0), 61);

        // Kelp
        assert_eq!(hm.world_surface_y(3, 0), 66);
        assert_eq!(hm.motion_blocking_y(3, 0), 66);
        assert_eq!(hm.motion_blocking_no_leaves_y(3, 0), 66);

        // Water
        assert_eq!(hm.world_surface_y(4, 0), 67);
        assert_eq!(hm.motion_blocking_y(4, 0), 67);
        assert_eq!(hm.motion_blocking_no_leaves_y(4, 0), 67);

        // Lava
        assert_eq!(hm.world_surface_y(5, 0), 65);
        assert_eq!(hm.motion_blocking_y(5, 0), 65);
        assert_eq!(hm.motion_blocking_no_leaves_y(5, 0), 65);

        // Empty air column (6, 0)
        assert_eq!(hm.world_surface_y(6, 0), MIN_Y);
        assert_eq!(hm.motion_blocking_y(6, 0), MIN_Y);
        assert_eq!(hm.motion_blocking_no_leaves_y(6, 0), MIN_Y);
    }

    #[test]
    fn s11n_heightmap_four_types_predicates_and_incremental_update_263() {
        use crate::MAX_Y;
        let mut chunk = DecodedChunk::empty(0, 0);
        let stone = state("minecraft:stone", &[]);
        let water = state("minecraft:water", &[("level", "0")]);
        let flower = state("minecraft:poppy", &[]);
        let leaves = state(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "true"),
            ],
        );
        let dry = state(
            "minecraft:oak_leaves",
            &[
                ("distance", "7"),
                ("persistent", "false"),
                ("waterlogged", "false"),
            ],
        );
        for (id, expected) in [
            (stone, [true, true, true, true]),
            (water, [true, false, true, true]),
            (flower, [true, false, false, false]),
            (leaves, [true, true, true, true]),
            (dry, [true, true, true, false]),
        ] {
            let actual = [
                HeightmapKind::WorldSurface,
                HeightmapKind::OceanFloor,
                HeightmapKind::MotionBlocking,
                HeightmapKind::MotionBlockingNoLeaves,
            ]
            .map(|kind| kind.matches_state(id).unwrap());
            assert_eq!(actual, expected);
        }
        assert_eq!(HeightmapKind::OceanFloor.matches_state(u32::MAX), None);
        chunk.set_block(6, MIN_Y, 0, stone);
        chunk.set_block(6, 70, 0, water);
        chunk.set_block(6, 75, 0, flower);
        chunk.set_block(7, MAX_Y, 0, stone); // crosses the packed-word boundary
        let mut maps = ChunkHeightmaps::compute(&chunk);
        let column = maps.recompute_column(&chunk, 6, 0).unwrap();
        assert_eq!(
            column,
            ColumnHeightmaps {
                world_surface: 140,
                ocean_floor: 1,
                motion_blocking: 135,
                motion_blocking_no_leaves: 135
            }
        );
        assert_eq!(maps.world_surface_y(7, 0), MAX_Y + 1);
        assert_eq!(maps.as_i64_entries().map(|(id, _)| id), [1, 4, 5]);
        chunk.set_block(6, 75, 0, 0);
        chunk.set_block(6, 70, 0, leaves);
        let column = maps.recompute_column(&chunk, 6, 0).unwrap();
        assert_eq!(
            column,
            ColumnHeightmaps {
                world_surface: 135,
                ocean_floor: 135,
                motion_blocking: 135,
                motion_blocking_no_leaves: 135
            }
        );
        assert_eq!(maps, ChunkHeightmaps::compute(&chunk));
        chunk.set_block(6, 70, 0, 0);
        let column = maps.recompute_column(&chunk, 6, 0).unwrap();
        assert_eq!(
            column,
            ColumnHeightmaps {
                world_surface: 1,
                ocean_floor: 1,
                motion_blocking: 1,
                motion_blocking_no_leaves: 1
            }
        );
        assert_eq!(maps, ChunkHeightmaps::compute(&chunk));
        let original = maps.clone();
        assert_eq!(maps.recompute_column(&chunk, 16, 0), None);
        assert_eq!(maps, original);
        maps.world_surface.pop();
        let malformed = maps.clone();
        assert_eq!(maps.recompute_column(&chunk, 0, 0), None);
        assert_eq!(maps, malformed);
    }
}
