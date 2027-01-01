#![forbid(unsafe_code)]
//! Official MC 26.3 worldgen assets and chunk-generation pipeline.
//!
//! Structured by cold vs. hot execution paths:
//! - Cold asset loading & schemas: `assets_io`, `assets_schema`
//! - Shared RNG, noise & biome climate: `noise`, `biome`, `material`
//! - Chunk-generation hotpath: `density`, `aquifer`, `generator`

mod aquifer;
mod assets_io;
mod assets_schema;
mod biome;
mod density;
mod generator;
mod hot_cache;
mod material;
mod noise;

#[cfg(test)]
mod tests;

pub use aquifer::{AquiferSample, NoiseBasedAquifer};
pub(crate) use assets_io::TemplatePlanningData;
pub use assets_io::{
    AssetError, AssetResult, StructureTemplate, TemplateBlock, TemplateEntity, TemplateStore,
};
pub use assets_schema::{
    AssetCounts, BiomeDefinition, BiomeParameter, CarverDefinition, ClimateRange, DensityExpr,
    DensityPoint, DensitySpline, DensityValue, HolderSet, NoiseParameters, NoiseSettings,
    PoolElement, PoolProjection, ProcessorBinding, ProcessorList, ProcessorNode, SplineValue,
    StructureDefinition, StructurePlacement, StructureSet, TemplatePool, WorldgenAssets,
};
pub use biome::{BiomeClimateCursor, BiomeClimateTree, quantize_climate_coordinate};
pub use density::{CompiledDensityGraph, DensityCursor};
pub use generator::{
    ChunkGenWorkspace, GeneratedOverworldChunk, OverworldGenerator, WorldgenError,
};
pub use material::{DimensionMaterialPoint, DimensionMaterialProgram};
pub use noise::{
    BlendedTerrainNoise, LegacyWorldgenRandom, NamedWorldgenNoise, WorldgenRandom,
    WorldgenRandomFactory,
};

// Internal sibling re-exports
use aquifer::*;
use assets_io::*;
use assets_schema::*;
use density::*;
use hot_cache::*;
use material::*;
use noise::*;
