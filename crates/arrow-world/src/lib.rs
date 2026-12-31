#![forbid(unsafe_code)]
//! Minecraft Java Edition 26.3 (`DATA_VERSION = 5023`, `PROTOCOL = 777`) world crate for Arrow.
//!
//! Provides:
//! - [`anvil`]: Anvil `.mca` region & `entities/*.mca` loader with dual block-palette support
//!   (bare NBT String + Compound `{Name, Properties}` / `{id, properties}`) and Display Entity extraction.
//! - [`block_props`]: O(1) precomputed 26.3 block metadata (collision geometry, light emission/opacity,
//!   fluid level, heightmap flags).
//! - [`heightmap`]: Direct computation of 26.3 `WORLD_SURFACE`, `MOTION_BLOCKING`, and
//!   `MOTION_BLOCKING_NO_LEAVES` packed heightmaps.
//! - [`light`]: Rayon-parallel offline SkyLight & BlockLight baker with cross-chunk border BFS
//!   (ignoring Paper `starlight.*` / `isLightOn`).
//! - [`collision`]: Compact immutable `WorldCollisionGrid` with shared swept AABB `move_aabb`
//!   (including step-up), `check_fluid_contacts`, and 3D DDA `raycast_los`.
//! - [`prebake`]: Compact `.arrowmap` binary archive cache (`save_arrowmap` / `load_arrowmap`).
//! - [`map`]: `LoadedDimension`, `load_anvil_dimension`, and walkable lit `build_demo_courtyard`.

