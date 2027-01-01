use super::super::*;
use crate::worldgen::{AssetResult, WorldgenAssets};
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::worldgen_p1) fn legacy_next_bits(state: &mut u64, bits: u32) -> u32 {
    *state = state.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1u64 << 48) - 1);
    (*state >> (48 - bits)) as u32
}
#[derive(Debug, Clone)]
pub(in crate::worldgen_p1) struct LegacyStructureRandom {
    pub(in crate::worldgen_p1) state: u64,
}
impl LegacyStructureRandom {
    pub(in crate::worldgen_p1) fn seeded(seed: i64) -> Self {
        Self {
            state: (seed as u64 ^ 0x5deece66d) & ((1u64 << 48) - 1),
        }
    }
    fn bits(&mut self, bits: u32) -> u32 {
        legacy_next_bits(&mut self.state, bits)
    }
    pub(in crate::worldgen_p1) fn int(&mut self, bound: i32) -> AssetResult<i32> {
        require(bound > 0, "nonpositive Java random bound")?;
        if bound & (bound - 1) == 0 {
            return Ok(((i64::from(bound) * i64::from(self.bits(31))) >> 31) as i32);
        }
        loop {
            let r = self.bits(31) as i32;
            let value = r % bound;
            if r.wrapping_sub(value).wrapping_add(bound - 1) >= 0 {
                return Ok(value);
            }
        }
    }
    pub(in crate::worldgen_p1) fn long(&mut self) -> i64 {
        (i64::from(self.bits(32) as i32) << 32).wrapping_add(i64::from(self.bits(32) as i32))
    }
    pub(in crate::worldgen_p1) fn float(&mut self) -> f32 {
        self.bits(24) as f32 / (1u32 << 24) as f32
    }
    pub(in crate::worldgen_p1) fn double(&mut self) -> f64 {
        let hi = u64::from(self.bits(26));
        let lo = u64::from(self.bits(27));
        ((hi << 27) | lo) as f64 / (1u64 << 53) as f64
    }
    fn salted(seed: i64, x: i32, z: i32, salt: i32) -> Self {
        Self::seeded(
            i64::from(x)
                .wrapping_mul(341873128712)
                .wrapping_add(i64::from(z).wrapping_mul(132897987541))
                .wrapping_add(seed)
                .wrapping_add(i64::from(salt)),
        )
    }
    pub(in crate::worldgen_p1) fn feature(seed: i64, x: i32, z: i32) -> Self {
        let mut r = Self::seeded(seed);
        let a = r.long();
        let b = r.long();
        Self::seeded(i64::from(x).wrapping_mul(a) ^ i64::from(z).wrapping_mul(b) ^ seed)
    }
}
pub(in crate::worldgen_p1) fn random_spread_parameters(
    placement: &crate::worldgen::StructurePlacement,
) -> AssetResult<(i32, i32, i32, &BTreeMap<String, serde_json::Value>)> {
    match placement {
        crate::worldgen::StructurePlacement::RandomSpread {
            spacing,
            separation,
            salt,
            extras,
        } => {
            require(
                *spacing > *separation && *spacing <= 4096 && *separation >= 0 && *salt >= 0,
                "invalid random spread codec parameters",
            )?;
            Ok((*spacing, *separation, *salt, extras))
        }
        crate::worldgen::StructurePlacement::ConcentricRings { .. } => Err(fail(
            "concentric rings need native preferred-biome search and ring state",
        )),
    }
}
pub(in crate::worldgen_p1) fn optional_str<'a>(
    extras: &'a BTreeMap<String, serde_json::Value>,
    key: &str,
    default: &'a str,
) -> AssetResult<&'a str> {
    match extras.get(key) {
        None => Ok(default),
        Some(v) => v.as_str().ok_or_else(|| fail(format!("invalid {key}"))),
    }
}
/// RandomSpreadStructurePlacement.getPotentialStructureChunk. This is a
/// spacing-grid candidate, not an accepted structure start. The pinned set
/// asset controls spacing, separation, salt and spread type; no fixture
/// coordinates or hardcoded structure names enter the calculation.
pub fn random_spread_candidate(
    placement: &crate::worldgen::StructurePlacement,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<[i32; 2]> {
    let (spacing, separation, salt, extras) = random_spread_parameters(placement)?;
    let (rx, rz) = (cx.div_euclid(spacing), cz.div_euclid(spacing));
    let mut r = LegacyStructureRandom::salted(seed, rx, rz, salt);
    let width = spacing - separation;
    let kind = optional_str(extras, "spread_type", "linear")?;
    let mut offset = || -> AssetResult<i32> {
        match kind {
            "linear" => r.int(width),
            "triangular" => Ok((r.int(width)? + r.int(width)?) / 2),
            other => Err(fail(format!("unknown random spread {other}"))),
        }
    };
    Ok([
        rx.wrapping_mul(spacing).wrapping_add(offset()?),
        rz.wrapping_mul(spacing).wrapping_add(offset()?),
    ])
}
pub(in crate::worldgen_p1) fn passes_frequency(
    seed: i64,
    cx: i32,
    cz: i32,
    salt: i32,
    extras: &BTreeMap<String, serde_json::Value>,
) -> AssetResult<bool> {
    let frequency = match extras.get("frequency") {
        None => 1.0,
        Some(v) => v
            .as_f64()
            .ok_or_else(|| fail("invalid placement frequency"))? as f32,
    };
    require(
        (0.0..=1.0).contains(&frequency),
        "placement frequency outside codec",
    )?;
    let method = optional_str(extras, "frequency_reduction_method", "default")?;
    if frequency >= 1.0 {
        return Ok(true);
    }
    match method {
        // The bytecode supplies (salt, chunkX, chunkZ) to setLargeFeatureWithSalt
        // in this reducer, unlike the legacy reducer's explicit coordinates.
        "default" => Ok(LegacyStructureRandom::salted(seed, salt, cx, cz).float() < frequency),
        "legacy_type_1" => {
            let x = cx >> 4;
            let z = cz >> 4;
            let mut r = LegacyStructureRandom::seeded(i64::from(x ^ z.wrapping_shl(4)) ^ seed);
            r.bits(32);
            Ok(r.int((1.0 / frequency) as i32)? == 0)
        }
        "legacy_type_2" => {
            Ok(LegacyStructureRandom::salted(seed, cx, cz, 10387320).float() < frequency)
        }
        "legacy_type_3" => {
            Ok(LegacyStructureRandom::feature(seed, cx, cz).double() < f64::from(frequency))
        }
        other => Err(fail(format!("unknown frequency reducer {other}"))),
    }
}
/// Concrete isStructureChunk stage for official random-spread sets, including
/// frequency reduction and exclusion-zone checks of other sets. This
/// deliberately stops before weighted structure choice, generation-point
/// validation, biome tags, piece generation and publication. Concentric
/// rings require the separate native biome search, so they return an error
/// rather than a fabricated unadjusted stronghold location.
pub fn is_random_spread_structure_chunk(
    assets: &WorldgenAssets,
    set: &str,
    seed: i64,
    cx: i32,
    cz: i32,
) -> AssetResult<bool> {
    fn recurse(
        assets: &WorldgenAssets,
        set: &str,
        seed: i64,
        cx: i32,
        cz: i32,
        visiting: &mut BTreeSet<String>,
    ) -> AssetResult<bool> {
        require(
            visiting.insert(set.to_owned()),
            "cyclic structure placement exclusion",
        )?;
        let result = check(assets, set, seed, cx, cz, visiting);
        visiting.remove(set);
        result
    }
    fn check(
        assets: &WorldgenAssets,
        set: &str,
        seed: i64,
        cx: i32,
        cz: i32,
        visiting: &mut BTreeSet<String>,
    ) -> AssetResult<bool> {
        let placement = &assets
            .structure_sets
            .get(set)
            .ok_or_else(|| fail(format!("missing structure set {set}")))?
            .placement;
        let (_, _, salt, extras) = random_spread_parameters(placement)?;
        if random_spread_candidate(placement, seed, cx, cz)? != [cx, cz]
            || !passes_frequency(seed, cx, cz, salt, extras)?
        {
            return Ok(false);
        }
        if let Some(v) = extras.get("exclusion_zone") {
            let zone = v
                .as_object()
                .ok_or_else(|| fail("invalid exclusion zone"))?;
            let other = zone
                .get("other_set")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| fail("missing exclusion other_set"))?;
            let n = zone
                .get("chunk_count")
                .and_then(serde_json::Value::as_i64)
                .ok_or_else(|| fail("missing exclusion chunk_count"))?;
            require((1..=16).contains(&n), "exclusion radius outside codec")?;
            let (x, z) = (i64::from(cx), i64::from(cz));
            let (lo_x, hi_x, lo_z, hi_z) = (x - n, x + n, z - n, z + n);
            let other_placement = &assets
                .structure_sets
                .get(other)
                .ok_or_else(|| fail(format!("missing structure set {other}")))?
                .placement;
            let spacing = i64::from(random_spread_parameters(other_placement)?.0);
            // ChunkGeneratorStructureState.hasStructureChunkInRange tests an
            // inclusive square. A RandomSpread placement has exactly one
            // potential chunk in each grid cell, so all other chunks in
            // that cell cannot satisfy isPlacementChunk. Visit only these
            // exact candidates, including cells intersecting negative edges.
            // Preserve the original checked traversal at integer overflow.
            if [lo_x, hi_x, lo_z, hi_z]
                .iter()
                .all(|&v| i32::try_from(v).is_ok())
            {
                for rx in lo_x.div_euclid(spacing)..=hi_x.div_euclid(spacing) {
                    for rz in lo_z.div_euclid(spacing)..=hi_z.div_euclid(spacing) {
                        let [px, pz] = random_spread_candidate(
                            other_placement,
                            seed,
                            narrow((rx * spacing).max(lo_x))?,
                            narrow((rz * spacing).max(lo_z))?,
                        )?;
                        if (lo_x..=hi_x).contains(&i64::from(px))
                            && (lo_z..=hi_z).contains(&i64::from(pz))
                            && i64::from(px).div_euclid(spacing) == rx
                            && i64::from(pz).div_euclid(spacing) == rz
                            && recurse(assets, other, seed, px, pz, visiting)?
                        {
                            return Ok(false);
                        }
                    }
                }
            } else {
                for nx in lo_x..=hi_x {
                    for nz in lo_z..=hi_z {
                        if recurse(assets, other, seed, narrow(nx)?, narrow(nz)?, visiting)? {
                            return Ok(false);
                        }
                    }
                }
            }
        }
        Ok(true)
    }
    recurse(assets, set, seed, cx, cz, &mut BTreeSet::new())
}

pub(in crate::worldgen_p1) fn resolved_biome_ids(
    assets: &WorldgenAssets,
    set: &crate::worldgen::HolderSet,
) -> AssetResult<BTreeSet<String>> {
    match set {
        crate::worldgen::HolderSet::Ids(ids) => {
            for id in ids {
                require(
                    assets.biomes.contains_key(id),
                    "unknown biome in holder set",
                )?;
            }
            Ok(ids.iter().cloned().collect())
        }
        crate::worldgen::HolderSet::Tag(tag) => assets
            .biome_tags
            .get(tag.strip_prefix('#').unwrap_or(tag))
            .cloned()
            .ok_or_else(|| fail(format!("unresolved biome tag {tag}"))),
    }
}
