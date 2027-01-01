mod cache;
mod hot;
mod queries;
mod surface;

use super::*;
pub use cache::ChunkGenWorkspace;
use cache::TLS_CHUNK_WORKSPACE;
use serde_json::Value;
use std::collections::BTreeSet;

/// A completed local chunk and exact fluid-boundary marks produced by the
/// noise/aquifer pass. The current DecodedChunk type has no postprocess list,
/// so callers needing native fluid updates should retain this result.
#[derive(Debug)]
pub struct GeneratedOverworldChunk {
    pub chunk: crate::anvil::DecodedChunk,
    pub fluid_updates: BTreeSet<[i32; 3]>,
}
pub type WorldgenError = AssetError;
/// Fresh Overworld P0 generation from pinned official 26.3 data. Structures,
/// legacy blending, carvers, features, mobs and runtime publication are
/// intentionally separate passes; this is not a full generated-save parity claim.
#[derive(Debug)]
pub struct OverworldGenerator<'a> {
    assets: &'a WorldgenAssets,
    seed: i64,
    zoom_seed: i64,
    graph: CompiledDensityGraph,
    climate: BiomeClimateTree,
    materials: MaterialProgram,
    climate_to_material_biome: Vec<usize>,
    aquifer_config: AquiferConfig,
    uniform_carvers: Option<Vec<crate::worldgen_p1::CompiledCarver>>,
    stone: u32,
    water: u32,
    lava: u32,
}

pub(super) struct CarvingCursors<'a, 'density, 'climate> {
    density: &'a mut DensityCursor<'density>,
    climate: &'a mut BiomeClimateCursor<'climate>,
}
pub(super) struct FrozenOceanColumn {
    x: usize,
    z: usize,
    gx: i32,
    gz: i32,
}
impl<'a> OverworldGenerator<'a> {
    pub fn new(assets: &'a WorldgenAssets, seed: i64) -> Result<Self, WorldgenError> {
        let s = assets
            .noise_settings
            .get("minecraft:overworld")
            .ok_or_else(|| invalid("missing overworld settings"))?;
        checked(
            s.min_y == -64 && s.height == 384 && s.sea_level == 63,
            "overworld shape incompatible with DecodedChunk",
        )?;
        let b = |name: &str| material_block(assets, &Value::String(format!("minecraft:{name}")));
        let stone = b("stone")?;
        let water = b("water")?;
        let lava = b("lava")?;
        let air = b("air")?;
        checked(
            stone == s.default_block && water == s.default_fluid,
            "official overworld block defaults mismatch",
        )?;
        checked(air == 0, "DecodedChunk air index differs from registry")?;
        let climate = BiomeClimateTree::from_assets(assets)?;
        let graph = CompiledDensityGraph::compile_overworld(assets, seed)?;
        let mut materials = MaterialProgram::from_assets(assets, seed)?;
        materials.bind_density_graph(&graph)?;
        let climate_to_material_biome = (0..climate.entry_count())
            .map(|i| {
                materials
                    .biome_idx(climate.biome_name(i))
                    .ok_or_else(|| invalid("climate leaf references unknown material biome"))
            })
            .collect::<AssetResult<Vec<_>>>()?;
        let aquifer_config = AquiferConfig::from_overworld(assets, seed)?;
        // Check if every biome reachable from the Overworld climate tree shares the exact
        // same ordered carver list; if so, pre-parse once and skip 289 biome lookups per chunk.
        let uniform_carvers = {
            let mut common: Option<&[String]> = None;
            let mut all_same = true;
            for i in 0..climate.entry_count() {
                let bname = climate.biome_name(i);
                let Some(def) = assets.biomes.get(bname) else {
                    all_same = false;
                    break;
                };
                match &def.carvers {
                    HolderSet::Ids(ids) => match common {
                        None => common = Some(ids.as_slice()),
                        Some(prev) if prev == ids.as_slice() => {}
                        Some(_) => {
                            all_same = false;
                            break;
                        }
                    },
                    HolderSet::Tag(_) => {
                        all_same = false;
                        break;
                    }
                }
            }
            if all_same {
                if let Some(names) = common {
                    let mut parsed = Vec::with_capacity(names.len());
                    for name in names {
                        parsed.push(crate::worldgen_p1::CompiledCarver::parse_by_name(
                            assets, name, s.min_y, s.height,
                        )?);
                    }
                    Some(parsed)
                } else {
                    None
                }
            } else {
                None
            }
        };
        Ok(Self {
            assets,
            seed,
            zoom_seed: biome_zoom_seed(seed),
            graph,
            climate,
            materials,
            climate_to_material_biome,
            aquifer_config,
            uniform_carvers,
            stone,
            water,
            lava,
        })
    }
    pub fn compiled_density_graph(&self) -> &CompiledDensityGraph {
        &self.graph
    }
    pub(crate) fn assets(&self) -> &WorldgenAssets {
        self.assets
    }
    pub(crate) fn seed(&self) -> i64 {
        self.seed
    }

    pub fn generate_chunk(
        &self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Result<crate::anvil::DecodedChunk, WorldgenError> {
        Ok(self.generate_chunk_with_updates(chunk_x, chunk_z)?.chunk)
    }
    pub fn generate_chunk_with_updates(
        &self,
        chunk_x: i32,
        chunk_z: i32,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.gen_stages(chunk_x, chunk_z, None, false)
    }
    /// Generate terrain with the actual configured carvers and the optional
    /// structure adaptation density supplied by the structure-start stage.
    /// This does not place templates or create native entity receipts.
    pub fn generate_chunk_carved(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.gen_stages(chunk_x, chunk_z, beardifier, true)
    }
    /// Evaluate the structure-derived beardifier in the terrain and carver
    /// stages before a separately generated placement overlay. The supplied
    /// context contains actual pieces/junctions; no default synthetic start.
    pub fn generate_chunk_with_structures(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: &crate::worldgen_p1::BeardifierDensity,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.generate_chunk_carved(chunk_x, chunk_z, Some(beardifier))
    }
    /// Allocate a reusable per-worker workspace for zero-allocation chunk generation.
    pub fn new_workspace(&self) -> ChunkGenWorkspace {
        ChunkGenWorkspace::new(self.graph.node_count(), &self.aquifer_config)
    }
    /// Generate a P0 terrain+surface chunk reusing `ws` (zero per-chunk scratch allocations).
    pub fn gen_chunk_ws(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        ws: &mut ChunkGenWorkspace,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.gen_stages_ws(chunk_x, chunk_z, None, false, ws)
    }
    /// Generate a P1 carved chunk reusing `ws` (zero per-chunk scratch allocations).
    pub fn carved_with_ws(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
        ws: &mut ChunkGenWorkspace,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        self.gen_stages_ws(chunk_x, chunk_z, beardifier, true, ws)
    }
    fn gen_stages(
        &self,
        chunk_x: i32,
        chunk_z: i32,
        beardifier: Option<&crate::worldgen_p1::BeardifierDensity>,
        carve: bool,
    ) -> Result<GeneratedOverworldChunk, WorldgenError> {
        TLS_CHUNK_WORKSPACE.with(|cell| {
            let mut slot = cell.borrow_mut();
            let ws = slot.get_or_insert_with(|| self.new_workspace());
            self.gen_stages_ws(chunk_x, chunk_z, beardifier, carve, ws)
        })
    }
}