pub mod anvil;
pub mod arw;
pub mod block_props;
pub mod collision;
pub mod heightmap;
pub mod light;
pub mod map;
pub mod mutable;
pub mod nbt;
pub mod optimizable;
pub mod prebake;
pub mod types;
pub mod v5_chunk_wire;
pub use v5_chunk_wire::encode_world_chunk_with_lighting;
pub mod worldgen;
pub mod worldgen_dims_structures;
pub mod worldgen_large_structures;
pub use worldgen_large_structures::{
    ChunkLargeStructureWrites, FORTRESS_BRIDGE_WEIGHTS, FORTRESS_CASTLE_WEIGHTS, FortressPiece,
    FortressPieceState, FortressWeight, LargeBlockWrite, LargeChestIntent, LargeDirection,
    LargeEntityIntent, LargePlacementEvent, LargeRandomDraw, LargeRandomRequest,
    LargeSpawnerIntent, LargeStructurePlacementPlan, LargeTemplateIntent, LargeTerrainBlock,
    MANSION_ROOM_1X1, MANSION_ROOM_1X2, MANSION_ROOM_2X2, MANSION_ROOM_DOOR, MANSION_ROOM_ID_MASK,
    MANSION_ROOM_LANDING, MANSION_ROOM_ORIGIN, MANSION_ROOM_SIZE_MASK, MANSION_ROOM_STAIRS,
    MansionGridTopology, MansionSimpleGrid, MineshaftTopology, MineshaftTopologyKind,
    MineshaftTopologyPiece, MineshaftType, MonumentCellState, MonumentFittedRoom,
    MonumentFittedSpec, MonumentGraphRoom, MonumentRoom, MonumentTopology, MonumentTopologyPiece,
    NativeEntityCount, PlannedLargePiece, StrongholdDoor, StrongholdPieceFields,
    StrongholdPieceKind, StrongholdTopology, StrongholdTopologyPiece, draw_legacy_random,
    generate_mineshaft_topology, generate_nether_fortress, generate_ocean_monument_topology,
    generate_stronghold_topology, generate_woodland_mansion, generate_woodland_mansion_topology,
    place_woodland_mansion,
};
pub mod worldgen_features;
pub mod worldgen_features_ext;
pub mod worldgen_p1;
pub use worldgen_features::{
    DecorationRegion, Face, FeatureAssetCounts, FeatureDecorationReport, FeatureError,
    FeatureInvocation, FeaturePlacementIssue, FeatureRandom, FeatureResult, FeatureSorter,
    OfficialFeatureData, Pos, decorate_region, decorate_sorted_region, execute_configured_feature,
};
pub use worldgen_features_ext::{
    AttemptOutcome, BaseNoiseColumn, ChestLootIntent, ChildLocator, ExtBlockWrite,
    ExtFeatureAttempt, ExtFeatureError, ExtFeatureRandom, ExtFeatureWritePlan, ExtRegion,
    ExtStamp, FeatureContinuation, FluidWitness, GatewayIntent, NetherFossilContext,
    SpawnerIntent, StateFacts, TemplateIntent, TickIntent, plan_feature_attempt, plan_nether_fossil,
};
pub use worldgen_p1::{
    BeardifierDensity, BeardJunction, BeardPiece, CarvingSegment, ClippedTemplateGeometry,
    EllipsoidShape, GeometryOverlay, JigsawCollisionForest, JigsawFreeSpace, P1Box,
    P1CarvingMask, PreparedTemplateBlock, PreparedTemplateEntity, TemplateGeometry,
    TemplateGeometryMode, TemplatePlacementRandom, TemplateTransform, TerrainAdaptation,
    DeferredPoolFeature, GeneratedStructureRegion, RingPlacement, CarverSourceInput, PoolElementPlacement, carve_configured_source,
    choose_pool_element, concentric_ring_placements, is_random_spread_structure_chunk,
    place_pool_element_in_generated_region, prepare_template_geometry, random_spread_candidate,
    resolve_jigsaw_final_state, resolve_pool_aliases, shuffled_pool_elements,
    weighted_structure_attempt_order, JigsawChunkPlan, JigsawPieceClip, JigsawPlacementProgress,
    PlannedJigsawJunction, PlannedJigsawPiece, PlannedJigsawStart, StructurePlanner,
    UnresolvedStructureAttempt, plan_overworld_jigsaw_start,
};
pub use worldgen::{DimensionMaterialPoint, DimensionMaterialProgram, GeneratedOverworldChunk, OverworldGenerator, WorldgenError, AquiferSample, NoiseBasedAquifer, BiomeClimateCursor, BiomeClimateTree, BlendedTerrainNoise, CompiledDensityGraph, DensityCursor, NamedWorldgenNoise, WorldgenRandom, WorldgenRandomFactory, quantize_climate_coordinate};
pub use worldgen_dims_structures::{
    BlockPlacement, BlockPlanOperation, BuriedTreasureChest, BuriedTreasurePlan, ChunkClip,
    ConditionalSnowCap, CreatureSpawnEntry, CreatureSpawnTable, DesertArchaeologyIntent,
    DesertChestIntent, DesertPyramidCellar, DesertPyramidMain, DesertPyramidProgress,
    DesertPyramidStart, DimensionBiomeSection, DimensionChunk, DimensionKind, DimensionSection,
    DimensionStructureError, DrownedSpawnIntent, END_DIMENSION_HEIGHT, END_DIMENSION_MIN_Y,
    EndCityChunkProjection, EndCityEntityIntent, EndCityPiecePlan, EndCityStart,
    EndCrystalPlacement, EndFightPodium, EndGenerator, EndIslandSampler, EndSpikeSpec,
    FirstCreatureGroup, GenerationResult, HutEntityIntent, IglooStart, InitialMobSpawner,
    JungleLootFlag, JungleLootIntent, JungleLootReceipt, JungleTempleChunk, JungleTempleProgress,
    JungleTempleStart, JungleTempleStep, LegacyWorldgenRandom, LootAssignment, NetherBiomeSampler,
    NetherGenerator, NoiseSpawnSuggestion, OceanRuinAdjusted, OceanRuinChestIntent,
    OceanRuinChunkPlan, OceanRuinPieceStart, OceanRuinStart, OceanRuinTemperature,
    OceanRuinTerrain, PortalVerticalPlacement, ProcessedTemplatePiece, ProjectedTemplateBlock,
    ProjectedTemplateEntity, RuinedPortalProperties, RuinedPortalStart,
    RuinedPortalTemplateProjection, ShipwreckStart, SpawnBlockGeometry, SpawnColumn,
    SpikeChunkPlan, StructureHeightmap, StructureSupportBlock, StructureTerrainBlock,
    SwampHutPlan, SwampHutProgress, SwampHutStart, TemplateChunkProjection, TemplateIgnoreMode, TemplateLiquidMode,
    TemplatePiecePlan, WorldSpawnFinder, end_settings, end_spikes, nether_settings,
    plan_buried_treasure, plan_end_city_piece_chunk, plan_end_podium, plan_end_podium_at,
    plan_igloo_piece_chunk, plan_ocean_ruin_piece_chunk, plan_ruined_portal_template_chunk,
    plan_shipwreck_piece_chunk, plan_spike_chunk, project_template_chunk,
};

#[cfg(test)]
mod tests;

pub use anvil::{
    DecodedBiomeSection, DecodedBlockSection, DecodedChunk, DecodedChunkSection,
    DisplayPropBillboard, DisplayPropKind, ExtractedBlockDisplay, ExtractedCustomModelData,
    ExtractedDisplayProp, ExtractedItemDisplay, ExtractedTextDisplay, decompose_transformation_matrix,
    extract_display_entity, load_entities_dir, load_entities_region_file, load_region_dir,
    load_region_file, parse_chunk_nbt, parse_entities_chunk_nbt, parse_entities_region_bytes,
    parse_palette_entry, parse_region_bytes, write_region_bytes,
};
pub use block_props::{
    BlockAxis, BlockCollisionShape, BlockMeta, CardinalDir, SlabKind, StairShape, block_meta,
    classify_block_state, normalize_block_name, resolve_block_state_id,
    BlockRotation, BlockMirror, BlockStateTransforms, BlockTransformError, ExactBlockState,
    OfficialBlockPhysics263, SturdyFace263, SturdySupport263, is_face_sturdy, is_full_sturdy_cube,
    official_block_physics_26_3, rotate_block_state, mirror_block_state, try_block_meta,
};
pub use collision::{
    BlockStateRead, ChunkCollisionData, CollisionSection, FluidContacts, MoveOutcome, RaycastHit,
    WorldAabb, WorldCollisionGrid, block_aabbs_in, check_fluid_contacts_in, is_solid_in,
    move_aabb_in, raycast_los_in,
};
pub use mutable::{
    ArrowCollisionKernel, BlockChangeRecord, BlockEntityEntry, BlockEntityExtraction,
    BlockEntityIssue, ChunkNbtAccess, ChunkPacketPlan, CollisionKernel, DerivedDataRequirement,
    EditError, EditRejection, FanoutKind, MutableCollisionView, MutableDimensionLayer,
    MutableTickBatch, PendingBlockEdit, RejectedEdit, SectionBlockDelta, SectionDelta,
    SectionPos, SharedCollisionKernel, SnapshotError, chunk_and_local_key,
    extract_block_entities_checked, extract_block_entities_from_chunk_nbt,
    extract_block_entities_from_nbt,
};
pub use heightmap::{
    ChunkHeightmaps, HEIGHTMAP_BITS_PER_ENTRY, HEIGHTMAP_LONGS_LEN, heightmap_type_id,
    pack_heightmap_9bit, unpack_heightmap_9bit,
};
pub use light::{ChunkLightData, bake_world_lighting, read_nibble, write_nibble};
pub use optimizable::{HeightmapPack9Bit, OptimizableOp};
pub use map::{
    LoadedDimension, bake_decoded_dimension, build_demo_courtyard, build_demo_courtyard_with_biome,
    encode_chunk_packet, load_anvil_dimension,
};
pub use prebake::{
    ARROWMAP_FORMAT_VERSION, ARROWMAP_MAGIC, ARROWMAP_V2_FORMAT_VERSION, ARROWMAP_V2_MAGIC,
    decode_arrowmap_bytes, decode_arrowmap_v2_bytes, encode_arrowmap_bytes,
    encode_arrowmap_v2_bytes, fingerprint_anvil_dimension, load_anvil_dimension_cached,
    load_arrowmap, save_arrowmap,
};
pub use types::{
    BIOME_SECTION_VOLUME, CHUNK_WIDTH, DATA_VERSION_26_3, LIGHT_ARRAY_LEN, LIGHT_MAX_SECTION_Y,
    LIGHT_MIN_SECTION_Y, LIGHT_SECTION_COUNT, MAX_SECTION_Y, MAX_Y, MAX_Y_EXCLUSIVE,
    MIN_SECTION_Y, MIN_Y, SECTION_COUNT, SECTION_VOLUME, WORLD_HEIGHT, WorldError, WorldResult,
    section_biome_index, section_block_index,
};
