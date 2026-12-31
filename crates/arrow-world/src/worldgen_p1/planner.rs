use super::*;
use crate::block_props::BlockRotation;
use crate::worldgen::{AssetResult, WorldgenAssets};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy)]
pub struct PlannedJigsawJunction {
    pub beard: BeardJunction,
    pub delta_y: i32,
    pub destination_projection: crate::worldgen::PoolProjection,
}
#[derive(Debug, Clone)]
pub struct PlannedJigsawPiece {
    pub element: crate::worldgen::PoolElement,
    pub transform: TemplateTransform,
    pub bounds: P1Box,
    pub ground_level_delta: i32,
    pub depth: i32,
    pub junctions: Vec<PlannedJigsawJunction>,
}
#[derive(Debug, Clone)]
pub struct PlannedJigsawStart {
    pub structure: String,
    pub source_chunk: [i32; 2],
    pub generation_point: [i32; 3],
    pub pieces: Vec<PlannedJigsawPiece>,
    pub actual_bounds: P1Box,
    pub reference_bounds: P1Box,
    pub adaptation: TerrainAdaptation,
    pub keep_liquids: bool,
}
pub(super) fn has_xz_overlap(b: P1Box, min_x: i32, min_z: i32, max_x: i32, max_z: i32) -> bool {
    b.min[0] <= max_x
        && b.max_exclusive[0] > min_x
        && b.min[2] <= max_z
        && b.max_exclusive[2] > min_z
}
pub(super) fn inflated_box(b: P1Box, r: i32) -> AssetResult<P1Box> {
    P1Box::half_open(add_pos(b.min, [-r; 3])?, add_pos(b.max_exclusive, [r; 3])?)
}
pub(super) fn start_height(
    v: &JsonValue,
    r: &mut LegacyStructureRandom,
    min_y: i32,
    height: i32,
) -> AssetResult<i32> {
    if v.get("type").is_none() {
        height_anchor(v, min_y, height)
    } else {
        CarverHeight::parse(v, min_y, height)?.sample(r)
    }
}
pub(super) fn distance_bounds(v: &JsonValue) -> AssetResult<(i32, i32)> {
    let (x, y) = if v.is_number() {
        let d = int_json(v)?;
        (d, d)
    } else {
        (
            int_json(json_field(v, "horizontal")?)?,
            int_json(json_field(v, "vertical")?)?,
        )
    };
    require(x > 0 && y > 0, "invalid max_distance_from_center")?;
    Ok((x, y))
}
pub(super) fn dimension_padding(v: Option<&JsonValue>) -> AssetResult<(i32, i32)> {
    match v {
        None => Ok((0, 0)),
        Some(v) if v.is_number() => {
            let n = int_json(v)?;
            require(n >= 0, "negative dimension padding")?;
            Ok((n, n))
        }
        Some(v) => {
            let b = v.get("bottom").map(int_json).transpose()?.unwrap_or(0);
            let t = v.get("top").map(int_json).transpose()?.unwrap_or(0);
            require(b >= 0 && t >= 0, "negative dimension padding")?;
            Ok((b, t))
        }
    }
}
/// Official GenerationContext for a fresh Overworld jigsaw: actual weighted
/// start pool, seeded start-height provider, rotation, optional named
/// connector, exact world-surface height and real biome gate.
pub fn plan_overworld_jigsaw_start(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    source: [i32; 2],
) -> AssetResult<Option<PlannedJigsawStart>> {
    plan_overworld_jigsaw_start_with_gate(generator, structure, source, true, None)
}
pub(super) fn plan_overworld_jigsaw_start_with_gate(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    source: [i32; 2],
    biome_gate: bool,
    piece_limit: Option<usize>,
) -> AssetResult<Option<PlannedJigsawStart>> {
    let Some((config, keep_liquids)) =
        overworld_jigsaw_config(generator, structure, source, biome_gate, piece_limit)?
    else {
        return Ok(None);
    };
    let Some(planned) = plan_jigsaw_pieces(generator, config)? else {
        return Ok(None);
    };
    let adaptation = TerrainAdaptation::for_structure(generator.assets(), structure)?;
    let reference_bounds = if adaptation == TerrainAdaptation::None {
        planned.bounds
    } else {
        inflated_box(planned.bounds, 12)?
    };
    Ok(Some(PlannedJigsawStart {
        structure: structure.to_owned(),
        source_chunk: source,
        generation_point: planned.generation_point,
        pieces: planned.pieces,
        actual_bounds: planned.bounds,
        reference_bounds,
        adaptation,
        keep_liquids,
    }))
}
pub(super) fn overworld_jigsaw_config<'a>(
    generator: &'a crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    source: [i32; 2],
    biome_gate: bool,
    piece_limit: Option<usize>,
) -> AssetResult<Option<(JigsawRootConfig<'a>, bool)>> {
    let assets = generator.assets();
    let seed = generator.seed();
    let def = assets
        .structures
        .get(structure)
        .ok_or_else(|| fail("unknown jigsaw structure"))?;
    require(def.kind == "minecraft:jigsaw", "not a jigsaw structure")?;
    let p = &def.parameters;
    let min_y = crate::types::MIN_Y;
    let height = crate::types::WORLD_HEIGHT as i32;
    let max_depth = int_json(field(p, "size")?)?;
    require(max_depth >= 0, "negative jigsaw size")?;
    // The GenStub does not add pieces at size zero in the pinned bytecode.
    if max_depth == 0 {
        return Ok(None);
    }
    let expansion = field(p, "use_expansion_hack")?
        .as_bool()
        .ok_or_else(|| fail("invalid use_expansion_hack"))?;
    let (distance_x, distance_y) = distance_bounds(field(p, "max_distance_from_center")?)?;
    let (padding_bottom, padding_top) = dimension_padding(p.get("dimension_padding"))?;
    let keep_liquids = match p.get("liquid_settings").and_then(JsonValue::as_str) {
        None | Some("apply_waterlogging") => true,
        Some("ignore_waterlogging") => false,
        Some(other) => return Err(fail(format!("unknown liquid settings {other}"))),
    };
    let valid = if biome_gate {
        Some(resolved_biome_ids(assets, &def.biomes)?)
    } else {
        None
    };
    let mut start_rng = LegacyStructureRandom::feature(seed, source[0], source[1]);
    let y = start_height(field(p, "start_height")?, &mut start_rng, min_y, height)?;
    let start = [
        narrow(i64::from(source[0]) * 16)?,
        y,
        narrow(i64::from(source[1]) * 16)?,
    ];
    let aliases = resolve_pool_aliases(assets, structure, seed, start)?;
    let pool = field(p, "start_pool")?
        .as_str()
        .ok_or_else(|| fail("invalid start_pool"))?;
    let anchor = p
        .get("start_jigsaw_name")
        .map(|v| v.as_str().ok_or_else(|| fail("invalid start jigsaw name")))
        .transpose()?;
    let project_surface = match p
        .get("project_start_to_heightmap")
        .and_then(JsonValue::as_str)
    {
        None => false,
        Some("WORLD_SURFACE_WG") => true,
        Some(other) => return Err(fail(format!("unsupported jigsaw root heightmap {other}"))),
    };
    Ok(Some((
        JigsawRootConfig {
            start,
            pool,
            anchor,
            max_depth,
            expansion,
            distance_x,
            distance_y,
            padding_bottom,
            padding_top,
            project_surface,
            valid,
            aliases,
            piece_limit,
            block_only: piece_limit.is_some(),
            random: TemplatePlacementRandom::Legacy {
                state: start_rng.state,
            },
        },
        keep_liquids,
    )))
}
pub(super) struct JigsawRootConfig<'a> {
    pub(super) start: [i32; 3],
    pool: &'a str,
    anchor: Option<&'a str>,
    max_depth: i32,
    expansion: bool,
    pub(super) distance_x: i32,
    pub(super) distance_y: i32,
    pub(super) padding_bottom: i32,
    pub(super) padding_top: i32,
    pub(super) project_surface: bool,
    valid: Option<BTreeSet<String>>,
    aliases: BTreeMap<String, String>,
    piece_limit: Option<usize>,
    block_only: bool,
    random: TemplatePlacementRandom,
}
impl JigsawRootConfig<'_> {
    pub(super) fn outer_bounds(&self, generation_point: [i32; 3]) -> AssetResult<P1Box> {
        let [center_x, center_y, center_z] = generation_point;
        let min_y = crate::types::MIN_Y;
        let height = crate::types::WORLD_HEIGHT as i32;
        P1Box::half_open(
            [
                center_x - self.distance_x,
                (center_y - self.distance_y).max(min_y + self.padding_bottom),
                center_z - self.distance_x,
            ],
            [
                center_x + self.distance_x + 1,
                (center_y + self.distance_y + 1).min(min_y + height - self.padding_top),
                center_z + self.distance_x + 1,
            ],
        )
    }
}
pub(super) struct SelectedJigsawPieces {
    generation_point: [i32; 3],
    bounds: P1Box,
    pieces: Vec<PlannedJigsawPiece>,
}
pub(super) struct SelectedJigsawRoot {
    pub(super) generation_point: [i32; 3],
    pub(super) piece: PlannedJigsawPiece,
}
/// Native JigsawPlacement.addPieces returns a GenerationStub after choosing
/// and validating the root. Its lazy pieces builder always includes the root
/// for depth>0; child expansion is not needed to decide whether the start
/// can exist. Keep this same root selector for locate and full planning.
pub(super) fn select_jigsaw_root(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    config: &mut JigsawRootConfig<'_>,
) -> AssetResult<Option<SelectedJigsawRoot>> {
    let start = config.start;
    let pool = config.pool;
    let anchor = config.anchor;
    let (padding_bottom, padding_top) = (config.padding_bottom, config.padding_top);
    let project_surface = config.project_surface;
    let valid = config.valid.as_ref();
    let aliases = &config.aliases;
    let r = &mut config.random;
    let assets = generator.assets();
    let min_y = crate::types::MIN_Y;
    let height = crate::types::WORLD_HEIGHT as i32;
    let rotation = ROTATIONS[template_random_int(r, 4)? as usize];
    let element = choose_pool_element(assets, pool, aliases, r)?;
    if matches!(element, crate::worldgen::PoolElement::Empty) {
        return Ok(None);
    }
    let anchor = if let Some(id) = anchor {
        let Some(c) = shuffled_connectors(assets, &element, start, rotation, r)?
            .into_iter()
            .find(|c| c.name.as_deref() == Some(id))
        else {
            return Ok(None);
        };
        c.pos
    } else {
        start
    };
    let anchor_offset = subtract_pos(anchor, start)?;
    let mut origin = subtract_pos(start, anchor_offset)?;
    let mut bounds = element_box(assets, &element, origin, rotation)?;
    let max = bounds.max_inclusive();
    let center_x = narrow((i64::from(max[0]) + i64::from(bounds.min[0])) / 2)?;
    let center_z = narrow((i64::from(max[2]) + i64::from(bounds.min[2])) / 2)?;
    let center_height = if project_surface {
        if let Some(valid) = valid {
            // JigsawPlacement.addPieces calls couldStructureExistInColumn
            // with the physical dimension's min/max Y, before adding the
            // configured start height and connector offset. In particular
            // trail_ruins has start_height=-15, not a shifted biome column.
            if !generator.biome_range_can_match(
                center_x,
                center_z,
                min_y,
                min_y + height - 1,
                valid,
            )? {
                return Ok(None);
            }
        }
        narrow(
            i64::from(start[1]) + i64::from(generator.base_world_surface_y(center_x, center_z)?),
        )?
    } else {
        origin[1]
    };
    let root_ground = 1i32;
    let shift = center_height - bounds.min[1] - root_ground;
    origin = add_pos(origin, [0, shift, 0])?;
    bounds = move_box(bounds, [0, shift, 0])?;
    if (padding_bottom != 0 || padding_top != 0)
        && (bounds.min[1] < min_y + padding_bottom
            || bounds.max_exclusive[1] > min_y + height - padding_top)
    {
        return Ok(None);
    }
    let generation_point = [center_x, center_height + anchor_offset[1], center_z];
    if let Some(valid) = valid {
        let biome = generator.sample_biome(
            generation_point[0].div_euclid(4),
            generation_point[1].div_euclid(4),
            generation_point[2].div_euclid(4),
        )?;
        if !valid.contains(biome) {
            return Ok(None);
        }
    }
    Ok(Some(SelectedJigsawRoot {
        generation_point,
        piece: PlannedJigsawPiece {
            element,
            transform: jigsaw_transform(origin, rotation),
            bounds,
            ground_level_delta: root_ground,
            depth: 0,
            junctions: Vec::new(),
        },
    }))
}
pub(super) fn plan_jigsaw_pieces(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    mut config: JigsawRootConfig<'_>,
) -> AssetResult<Option<SelectedJigsawPieces>> {
    let Some(root) = select_jigsaw_root(generator, &mut config)? else {
        return Ok(None);
    };
    let generation_point = root.generation_point;
    let assets = generator.assets();
    let bounds = root.piece.bounds;
    if let Some(budget) = config.piece_limit.filter(|_| config.block_only) {
        // For the legacy block-only command, reject an actually selected root with unsupported
        // native side effects before spending work expanding its children.
        command_blocks_from_jigsaw(
            assets,
            std::slice::from_ref(&root.piece),
            bounds,
            true,
            budget,
        )?;
    }
    let outer = config.outer_bounds(generation_point)?;
    let JigsawRootConfig {
        max_depth,
        expansion,
        aliases,
        piece_limit,
        block_only,
        random: mut r,
        ..
    } = config;
    // Vanilla subtracts the root from the total volume immediately; only
    // candidates are checked against the deflated fit predicate.
    let mut outer_free = JigsawFreeSpace::new(outer);
    let cut = QuarterBox::from_block(bounds, false);
    let mut free = Vec::new();
    for b in outer_free.free.drain(..) {
        b.subtract(cut, &mut free);
    }
    outer_free.free = free;
    let mut forest = JigsawCollisionForest {
        free: vec![outer_free],
        pieces: vec![JigsawSpacePiece {
            bounds,
            scope: 0,
            internal: None,
        }],
    };
    let mut pieces = vec![root.piece];
    let mut queue: BTreeMap<i32, std::collections::VecDeque<usize>> = BTreeMap::new();
    queue.entry(0).or_default().push_back(0);
    let mut surface_cache = BTreeMap::<[i32; 2], i32>::new();
    let mut surface = |x: i32, z: i32| -> AssetResult<i32> {
        let key = [x, z];
        if let Some(&y) = surface_cache.get(&key) {
            return Ok(y);
        }
        let y = generator.base_world_surface_y(x, z)?;
        surface_cache.insert(key, y);
        Ok(y)
    };
    while let Some((&priority, _)) = queue.last_key_value() {
        let q = queue
            .get_mut(&priority)
            .ok_or_else(|| fail("invalid jigsaw priority queue"))?;
        let index = q
            .pop_front()
            .ok_or_else(|| fail("empty jigsaw priority queue"))?;
        if q.is_empty() {
            queue.remove(&priority);
        }
        let parent = pieces[index].clone();
        let parent_projection = projection_of(&parent.element)?;
        let rigid_parent = parent_projection == crate::worldgen::PoolProjection::Rigid;
        let parent_y = parent.bounds.min[1];
        let connectors = shuffled_connectors(
            assets,
            &parent.element,
            parent.transform.origin,
            parent.transform.rotation,
            &mut r,
        )?;
        for connector in connectors {
            let direction = connector.front.delta();
            let target = add_pos(connector.pos, direction)?;
            let parent_connector_y = connector.pos[1] - parent_y;
            let id = alias_id(&aliases, &connector.pool);
            let Some(pool) = assets.pools.get(id) else {
                continue;
            };
            if pool.elements.is_empty() && id != "minecraft:empty" {
                continue;
            }
            let Some(fallback) = assets.pools.get(&pool.fallback) else {
                continue;
            };
            if fallback.elements.is_empty() && pool.fallback != "minecraft:empty" {
                continue;
            }
            let mut candidates = if parent.depth == max_depth {
                Vec::new()
            } else {
                shuffled_pool_elements(assets, id, &BTreeMap::new(), &mut r)?
            };
            candidates.extend(shuffled_pool_elements(
                assets,
                &pool.fallback,
                &BTreeMap::new(),
                &mut r,
            )?);
            let mut first_height = None;
            'candidates: for candidate in candidates {
                if matches!(candidate, crate::worldgen::PoolElement::Empty) {
                    break;
                }
                let child_projection = projection_of(&candidate)?;
                let rigid_child = child_projection == crate::worldgen::PoolProjection::Rigid;
                let mut rotations = ROTATIONS;
                shuffled(&mut rotations, &mut r)?;
                for rotation in rotations {
                    let child_connectors =
                        shuffled_connectors(assets, &candidate, [0; 3], rotation, &mut r)?;
                    let zero_bounds = element_box(assets, &candidate, [0; 3], rotation)?;
                    let span = expansion_span(
                        assets,
                        &aliases,
                        zero_bounds,
                        &child_connectors,
                        expansion,
                    )?;
                    for child in child_connectors {
                        if !connector.can_attach(&child) {
                            continue;
                        }
                        let mut origin = subtract_pos(target, child.pos)?;
                        let mut child_bounds = element_box(assets, &candidate, origin, rotation)?;
                        let dy = parent_connector_y - child.pos[1] + direction[1];
                        let desired_y = if rigid_parent && rigid_child {
                            parent_y + dy
                        } else {
                            let y = match first_height {
                                Some(y) => y,
                                None => {
                                    let y = surface(connector.pos[0], connector.pos[2])?;
                                    first_height = Some(y);
                                    y
                                }
                            };
                            y - child.pos[1]
                        };
                        let shift = desired_y - child_bounds.min[1];
                        origin = add_pos(origin, [0, shift, 0])?;
                        child_bounds = move_box(child_bounds, [0, shift, 0])?;
                        if span > 0 {
                            let extent = (span + 1)
                                .max(child_bounds.max_exclusive[1] - 1 - child_bounds.min[1]);
                            child_bounds.max_exclusive[1] = child_bounds.min[1] + extent + 1;
                        }
                        let Some(child_index) =
                            forest.reserve_child(index, target, child_bounds)?
                        else {
                            continue;
                        };
                        require(
                            child_index == pieces.len(),
                            "jigsaw piece/collision order mismatch",
                        )?;
                        let child_ground = if rigid_child {
                            parent.ground_level_delta - dy
                        } else {
                            1
                        };
                        let junction_y = if rigid_parent {
                            parent_y + parent_connector_y
                        } else if rigid_child {
                            desired_y + child.pos[1]
                        } else {
                            let y = match first_height {
                                Some(y) => y,
                                None => surface(connector.pos[0], connector.pos[2])?,
                            };
                            y + dy / 2
                        };
                        pieces[index].junctions.push(PlannedJigsawJunction {
                            beard: BeardJunction {
                                source_x: target[0],
                                source_ground_y: junction_y - parent_connector_y
                                    + parent.ground_level_delta,
                                source_z: target[2],
                            },
                            delta_y: dy,
                            destination_projection: child_projection,
                        });
                        let child_junction = PlannedJigsawJunction {
                            beard: BeardJunction {
                                source_x: connector.pos[0],
                                source_ground_y: junction_y - child.pos[1] + child_ground,
                                source_z: connector.pos[2],
                            },
                            delta_y: -dy,
                            destination_projection: parent_projection,
                        };
                        let depth = parent.depth + 1;
                        if piece_limit.is_some_and(|limit| pieces.len() >= limit) {
                            return Err(fail(
                                "Jigsaw piece count exceeds bounded live placement budget",
                            ));
                        }
                        let selected = PlannedJigsawPiece {
                            element: candidate,
                            transform: jigsaw_transform(origin, rotation),
                            bounds: child_bounds,
                            ground_level_delta: child_ground,
                            depth,
                            junctions: vec![child_junction],
                        };
                        if let Some(budget) = piece_limit.filter(|_| block_only) {
                            command_blocks_from_jigsaw(
                                assets,
                                std::slice::from_ref(&selected),
                                child_bounds,
                                true,
                                budget,
                            )?;
                        }
                        pieces.push(selected);
                        if depth <= max_depth {
                            queue
                                .entry(connector.placement_priority)
                                .or_default()
                                .push_back(child_index);
                        }
                        break 'candidates;
                    }
                }
            }
        }
    }
    let actual_bounds = pieces
        .iter()
        .fold(bounds, |acc, p| union_box(acc, p.bounds));
    Ok(Some(SelectedJigsawPieces {
        generation_point,
        bounds: actual_bounds,
        pieces,
    }))
}

/// Native command preparation deliberately supports only selected rigid
/// template pieces whose exact processor lists are empty/no-op and whose
/// outputs do not require BE/entity/feature/marker publication. This is an
/// actual planner-to-block route, not success for skipped sidecar behavior.
#[derive(Debug)]
pub struct CommandStructureBlocks {
    pub bounds: P1Box,
    pub keep_liquids: bool,
    pub blocks: Vec<PreparedTemplateBlock>,
}
pub(super) fn command_blocks_from_jigsaw(
    assets: &WorldgenAssets,
    pieces: &[PlannedJigsawPiece],
    bounds: P1Box,
    keep_liquids: bool,
    budget: usize,
) -> AssetResult<CommandStructureBlocks> {
    use crate::worldgen::{PoolElement, PoolProjection, ProcessorBinding};
    fn collect(
        assets: &WorldgenAssets,
        element: &PoolElement,
        transform: TemplateTransform,
        inherited: Option<PoolProjection>,
        out: &mut Vec<PreparedTemplateBlock>,
        seen: &mut BTreeSet<[i32; 3]>,
        budget: usize,
    ) -> AssetResult<()> {
        match element {
            PoolElement::Empty => Ok(()),
            PoolElement::Feature { .. } => {
                Err(fail("live jigsaw placed-feature resume owner unavailable"))
            }
            PoolElement::List {
                elements,
                projection,
            } => {
                let proj = inherited.unwrap_or(*projection);
                for child in elements {
                    collect(assets, child, transform, Some(proj), out, seen, budget)?;
                }
                Ok(())
            }
            PoolElement::Single {
                legacy,
                location,
                processors,
                projection,
            } => {
                require(
                    inherited.unwrap_or(*projection) == PoolProjection::Rigid,
                    "live jigsaw terrain-matching projection requires a native processor owner",
                )?;
                let list = match processors {
                    ProcessorBinding::Reference(key) => assets
                        .processors
                        .get(key)
                        .ok_or_else(|| fail("missing official processor list"))?,
                    ProcessorBinding::Inline(list) => list,
                };
                require(
                    list.processors.iter().all(|p| p.kind == "minecraft:nop"),
                    "live jigsaw processor list requires a native processed-region owner",
                )?;
                let template = assets.templates.get(location)?;
                let palette = LegacyStructureRandom::seeded(block_position_seed(transform.origin))
                    .int(narrow(template.palettes.len() as i64)?)?
                    as usize;
                let g = prepare_template_geometry(
                    assets,
                    location,
                    palette,
                    transform,
                    if *legacy {
                        TemplateGeometryMode::LegacySingle
                    } else {
                        TemplateGeometryMode::Single
                    },
                    false,
                )?;
                require(
                    g.entities.is_empty()
                        && g.data_markers.is_empty()
                        && g.blocks.iter().all(|b| b.nbt.is_none()),
                    "jigsaw selected payload requires native BE/entity/marker owner",
                )?;
                for b in g.blocks {
                    require(
                        !assets.templates.has_observed_native_payload(b.state)?,
                        "jigsaw final state has an observed native block-entity owner",
                    )?;
                    require(
                        seen.insert(b.position),
                        "overlapping live jigsaw writes require transactional ordered processing",
                    )?;
                    require(
                        out.len() < budget,
                        "jigsaw block writes exceed synchronous edit budget",
                    )?;
                    out.push(b);
                }
                Ok(())
            }
        }
    }
    require(!pieces.is_empty(), "empty jigsaw start")?;
    let mut blocks = Vec::new();
    let mut seen = BTreeSet::new();
    for p in pieces {
        collect(
            assets,
            &p.element,
            p.transform,
            None,
            &mut blocks,
            &mut seen,
            budget,
        )?;
    }
    Ok(CommandStructureBlocks {
        bounds,
        keep_liquids,
        blocks,
    })
}

/// PlaceCommand.placeStructure calls Structure.generate with an always-true
/// biome predicate, keeping the pinned selected structure's own start logic.
pub fn plan_overworld_command_structure(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    source: [i32; 2],
    budget: usize,
) -> AssetResult<CommandStructureBlocks> {
    let def = generator
        .assets()
        .structures
        .get(structure)
        .ok_or_else(|| fail("unknown official structure"))?;
    require(
        def.kind == "minecraft:jigsaw",
        "specialized live structure placement needs native sidecar/processor owner",
    )?;
    let p =
        plan_overworld_jigsaw_start_with_gate(generator, structure, source, false, Some(budget))?
            .ok_or_else(|| fail("structure start generation failed"))?;
    command_blocks_from_jigsaw(
        generator.assets(),
        &p.pieces,
        p.actual_bounds,
        p.keep_liquids,
        budget,
    )
}

/// JigsawPlacement.generateJigsaw's pinned command context: feature-seeded
/// generation context, supplied connector and position, no projection or
/// aliases, expansion disabled, distance 128, zero padding, default liquids.
/// MC 26.3 generateJigsaw constructs MaxDistance(128), setting both axes.
pub(super) fn overworld_command_jigsaw_config<'a>(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    pool: &'a str,
    target: &'a str,
    start: [i32; 3],
    depth: i32,
    budget: usize,
) -> AssetResult<JigsawRootConfig<'a>> {
    require(
        (1..=20).contains(&depth),
        "jigsaw depth outside pinned command bounds",
    )?;
    require(
        generator.assets().pools.contains_key(pool),
        "unknown official jigsaw pool",
    )?;
    let source = [start[0].div_euclid(16), start[2].div_euclid(16)];
    let rng = LegacyStructureRandom::feature(generator.seed(), source[0], source[1]);
    Ok(JigsawRootConfig {
        start,
        pool,
        anchor: Some(target),
        max_depth: depth,
        expansion: false,
        distance_x: 128,
        distance_y: 128,
        padding_bottom: 0,
        padding_top: 0,
        project_surface: false,
        valid: None,
        aliases: BTreeMap::new(),
        piece_limit: Some(budget),
        block_only: true,
        random: TemplatePlacementRandom::Legacy { state: rng.state },
    })
}
pub fn plan_overworld_command_jigsaw(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    pool: &str,
    target: &str,
    start: [i32; 3],
    depth: i32,
    budget: usize,
) -> AssetResult<CommandStructureBlocks> {
    let config = overworld_command_jigsaw_config(generator, pool, target, start, depth, budget)?;
    let p = plan_jigsaw_pieces(generator, config)?
        .ok_or_else(|| fail("jigsaw selected start or connector unavailable"))?;
    command_blocks_from_jigsaw(generator.assets(), &p.pieces, p.bounds, true, budget)
}

/// A selected Overworld command start before native side effects are
/// committed. The old block-only adapter is intentionally not widened:
/// its runtime consumer cannot publish BE/entity/loot/feature sidecars.
/// A native caller must choose the appropriate prepared stage and reconcile
/// each real native result before asking for the next stage.
#[derive(Debug)]
pub enum NativeOverworldStart {
    Jigsaw {
        start: PlannedJigsawStart,
        seed: i64,
    },
    Large(crate::worldgen_large_structures::LargeStructurePlacementPlan),
    BuriedTreasure {
        source_chunk: [i32; 2],
    },
    Template(NativeSpecializedTemplateStart),
    EndCity(crate::worldgen_dims_structures::EndCityStart),
}
/// Specialized starts sharing the same actual heightmap-adjusted template
/// preparation contract. Other native starts have different owner APIs and
/// cannot enter this typed projection stage.
#[derive(Debug)]
pub enum NativeSpecializedTemplateStart {
    Igloo(crate::worldgen_dims_structures::IglooStart),
    Shipwreck(crate::worldgen_dims_structures::ShipwreckStart),
}

/// Actual PlaceCommand structure.generate selection with the command's
/// always-true biome predicate. Generator terrain constraints still apply.
/// No calls to native publication are invented by selecting a start.
pub fn select_native_overworld_start(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    source: [i32; 2],
    max_pieces: usize,
) -> AssetResult<NativeOverworldStart> {
    use crate::worldgen_dims_structures as dims;
    use crate::worldgen_large_structures as large;
    require(max_pieces > 0, "native structure piece budget is zero")?;
    let assets = generator.assets();
    let seed = generator.seed();
    let [cx, cz] = source;
    let def = assets
        .structures
        .get(structure)
        .ok_or_else(|| fail("unknown official structure"))?;
    let settings = assets
        .noise_settings
        .get("minecraft:overworld")
        .ok_or_else(|| fail("missing Overworld generator settings"))?;
    let map_error = |e: dims::DimensionStructureError| fail(e.to_string());
    let selected = match def.kind.as_str() {
        "minecraft:jigsaw" => {
            let Some((mut config, keep_liquids)) =
                overworld_jigsaw_config(generator, structure, source, false, Some(max_pieces))?
            else {
                return Err(fail("selected native Jigsaw root unavailable"));
            };
            // Keep the actual piece cap; don't run the old block-only
            // gate on each selected leaf when the native consumer needs
            // full structured geometry instead of a bare state vector.
            config.block_only = false;
            let planned = plan_jigsaw_pieces(generator, config)?
                .ok_or_else(|| fail("selected native Jigsaw start unavailable"))?;
            let adaptation = TerrainAdaptation::for_structure(assets, structure)?;
            let reference_bounds = if adaptation == TerrainAdaptation::None {
                planned.bounds
            } else {
                inflated_box(planned.bounds, 12)?
            };
            NativeOverworldStart::Jigsaw {
                seed,
                start: PlannedJigsawStart {
                    structure: structure.to_owned(),
                    source_chunk: source,
                    generation_point: planned.generation_point,
                    pieces: planned.pieces,
                    actual_bounds: planned.bounds,
                    reference_bounds,
                    adaptation,
                    keep_liquids,
                },
            }
        }
        "minecraft:buried_treasure" => NativeOverworldStart::BuriedTreasure {
            source_chunk: source,
        },
        "minecraft:igloo" => NativeOverworldStart::Template(NativeSpecializedTemplateStart::Igloo(
            dims::IglooStart::selected_start(assets, seed, cx, cz).map_err(map_error)?,
        )),
        "minecraft:shipwreck" => {
            let beached = field(&def.parameters, "is_beached")?
                .as_bool()
                .ok_or_else(|| fail("invalid shipwreck beached selector"))?;
            NativeOverworldStart::Template(NativeSpecializedTemplateStart::Shipwreck(
                dims::ShipwreckStart::selected_start(assets, seed, cx, cz, beached)
                    .map_err(map_error)?,
            ))
        }
        "minecraft:end_city" => NativeOverworldStart::EndCity(
            dims::EndCityStart::selected_start(
                assets,
                seed,
                cx,
                cz,
                true,
                |x, z| Ok(generator.base_world_surface_y(x, z)? - 1),
                |_| Ok(true),
            )
            .map_err(map_error)?
            .ok_or_else(|| fail("End city terrain generation point unavailable"))?,
        ),
        "minecraft:fortress" => {
            NativeOverworldStart::Large(large::generate_nether_fortress(assets, seed, cx, cz)?)
        }
        "minecraft:stronghold" => NativeOverworldStart::Large(
            large::generate_stronghold_topology(seed, cx, cz, settings.sea_level, settings.min_y)?
                .into_placement_plan(assets)?,
        ),
        "minecraft:mineshaft" => {
            let kind = match field(&def.parameters, "mineshaft_type")?.as_str() {
                Some("normal") => large::MineshaftType::Normal,
                Some("mesa") => large::MineshaftType::Mesa,
                _ => return Err(fail("unknown official mineshaft type")),
            };
            NativeOverworldStart::Large(
                large::generate_mineshaft_topology(
                    seed,
                    cx,
                    cz,
                    kind,
                    settings.sea_level,
                    settings.min_y,
                    |x, z| generator.base_world_surface_y(x, z),
                )?
                .into_placement_plan(assets)?,
            )
        }
        "minecraft:ocean_monument" => {
            let [x, z] = [
                narrow(i64::from(cx) * 16 + 9)?,
                narrow(i64::from(cz) * 16 + 9)?,
            ];
            let surrounding = assets
                .biome_tags
                .get("minecraft:required_ocean_monument_surrounding")
                .ok_or_else(|| fail("missing monument surrounding biome tag"))?;
            // Monument's required surrounding biomes are independent of the
            // command's final always-true structure-biome predicate.
            require(
                generator.biomes_within_all([x, settings.sea_level, z], 29, surrounding)?,
                "monument surrounding biome requirement not met",
            )?;
            NativeOverworldStart::Large(
                large::generate_ocean_monument_topology(seed, cx, cz)?
                    .into_placement_plan(assets)?,
            )
        }
        "minecraft:woodland_mansion" => {
            let [x, z] = [
                narrow(i64::from(cx) * 16 + 7)?,
                narrow(i64::from(cz) * 16 + 7)?,
            ];
            let (dx, dz) =
                match ROTATIONS[LegacyStructureRandom::feature(seed, cx, cz).int(4)? as usize] {
                    BlockRotation::None => (5, 5),
                    BlockRotation::Clockwise90 => (-5, 5),
                    BlockRotation::Clockwise180 => (-5, -5),
                    BlockRotation::Counterclockwise90 => (5, -5),
                };
            let mut y = i32::MAX;
            for (xx, zz) in [(x, z), (x + dx, z), (x, z + dz), (x + dx, z + dz)] {
                y = y.min(generator.base_world_surface_y(xx, zz)? - 1);
            }
            require(y >= 60, "mansion terrain generation point unavailable")?;
            NativeOverworldStart::Large(large::generate_woodland_mansion(assets, seed, cx, cz, y)?)
        }
        // More specialized starts still need their exact native terrain,
        // cold-biome, feature and ordered loot/entity-capable generation
        // owners. Selection must not manufacture a successful empty start.
        _ => {
            return Err(fail(format!(
                "native structured selection unavailable for {structure} ({})",
                def.kind
            )));
        }
    };
    let count = match &selected {
        NativeOverworldStart::Jigsaw { start, .. } => start.pieces.len(),
        NativeOverworldStart::Large(p) => p.pieces.len(),
        NativeOverworldStart::EndCity(p) => p.pieces.len(),
        NativeOverworldStart::Template(NativeSpecializedTemplateStart::Igloo(p)) => {
            p.basement_units().map_or(1, |n| n as usize + 1)
        }
        NativeOverworldStart::Template(NativeSpecializedTemplateStart::Shipwreck(_)) => 1,
        NativeOverworldStart::BuriedTreasure { .. } => 1,
    };
    require(
        count > 0 && count <= max_pieces,
        "native selected structure exceeds piece budget",
    )?;
    Ok(selected)
}

#[derive(Debug, Clone)]
pub(super) enum NativeJigsawLeaf {
    Template {
        legacy: bool,
        location: String,
        processors: crate::worldgen::ProcessorBinding,
        projection: crate::worldgen::PoolProjection,
        transform: TemplateTransform,
    },
    Feature {
        feature: String,
        transform: TemplateTransform,
    },
}
pub(super) fn append_native_jigsaw_leaves(
    out: &mut Vec<NativeJigsawLeaf>,
    element: &crate::worldgen::PoolElement,
    transform: TemplateTransform,
    inherited: Option<crate::worldgen::PoolProjection>,
) {
    use crate::worldgen::PoolElement;
    match element {
        PoolElement::Empty => {}
        PoolElement::List {
            elements,
            projection,
        } => {
            for child in elements {
                append_native_jigsaw_leaves(
                    out,
                    child,
                    transform,
                    Some(inherited.unwrap_or(*projection)),
                );
            }
        }
        PoolElement::Single {
            legacy,
            location,
            processors,
            projection,
        } => out.push(NativeJigsawLeaf::Template {
            legacy: *legacy,
            location: location.clone(),
            processors: processors.clone(),
            projection: inherited.unwrap_or(*projection),
            transform,
        }),
        PoolElement::Feature { feature, .. } => out.push(NativeJigsawLeaf::Feature {
            feature: feature.clone(),
            transform,
        }),
    }
}
/// An ordered per-chunk sequence of exact selected Jigsaw leaves. Lists
/// preserve their inherited projection and order; a feature is a native
/// effect step, never replaced with a block. The caller supplies the real
/// refreshed preimage and decoration RNG at each next step.
#[derive(Debug)]
pub struct NativeJigsawChunkPlan {
    pub(super) target: [i32; 2],
    pub(super) reference: [i32; 3],
    pub(super) seed: i64,
    pub(super) keep_liquids: bool,
    pub(super) leaves: Vec<NativeJigsawLeaf>,
}
#[derive(Debug)]
pub enum NativeJigsawChunkStep {
    /// Concrete processed, clipped postimage and native sidecars. The raw
    /// NBT is not stamped with a guessed loot seed: actual BE creation and
    /// RandomizableContainer acceptance determine that draw during native
    /// publication. Reconcile these writes/entities/markers in order first.
    Template {
        overlay: Box<GeometryOverlay>,
        next_step: usize,
    },
    /// Caller runs the actual configured feature using the genuine RNG and
    /// updates the preimage/RNG before next_step; do not skip it.
    Feature {
        intent: DeferredPoolFeature,
        next_step: usize,
    },
}
impl NativeOverworldStart {
    pub fn jigsaw_chunk_plan(&self, target: [i32; 2]) -> AssetResult<NativeJigsawChunkPlan> {
        let Self::Jigsaw { start, seed } = self else {
            return Err(fail("selected start is not Jigsaw"));
        };
        let root = start
            .pieces
            .first()
            .ok_or_else(|| fail("empty selected Jigsaw"))?;
        let reference = [
            root.bounds.min[0] + (root.bounds.max_exclusive[0] - root.bounds.min[0]) / 2,
            root.bounds.min[1],
            root.bounds.min[2] + (root.bounds.max_exclusive[2] - root.bounds.min[2]) / 2,
        ];
        let x = narrow(i64::from(target[0]) * 16)?;
        let z = narrow(i64::from(target[1]) * 16)?;
        // PlaceCommand.lambda$placeStructure$1 uses the full live height
        // range, distinct from ChunkGenerator.getWritableArea's bottom exclusion.
        let clip = P1Box::half_open(
            [x, crate::types::MIN_Y, z],
            [
                narrow(i64::from(x) + 16)?,
                crate::types::MAX_Y_EXCLUSIVE,
                narrow(i64::from(z) + 16)?,
            ],
        )?;
        let mut leaves = Vec::new();
        for piece in &start.pieces {
            if clip.intersection(piece.bounds).is_some() {
                append_native_jigsaw_leaves(&mut leaves, &piece.element, piece.transform, None);
            }
        }
        Ok(NativeJigsawChunkPlan {
            target,
            reference,
            seed: *seed,
            keep_liquids: start.keep_liquids,
            leaves,
        })
    }
}
impl NativeSpecializedTemplateStart {
    /// Prepare true specialized template/marker projection from the actual
    /// selected igloo/shipwreck start and caller's loaded region heightmap.
    /// The caller must consume loot/entity/snow intents in native order.
    /// This is not a successful native command receipt.
    pub fn specialized_template_chunk(
        &self,
        assets: &WorldgenAssets,
        region: &GeneratedStructureRegion,
        target: [i32; 2],
        random: &mut TemplatePlacementRandom,
    ) -> AssetResult<Vec<crate::worldgen_dims_structures::ProcessedTemplatePiece>> {
        use crate::worldgen_dims_structures as dims;
        let map_error = |e: dims::DimensionStructureError| fail(e.to_string());
        let clip = dims::ChunkClip::new(
            target[0],
            target[1],
            crate::types::MIN_Y,
            crate::types::MAX_Y_EXCLUSIVE,
        )
        .map_err(map_error)?;
        region.chunk_at(
            narrow(i64::from(target[0]) * 16)?,
            narrow(i64::from(target[1]) * 16)?,
        )?;
        let height = |kind: dims::StructureHeightmap, x, z| -> dims::GenerationResult<i32> {
            let map = match kind {
                dims::StructureHeightmap::WorldSurfaceWg => "WORLD_SURFACE_WG",
                dims::StructureHeightmap::OceanFloorWg => "OCEAN_FLOOR_WG",
                dims::StructureHeightmap::MotionBlockingNoLeaves => "MOTION_BLOCKING_NO_LEAVES",
            };
            Ok(region.heightmap(map, x, z)?)
        };
        match self {
            Self::Igloo(start) => start
                .adjust_pieces(assets, height)
                .map_err(map_error)?
                .into_iter()
                .map(|p| dims::plan_igloo_piece_chunk(assets, p, clip).map_err(map_error))
                .collect(),
            Self::Shipwreck(start) => {
                let piece = start
                    .adjust_piece(
                        assets,
                        height,
                        || Ok(template_random_int(random, 3)? as u32),
                    )
                    .map_err(map_error)?;
                Ok(vec![
                    dims::plan_shipwreck_piece_chunk(assets, piece, clip).map_err(map_error)?,
                ])
            }
        }
    }
}
impl NativeOverworldStart {
    /// Actual End-city selected piece projection, keeping the native
    /// spawnability decision external; never substitute a permissive test.
    pub fn end_city_piece_chunk(
        &self,
        assets: &WorldgenAssets,
        piece_index: usize,
        target: [i32; 2],
        spawnable: impl FnMut([i32; 3]) -> crate::worldgen_dims_structures::GenerationResult<bool>,
    ) -> AssetResult<crate::worldgen_dims_structures::EndCityChunkProjection> {
        use crate::worldgen_dims_structures as dims;
        let Self::EndCity(start) = self else {
            return Err(fail("selected start is not End city"));
        };
        let p = start
            .pieces
            .get(piece_index)
            .ok_or_else(|| fail("End city selected piece index out of bounds"))?;
        let clip = dims::ChunkClip::new(
            target[0],
            target[1],
            crate::types::MIN_Y,
            crate::types::MAX_Y_EXCLUSIVE,
        )
        .map_err(|e| fail(e.to_string()))?;
        dims::plan_end_city_piece_chunk(assets, p, clip, spawnable).map_err(|e| fail(e.to_string()))
    }

    /// Exact buried treasure ground scan and chest intent. No fabricated
    /// BlockEntity or LootTableSeed: native creation must resolve the intent.
    pub fn buried_treasure_chunk(
        &self,
        assets: &WorldgenAssets,
        region: &GeneratedStructureRegion,
        target: [i32; 2],
    ) -> AssetResult<Option<crate::worldgen_dims_structures::BuriedTreasurePlan>> {
        use crate::worldgen_dims_structures as dims;
        let Self::BuriedTreasure { source_chunk } = self else {
            return Err(fail("selected start is not buried treasure"));
        };
        if &target != source_chunk {
            return Ok(None);
        }
        let [x, z] = [
            narrow(i64::from(target[0]) * 16 + 9)?,
            narrow(i64::from(target[1]) * 16 + 9)?,
        ];
        let floor = region.heightmap("OCEAN_FLOOR_WG", x, z)?;
        let clip = dims::ChunkClip::new(
            target[0],
            target[1],
            crate::types::MIN_Y,
            crate::types::MAX_Y_EXCLUSIVE,
        )
        .map_err(|e| fail(e.to_string()))?;
        dims::plan_buried_treasure(assets, clip, floor, |p| {
            let state = region.state_at(p)?;
            let facts =
                crate::block_props::official_26_3::official_block_props_26_3(state as usize)
                    .ok_or_else(|| fail("missing official solid render for buried treasure"))?;
            Ok(dims::StructureTerrainBlock {
                state,
                solid_render: facts.is_solid_render(),
            })
        })
        .map_err(|e| fail(e.to_string()))
    }
}
impl NativeJigsawChunkPlan {
    pub fn step_count(&self) -> usize {
        self.leaves.len()
    }
    /// Only prepare this ordered native step. The future live owner must
    /// actually publish it and then supply updated region/RNG for next_step.
    /// A missing chunk/shape or unsupported leaf fails closed. This never
    /// generates a fake placement receipt or drops conditional sidecars.
    pub fn prepare_step(
        &self,
        assets: &WorldgenAssets,
        region: &GeneratedStructureRegion,
        step: usize,
        random: &TemplatePlacementRandom,
        full_shape: Option<&dyn Fn([i32; 3], u32) -> AssetResult<bool>>,
    ) -> AssetResult<Option<NativeJigsawChunkStep>> {
        if step == self.leaves.len() {
            return Ok(None);
        }
        let leaf = self
            .leaves
            .get(step)
            .ok_or_else(|| fail("native Jigsaw step outside ordered plan"))?;
        let [cx, cz] = self.target;
        let chunk = region.chunk_at(narrow(i64::from(cx) * 16)?, narrow(i64::from(cz) * 16)?)?;
        match leaf {
            NativeJigsawLeaf::Template {
                legacy,
                location,
                processors,
                projection,
                transform,
            } => {
                let clipped = raw_processed_template(
                    assets,
                    region,
                    RawTemplateInput {
                        location,
                        legacy: *legacy,
                        processors,
                        projection: *projection,
                        transform: *transform,
                        reference: self.reference,
                        cx,
                        cz,
                        seed: self.seed,
                        keep_jigsaws: false,
                        command_clip: true,
                        full_shape,
                    },
                )?;
                let overlay =
                    clipped.overlay_geometry_only(assets, chunk.clone(), self.keep_liquids)?;
                Ok(Some(NativeJigsawChunkStep::Template {
                    overlay: Box::new(overlay),
                    next_step: step + 1,
                }))
            }
            NativeJigsawLeaf::Feature { feature, transform } => {
                require(
                    assets
                        .registries
                        .get("placed_feature")
                        .is_some_and(|entries| entries.contains_key(feature)),
                    "unknown native placed feature",
                )?;
                Ok(Some(NativeJigsawChunkStep::Feature {
                    intent: DeferredPoolFeature {
                        feature: feature.clone(),
                        position: transform.origin,
                        target_chunk: self.target,
                        random_at_deferred: random.clone(),
                    },
                    next_step: step + 1,
                }))
            }
        }
    }
}

/// Run the actual MC 26.3 generation-point and selected-piece authority
/// for the supported Overworld specializations. This does not place their
/// blocks or claim worldgen publication. An unsupported native start is
/// an error, never a silently failed weighted member.
pub(super) fn admits_overworld_structure_start(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    id: &str,
    source: [i32; 2],
    valid: &BTreeSet<String>,
    portal_columns: &std::cell::RefCell<BTreeMap<[i32; 2], Vec<u32>>>,
) -> AssetResult<bool> {
    use crate::worldgen_dims_structures as dims;
    use crate::worldgen_large_structures as large;
    let assets = generator.assets();
    let def = assets
        .structures
        .get(id)
        .ok_or_else(|| fail("unknown official structure"))?;
    let at_biome = |p: [i32; 3]| -> AssetResult<bool> {
        let [x, y, z] = p.map(|v| v.div_euclid(4));
        Ok(valid.contains(generator.sample_biome(x, y, z)?))
    };
    let seed = generator.seed();
    let [cx, cz] = source;
    let x = narrow(i64::from(cx) * 16)?;
    let z = narrow(i64::from(cz) * 16)?;
    let settings = assets
        .noise_settings
        .get("minecraft:overworld")
        .ok_or_else(|| fail("missing Overworld generator settings"))?;
    let surface =
        |x: i32, z: i32| -> AssetResult<i32> { Ok(generator.base_world_surface_y(x, z)? - 1) };
    let dims_surface = |x, z| surface(x, z).map_err(dims::DimensionStructureError::from);
    let map_error = |e: dims::DimensionStructureError| fail(e.to_string());
    match def.kind.as_str() {
        "minecraft:jigsaw" => {
            let Some((mut config, _)) =
                overworld_jigsaw_config(generator, id, source, false, None)?
            else {
                return Ok(false);
            };
            config.valid = Some(valid.clone());
            return Ok(select_jigsaw_root(generator, &mut config)?.is_some());
        }
        "minecraft:stronghold" => {
            // StrongholdStructure.GenerationStub is exactly ChunkPos.getWorldPosition,
            // not the relocated room's below-ground minimum corner.
            if !at_biome([x, 0, z])? {
                return Ok(false);
            }
            return Ok(!large::generate_stronghold_topology(
                seed,
                cx,
                cz,
                settings.sea_level,
                settings.min_y,
            )?
            .pieces
            .is_empty());
        }
        "minecraft:mineshaft" => {
            let kind = match field(&def.parameters, "mineshaft_type")?.as_str() {
                Some("normal") => large::MineshaftType::Normal,
                Some("mesa") => large::MineshaftType::Mesa,
                _ => return Err(fail("unknown official mineshaft type")),
            };
            let topology = large::generate_mineshaft_topology(
                seed,
                cx,
                cz,
                kind,
                settings.sea_level,
                settings.min_y,
                |x, z| generator.base_world_surface_y(x, z),
            )?;
            return Ok(
                !topology.pieces.is_empty() && at_biome([x + 8, 50 + topology.vertical_offset, z])?
            );
        }
        "minecraft:ruined_portal" => {
            // Reuse native portal setup/template/rotation/height choice.
            // ColdEnoughToSnow affects postprocess properties, not whether
            // the selected generation point is a valid locate start.
            // All weighted portal variants use the same actual generator's
            // base noise columns; reuse them within this candidate chunk.
            // No cached biome admission or structure result is fabricated.
            let opaque = |map: dims::StructureHeightmap, state: u32| -> AssetResult<bool> {
                let facts = crate::block_props::official_block_physics_26_3(state)
                    .ok_or_else(|| fail("unknown base portal block physics"))?;
                Ok(match map {
                    dims::StructureHeightmap::WorldSurfaceWg => facts.is_world_surface(),
                    dims::StructureHeightmap::OceanFloorWg => facts.is_ocean_floor(),
                    dims::StructureHeightmap::MotionBlockingNoLeaves => {
                        facts.is_motion_blocking_no_leaves()
                    }
                })
            };
            let point = dims::RuinedPortalStart::selected_generation_point(
                assets,
                id,
                dims::RuinedPortalSelection {
                    seed,
                    chunk: [cx, cz],
                    min_y: crate::types::MIN_Y,
                    max_y_exclusive: crate::types::MAX_Y_EXCLUSIVE,
                },
                |map, x, z| {
                    let mut cache = portal_columns.borrow_mut();
                    if let std::collections::btree_map::Entry::Vacant(e) = cache.entry([x, z]) {
                        e.insert(generator.base_noise_column(x, z)?);
                    }
                    let row = cache
                        .get(&[x, z])
                        .ok_or_else(|| fail("missing portal height column"))?;
                    for (i, state) in row.iter().enumerate().rev() {
                        if opaque(map, *state)? {
                            return Ok(crate::types::MIN_Y + i as i32 + 1);
                        }
                    }
                    Ok(crate::types::MIN_Y)
                },
                |map, [x, y, z]| {
                    if !(crate::types::MIN_Y..crate::types::MAX_Y_EXCLUSIVE).contains(&y) {
                        return Ok(false);
                    }
                    let mut cache = portal_columns.borrow_mut();
                    if let std::collections::btree_map::Entry::Vacant(e) = cache.entry([x, z]) {
                        e.insert(generator.base_noise_column(x, z)?);
                    }
                    let row = cache
                        .get(&[x, z])
                        .ok_or_else(|| fail("missing portal opacity column"))?;
                    Ok(opaque(map, row[(y - crate::types::MIN_Y) as usize])?)
                },
                |p| Ok(at_biome(p)?),
            )
            .map_err(map_error)?;
            return Ok(point.is_some());
        }
        "minecraft:woodland_mansion" => {
            let (x7, z7) = (x + 7, z + 7);
            if !generator.biome_column_can_match(x7, z7, valid)? {
                return Ok(false);
            }
            let rotation = ROTATIONS[LegacyStructureRandom::feature(seed, cx, cz).int(4)? as usize];
            let (dx, dz) = match rotation {
                BlockRotation::None => (5, 5),
                BlockRotation::Clockwise90 => (-5, 5),
                BlockRotation::Clockwise180 => (-5, -5),
                BlockRotation::Counterclockwise90 => (5, -5),
            };
            let mut y = i32::MAX;
            for (xx, zz) in [(x7, z7), (x7 + dx, z7), (x7, z7 + dz), (x7 + dx, z7 + dz)] {
                y = y.min(surface(xx, zz)?);
            }
            if y < 60 || !at_biome([x7, y, z7])? {
                return Ok(false);
            }
            return Ok(!large::generate_woodland_mansion(assets, seed, cx, cz, y)?
                .pieces
                .is_empty());
        }
        _ => {}
    }
    // Structure.onTopOfChunkCenter first checks the entire biome column,
    // then the actual first occupied generation point at the chunk middle.
    let kind = def.kind.as_str();
    let ocean_floor = match kind {
        "minecraft:buried_treasure" | "minecraft:ocean_ruin" | "minecraft:ocean_monument" => true,
        "minecraft:shipwreck" => !field(&def.parameters, "is_beached")?
            .as_bool()
            .ok_or_else(|| fail("invalid shipwreck beached selector"))?,
        "minecraft:igloo"
        | "minecraft:swamp_hut"
        | "minecraft:desert_pyramid"
        | "minecraft:jungle_temple" => false,
        _ => {
            return Err(fail(format!(
                "specialized structure start authority unavailable: {id}"
            )));
        }
    };
    if !generator.biome_column_can_match(x + 8, z + 8, valid)? {
        return Ok(false);
    }
    let y = if ocean_floor {
        generator.base_ocean_floor_y(x + 8, z + 8)? - 1
    } else {
        surface(x + 8, z + 8)?
    };
    if !at_biome([x + 8, y, z + 8])? {
        return Ok(false);
    }
    match kind {
        // The pinned BuriedTreasureStructure.generatePieces unconditionally
        // adds its single piece at chunk block (9,90,9); postProcess treasure
        // material/loot does not control start validity.
        "minecraft:buried_treasure" => Ok(true),
        "minecraft:igloo" => {
            dims::IglooStart::selected_start(assets, seed, cx, cz).map_err(map_error)?;
            Ok(true)
        }
        "minecraft:swamp_hut" => {
            dims::SwampHutStart::selected_start(assets, seed, cx, cz).map_err(map_error)?;
            Ok(true)
        }
        "minecraft:shipwreck" => {
            dims::ShipwreckStart::selected_start(assets, seed, cx, cz, !ocean_floor)
                .map_err(map_error)?;
            Ok(true)
        }
        "minecraft:ocean_ruin" => {
            let temp = match field(&def.parameters, "biome_temp")?.as_str() {
                Some("warm") => dims::OceanRuinTemperature::Warm,
                Some("cold") => dims::OceanRuinTemperature::Cold,
                _ => return Err(fail("invalid official ocean ruin temperature")),
            };
            Ok(
                !dims::OceanRuinStart::selected_start(assets, seed, cx, cz, temp)
                    .map_err(map_error)?
                    .pieces
                    .is_empty(),
            )
        }
        "minecraft:desert_pyramid" => Ok(dims::DesertPyramidStart::selected_start(
            assets,
            seed,
            cx,
            cz,
            settings.sea_level,
            true,
            dims_surface,
        )
        .map_err(map_error)?
        .is_some()),
        "minecraft:jungle_temple" => Ok(dims::JungleTempleStart::selected_start(
            assets,
            seed,
            cx,
            cz,
            settings.sea_level,
            true,
            dims_surface,
        )
        .map_err(map_error)?
        .is_some()),
        "minecraft:ocean_monument" => {
            let surrounding = assets
                .biome_tags
                .get("minecraft:required_ocean_monument_surrounding")
                .ok_or_else(|| fail("missing official monument surrounding biome tag"))?;
            if !generator.biomes_within_all([x + 9, settings.sea_level, z + 9], 29, surrounding)? {
                return Ok(false);
            }
            Ok(!large::generate_ocean_monument_topology(seed, cx, cz)?
                .pieces
                .is_empty())
        }
        _ => Err(fail("unreachable unsupported locate specialization")),
    }
}

/// MC 26.3 ChunkGenerator.getNearestGeneratedStructure loops X outer,
/// Z inner, visits only this placement-grid ring boundary, and immediately
/// returns the first generated member. The caller compares those first hits
/// across placements in the same ring, not all starts by Euclidean distance.
pub(super) fn search_structure_ring<T>(
    ring: i64,
    mut visit: impl FnMut(i64, i64) -> AssetResult<Option<T>>,
) -> AssetResult<Option<T>> {
    for dx in -ring..=ring {
        if dx.abs() == ring {
            for dz in -ring..=ring {
                if let Some(hit) = visit(dx, dz)? {
                    return Ok(Some(hit));
                }
            }
        } else {
            if let Some(hit) = visit(dx, -ring)? {
                return Ok(Some(hit));
            }
            if let Some(hit) = visit(dx, ring)? {
                return Ok(Some(hit));
            }
        }
    }
    Ok(None)
}
pub(super) fn placement_locate_offset(
    placement: &crate::worldgen::StructurePlacement,
) -> AssetResult<[i32; 3]> {
    if let crate::worldgen::StructurePlacement::RandomSpread { extras, .. } = placement
        && let Some(v) = extras.get("locate_offset")
    {
        let a = v
            .as_array()
            .ok_or_else(|| fail("invalid structure locate offset"))?;
        require(a.len() == 3, "invalid structure locate offset length")?;
        return Ok([int_json(&a[0])?, int_json(&a[1])?, int_json(&a[2])?]);
    }
    Ok([0; 3])
}

pub(super) type LocateOverworldMembers<'a> = (
    Vec<(&'a String, &'a crate::worldgen::StructureSet)>,
    BTreeMap<String, BTreeSet<String>>,
);

/// Resolve the requested official placement sets and their members eligible
/// for this generator's Overworld biome source, without compiling noise,
/// sampling terrain or attempting any structure start. Both the command's
/// synchronous preflight and the actual search use this same authority.
pub(super) fn locate_overworld_members<'a>(
    assets: &'a WorldgenAssets,
    structure: &str,
) -> AssetResult<LocateOverworldMembers<'a>> {
    require(
        assets.structures.contains_key(structure),
        &format!("There is no structure with type \"{structure}\""),
    )?;
    let possible: BTreeSet<_> = assets
        .biome_parameters
        .iter()
        .map(|p| p.biome.as_str())
        .collect();
    let mut valid_members = BTreeMap::new();
    let sets: Vec<_> = assets
        .structure_sets
        .iter()
        .filter(|(_, set)| set.structures.iter().any(|(id, _)| id == structure))
        .collect();
    for (_, set) in &sets {
        for (id, _) in &set.structures {
            let def = assets
                .structures
                .get(id)
                .ok_or_else(|| fail("unknown member in official structure set"))?;
            let biomes = resolved_biome_ids(assets, &def.biomes)?;
            if biomes.iter().any(|b| possible.contains(b.as_str())) {
                valid_members.insert(id.clone(), biomes);
            }
        }
    }
    Ok((sets, valid_members))
}

pub fn is_overworld_structure_locate_eligible(
    assets: &WorldgenAssets,
    structure: &str,
) -> AssetResult<bool> {
    let (_, members) = locate_overworld_members(assets, structure)?;
    Ok(members.contains_key(structure))
}

/// Eligibility is checked against the actual pinned generator biome source
/// before deciding whether a native seeded placement owner is available.
pub fn is_structure_locate_eligible_in_dimension(
    assets: &WorldgenAssets,
    structure: &str,
    dimension: &str,
) -> AssetResult<bool> {
    if dimension == "minecraft:overworld" {
        return is_overworld_structure_locate_eligible(assets, structure);
    }
    let def = assets
        .structures
        .get(structure)
        .ok_or_else(|| fail(format!("There is no structure with type \"{structure}\"")))?;
    let tag = match dimension {
        "minecraft:the_nether" => "minecraft:is_nether",
        "minecraft:the_end" => "minecraft:is_end",
        _ => {
            return Err(fail(
                "Structure dimension biome-source eligibility unavailable",
            ));
        }
    };
    let possible = assets
        .biome_tags
        .get(tag)
        .ok_or_else(|| fail("missing official dimension biome source"))?;
    let members = resolved_biome_ids(assets, &def.biomes)?;
    Ok(assets
        .structure_sets
        .values()
        .any(|set| set.structures.iter().any(|(id, _)| id == structure))
        && members.iter().any(|id| possible.contains(id)))
}

#[derive(Clone, Copy)]
pub(super) enum LocateRange {
    ChunkRadius(u32),
    SpacingRings(u32),
}

/// SDK API: explicit and bounded CHUNK radius, not placement-grid rings.
pub fn locate_overworld_structure_position(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    origin: [i32; 2],
    radius_chunks: u32,
) -> AssetResult<Option<[i32; 3]>> {
    require(radius_chunks <= 1024, "locate chunk radius exceeds limit")?;
    locate_overworld_structure_position_in_range(
        generator,
        structure,
        origin,
        LocateRange::ChunkRadius(radius_chunks),
    )
}

/// Native LocateCommand.MAX_STRUCTURE_SEARCH_RADIUS: inclusive 0..=100
/// random-spread spacing rings. Concentric placements search all candidates.
pub fn locate_overworld_command_structure_position(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    origin: [i32; 2],
) -> AssetResult<Option<[i32; 3]>> {
    locate_overworld_structure_position_in_range(
        generator,
        structure,
        origin,
        LocateRange::SpacingRings(100),
    )
}

/// Lower bound for a ring candidate's final chunk-middle distance. Pinned
/// 112-block quart search can move the initial chunk by at most 7 per axis.
pub(super) fn concentric_distance_lower_bound(initial: [i32; 2], origin: [i32; 2]) -> i128 {
    (0..2)
        .map(|axis| {
            let center = i128::from(initial[axis]) * 16 + 8;
            let q = i128::from(origin[axis]);
            let delta = (q - center).abs().saturating_sub(112).max(0);
            delta * delta
        })
        .sum()
}

pub(super) fn locate_overworld_structure_position_in_range(
    generator: &crate::worldgen::OverworldGenerator<'_>,
    structure: &str,
    origin: [i32; 2],
    range: LocateRange,
) -> AssetResult<Option<[i32; 3]>> {
    use crate::worldgen::StructurePlacement;
    require(
        origin.iter().all(|n| n.abs_diff(0) <= 30_000_000),
        "locate origin outside world border",
    )?;
    let assets = generator.assets();
    let (sets, valid_members) = locate_overworld_members(assets, structure)?;
    if !valid_members.contains_key(structure) {
        return Ok(None);
    }
    let [ox, oz] = origin.map(|v| v.div_euclid(16));
    let chunk_radius = match range {
        LocateRange::ChunkRadius(radius) => Some(radius),
        LocateRange::SpacingRings(_) => None,
    };
    let dist = |p: [i32; 3]| -> i128 {
        let dx = i128::from(p[0]) - i128::from(origin[0]);
        let dz = i128::from(p[2]) - i128::from(origin[1]);
        dx * dx + dz * dz
    };
    let visit = |set_id: &str,
                 set: &crate::worldgen::StructureSet,
                 c: [i32; 2]|
     -> AssetResult<Option<[i32; 3]>> {
        if chunk_radius
            .is_some_and(|radius| c[0].abs_diff(ox) > radius || c[1].abs_diff(oz) > radius)
        {
            return Ok(None);
        }
        if matches!(set.placement, StructurePlacement::RandomSpread { .. })
            && !is_random_spread_structure_chunk(assets, set_id, generator.seed(), c[0], c[1])?
        {
            return Ok(None);
        }
        let portal_columns = std::cell::RefCell::new(BTreeMap::new());
        for id in weighted_structure_attempt_order(assets, set_id, generator.seed(), c[0], c[1])? {
            let Some(valid) = valid_members.get(&id) else {
                continue;
            };
            if admits_overworld_structure_start(generator, &id, c, valid, &portal_columns)? {
                if id == structure {
                    let origin = [
                        narrow(i64::from(c[0]) * 16)?,
                        0,
                        narrow(i64::from(c[1]) * 16)?,
                    ];
                    return Ok(Some(add_pos(
                        origin,
                        placement_locate_offset(&set.placement)?,
                    )?));
                }
                return Ok(None);
            }
        }
        Ok(None)
    };
    let mut best: Option<[i32; 3]> = None;
    let mut random_sets = Vec::new();
    let mut max_ring = 0;
    for (set_id, set) in sets {
        match &set.placement {
            StructurePlacement::ConcentricRings { .. } => {
                // The ring placement's internal comparison is at chunk
                // middle block (8,32,8), but the returned position is the
                // placement's getLocatePos, not that ranking point.
                let mut ring_best = None;
                let mut ring_dist = i128::MAX;
                if let Some(radius) = chunk_radius {
                    let radius = i64::from(radius);
                    let wanted = (
                        [
                            narrow(i64::from(ox) - radius)?,
                            narrow(i64::from(oz) - radius)?,
                        ],
                        [
                            narrow(i64::from(ox) + radius)?,
                            narrow(i64::from(oz) + radius)?,
                        ],
                    );
                    for r in concentric_ring_placements_near(generator, set_id, Some(wanted))? {
                        let p = [
                            narrow(i64::from(r.chosen_chunk[0]) * 16 + 8)?,
                            32,
                            narrow(i64::from(r.chosen_chunk[1]) * 16 + 8)?,
                        ];
                        let d = dist(p);
                        if d < ring_dist
                            && let Some(hit) = visit(set_id, set, r.chosen_chunk)?
                        {
                            ring_best = Some(hit);
                            ring_dist = d;
                        }
                    }
                } else {
                    // No radius cutoff. Resolve every candidate that can
                    // beat the nearest actual generating member. The full
                    // official RNG stream is retained; independent biome
                    // samples are pruned only by rigorous distance bounds.
                    // Preserve the official original ring order on ties.
                    let (candidates, preferred) = concentric_ring_candidates(generator, set_id)?;
                    let mut ordered: Vec<_> = candidates
                        .into_iter()
                        .enumerate()
                        .map(|(slot, (initial, seed))| {
                            (
                                concentric_distance_lower_bound(initial, origin),
                                slot,
                                initial,
                                seed,
                            )
                        })
                        .collect();
                    ordered.sort_unstable_by_key(|&(lower, slot, _, _)| (lower, slot));
                    let mut best_slot = usize::MAX;
                    for (lower, slot, initial, seed) in ordered {
                        if (lower, slot) >= (ring_dist, best_slot) {
                            break;
                        }
                        let r = resolve_concentric_ring_candidate(
                            generator, initial, seed, &preferred,
                        )?;
                        let p = [
                            narrow(i64::from(r.chosen_chunk[0]) * 16 + 8)?,
                            32,
                            narrow(i64::from(r.chosen_chunk[1]) * 16 + 8)?,
                        ];
                        let d = dist(p);
                        if (d, slot) < (ring_dist, best_slot)
                            && let Some(hit) = visit(set_id, set, r.chosen_chunk)?
                        {
                            ring_best = Some(hit);
                            ring_dist = d;
                            best_slot = slot;
                        }
                    }
                }
                if let Some(hit) = ring_best
                    && best.is_none_or(|p| dist(hit) < dist(p))
                {
                    best = Some(hit);
                }
            }
            StructurePlacement::RandomSpread { spacing, .. } => {
                let step = i64::from(*spacing);
                let last = match range {
                    LocateRange::ChunkRadius(radius) => (i64::from(radius) + step - 1) / step + 1,
                    LocateRange::SpacingRings(rings) => i64::from(rings),
                };
                max_ring = max_ring.max(last);
                random_sets.push((set_id, set, step, last));
            }
        }
    }
    for ring in 0..=max_ring {
        let mut found_in_ring = false;
        for &(set_id, set, step, last) in &random_sets {
            if ring > last {
                continue;
            }
            let found = search_structure_ring(ring, |dx, dz| {
                let c = random_spread_candidate(
                    &set.placement,
                    generator.seed(),
                    narrow(i64::from(ox) + step * dx)?,
                    narrow(i64::from(oz) + step * dz)?,
                )?;
                visit(set_id, set, c)
            })?;
            if let Some(hit) = found {
                found_in_ring = true;
                if best.is_none_or(|p| dist(hit) < dist(p)) {
                    best = Some(hit);
                }
            }
        }
        if found_in_ring {
            break;
        }
    }
    Ok(best)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedStructureAttempt {
    pub source_chunk: [i32; 2],
    pub structure_set: String,
    pub candidate: String,
    pub structure_type: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JigsawPieceClip {
    pub start_index: usize,
    pub piece_index: usize,
    pub clip: P1Box,
    pub reference_point: [i32; 3],
}
/// Concrete Jigsaw starts found in the official 17x17 reference square.
/// Specialized non-Jigsaw candidates are reported separately. They are not
/// silently skipped: an eligible unknown predecessor in a weighted set may
/// win the set, and its actual bounds may contribute density/references.
#[derive(Debug, Clone)]
pub struct JigsawChunkPlan {
    pub seed: i64,
    pub target: [i32; 2],
    pub starts: Vec<PlannedJigsawStart>,
    pub references: BTreeMap<String, Vec<[i32; 2]>>,
    pub clips: Vec<JigsawPieceClip>,
    pub unresolved_non_jigsaw: Vec<UnresolvedStructureAttempt>,
}
/// A deferred feature must run with its genuine RNG before the next
/// piece; otherwise the later loot/template stream would be incorrect.
#[derive(Debug)]
pub struct JigsawPlacementProgress {
    pub region: GeneratedStructureRegion,
    pub next_piece_index: Option<usize>,
    pub paused_for_feature: bool,
}
impl JigsawChunkPlan {
    /// Density context for the actual resolved starts only, useful for
    /// inspection. The complete generator must call checked_beardifier().
    pub fn resolved_jigsaw_beardifier(&self) -> AssetResult<BeardifierDensity> {
        let bx = narrow(i64::from(self.target[0]) * 16)?;
        let bz = narrow(i64::from(self.target[1]) * 16)?;
        let mut pieces = Vec::new();
        let mut junctions = Vec::new();
        for start in &self.starts {
            if start.adaptation == TerrainAdaptation::None
                || !has_xz_overlap(start.reference_bounds, bx, bz, bx + 15, bz + 15)
            {
                continue;
            }
            for piece in &start.pieces {
                if !has_xz_overlap(piece.bounds, bx - 12, bz - 12, bx + 27, bz + 27) {
                    continue;
                }
                if projection_of(&piece.element)? == crate::worldgen::PoolProjection::Rigid {
                    pieces.push(BeardPiece {
                        bounds: piece.bounds,
                        ground_level_delta: piece.ground_level_delta,
                        adaptation: start.adaptation,
                    });
                }
                for j in &piece.junctions {
                    let b = j.beard;
                    if b.source_x > bx - 12
                        && b.source_z > bz - 12
                        && b.source_x < bx + 27
                        && b.source_z < bz + 27
                    {
                        junctions.push(b);
                    }
                }
            }
        }
        Ok(BeardifierDensity::from_actual_pieces(pieces, junctions))
    }
    /// Fail closed on unresolved native structure generation, rather than
    /// presenting a Jigsaw-only density as the complete 26.3 context.
    pub fn checked_beardifier(&self) -> AssetResult<BeardifierDensity> {
        if !self.unresolved_non_jigsaw.is_empty() {
            return Err(fail(format!(
                "{} unresolved specialized structure candidates in reference square",
                self.unresolved_non_jigsaw.len()
            )));
        }
        self.resolved_jigsaw_beardifier()
    }
    /// Apply a resolved referenced start in the actual writable chunk area,
    /// using the caller's genuine decoration RNG (not a fabricated seed).
    /// Feature work is deferred and native entity/BE/shape/liquid sidecars
    /// retain their explicit publication contract.
    pub fn place_resolved_start(
        &self,
        region: GeneratedStructureRegion,
        assets: &WorldgenAssets,
        start_index: usize,
        random: &mut TemplatePlacementRandom,
    ) -> AssetResult<JigsawPlacementProgress> {
        self.place_resolved_start_from(region, assets, start_index, 0, random)
    }
    pub fn place_resolved_start_from(
        &self,
        mut region: GeneratedStructureRegion,
        assets: &WorldgenAssets,
        start_index: usize,
        first_piece_index: usize,
        random: &mut TemplatePlacementRandom,
    ) -> AssetResult<JigsawPlacementProgress> {
        require(
            region.deferred_features.is_empty(),
            "native deferred feature must finish before resuming structure pieces",
        )?;
        let start = self
            .starts
            .get(start_index)
            .ok_or_else(|| fail("invalid planned start index"))?;
        for c in self
            .clips
            .iter()
            .filter(|c| c.start_index == start_index && c.piece_index >= first_piece_index)
        {
            let p = start
                .pieces
                .get(c.piece_index)
                .ok_or_else(|| fail("invalid planned piece index"))?;
            region = place_pool_element_in_generated_region(
                region,
                assets,
                &p.element,
                PoolElementPlacement {
                    transform: p.transform,
                    reference: c.reference_point,
                    cx: self.target[0],
                    cz: self.target[1],
                    seed: self.seed,
                    keep_jigsaws: false,
                    keep_liquids: start.keep_liquids,
                },
                random,
            )?;
            if !region.deferred_features.is_empty() {
                let next = self
                    .clips
                    .iter()
                    .find(|v| v.start_index == start_index && v.piece_index > c.piece_index)
                    .map(|v| v.piece_index);
                return Ok(JigsawPlacementProgress {
                    region,
                    next_piece_index: next,
                    paused_for_feature: true,
                });
            }
        }
        Ok(JigsawPlacementProgress {
            region,
            next_piece_index: None,
            paused_for_feature: false,
        })
    }
}
#[derive(Debug, Clone, Default)]
pub(super) struct SourceJigsawStarts {
    starts: Vec<PlannedJigsawStart>,
    unresolved: Vec<UnresolvedStructureAttempt>,
}
/// Seed-bound fresh Overworld structure planner. Cache only deterministic
/// generated values, not a live world or guessed structure-presence flag.
pub struct StructurePlanner<'g, 'a> {
    generator: &'g crate::worldgen::OverworldGenerator<'a>,
    source_cache: BTreeMap<[i32; 2], SourceJigsawStarts>,
    rings: BTreeMap<String, Vec<RingPlacement>>,
    ring_target: Option<[i32; 2]>,
    possible_biomes: BTreeSet<String>,
}
impl<'g, 'a> StructurePlanner<'g, 'a> {
    pub fn new(generator: &'g crate::worldgen::OverworldGenerator<'a>) -> Self {
        let possible_biomes = generator
            .assets()
            .biome_parameters
            .iter()
            .map(|p| p.biome.clone())
            .collect();
        Self {
            generator,
            source_cache: BTreeMap::new(),
            rings: BTreeMap::new(),
            ring_target: None,
            possible_biomes,
        }
    }
    fn source(&mut self, pos: [i32; 2]) -> AssetResult<SourceJigsawStarts> {
        if let Some(existing) = self.source_cache.get(&pos) {
            return Ok(existing.clone());
        }
        let mut result = SourceJigsawStarts::default();
        let assets = self.generator.assets();
        let seed = self.generator.seed();
        for (set_id, set) in &assets.structure_sets {
            // Actual ChunkGeneratorStructureState filters sets with no
            // possible valid biome at all for the dimension.
            let mut possible = BTreeSet::new();
            for (id, _) in &set.structures {
                let def = assets
                    .structures
                    .get(id)
                    .ok_or_else(|| fail("unknown structure set member"))?;
                let biomes = resolved_biome_ids(assets, &def.biomes)?;
                if biomes.iter().any(|b| self.possible_biomes.contains(b)) {
                    possible.insert(id.clone());
                }
            }
            if possible.is_empty() {
                continue;
            }
            let eligible = match &set.placement {
                crate::worldgen::StructurePlacement::RandomSpread { .. } => {
                    is_random_spread_structure_chunk(assets, set_id, seed, pos[0], pos[1])?
                }
                crate::worldgen::StructurePlacement::ConcentricRings { .. } => {
                    if !self.rings.contains_key(set_id) {
                        let wanted = self
                            .ring_target
                            .map(|[x, z]| ([x - 8, z - 8], [x + 8, z + 8]));
                        self.rings.insert(
                            set_id.clone(),
                            concentric_ring_placements_near(self.generator, set_id, wanted)?,
                        );
                    }
                    self.rings
                        .get(set_id)
                        .ok_or_else(|| fail("ring positions missing"))?
                        .iter()
                        .any(|r| r.chosen_chunk == pos)
                }
            };
            if !eligible {
                continue;
            }
            for id in weighted_structure_attempt_order(assets, set_id, seed, pos[0], pos[1])? {
                if !possible.contains(&id) {
                    continue;
                }
                let def = assets
                    .structures
                    .get(&id)
                    .ok_or_else(|| fail("unknown weighted structure attempt"))?;
                if def.kind != "minecraft:jigsaw" {
                    result.unresolved.push(UnresolvedStructureAttempt {
                        source_chunk: pos,
                        structure_set: set_id.clone(),
                        candidate: id,
                        structure_type: def.kind.clone(),
                    });
                    // Cannot attempt a later Jigsaw as if this specialized
                    // generator had definitively failed.
                    break;
                }
                if let Some(start) = plan_overworld_jigsaw_start(self.generator, &id, pos)? {
                    result.starts.push(start);
                    break;
                }
            }
        }
        self.source_cache.insert(pos, result.clone());
        Ok(result)
    }
    /// Official createReferences scans the 8-chunk square and records starts
    /// whose adjusted bounding box intersects the target column.
    pub fn plan_chunk_structures(
        &mut self,
        seed: i64,
        cx: i32,
        cz: i32,
    ) -> AssetResult<JigsawChunkPlan> {
        require(
            seed == self.generator.seed(),
            "structure planner seed mismatch",
        )?;
        let bx = narrow(i64::from(cx) * 16)?;
        let bz = narrow(i64::from(cz) * 16)?;
        if self.ring_target != Some([cx, cz]) {
            self.rings.clear();
            self.ring_target = Some([cx, cz]);
        }
        let writable = P1Box::half_open(
            [bx, crate::types::MIN_Y + 1, bz],
            [bx + 16, crate::types::MAX_Y_EXCLUSIVE, bz + 16],
        )?;
        let mut plan = JigsawChunkPlan {
            seed,
            target: [cx, cz],
            starts: Vec::new(),
            references: BTreeMap::new(),
            clips: Vec::new(),
            unresolved_non_jigsaw: Vec::new(),
        };
        for dx in -8..=8 {
            for dz in -8..=8 {
                let source = [
                    cx.checked_add(dx)
                        .ok_or_else(|| fail("structure source X overflow"))?,
                    cz.checked_add(dz)
                        .ok_or_else(|| fail("structure source Z overflow"))?,
                ];
                let recorded = self.source(source)?;
                plan.unresolved_non_jigsaw.extend(recorded.unresolved);
                for start in recorded.starts {
                    // Preserve all real starts in this square even if there is
                    // no reference to this target chunk.
                    let index = plan.starts.len();
                    if has_xz_overlap(start.reference_bounds, bx, bz, bx + 15, bz + 15) {
                        plan.references
                            .entry(start.structure.clone())
                            .or_default()
                            .push(start.source_chunk);
                        let root = start
                            .pieces
                            .first()
                            .ok_or_else(|| fail("empty jigsaw start"))?;
                        let reference_point = [
                            root.bounds.min[0]
                                + (root.bounds.max_exclusive[0] - root.bounds.min[0]) / 2,
                            root.bounds.min[1],
                            root.bounds.min[2]
                                + (root.bounds.max_exclusive[2] - root.bounds.min[2]) / 2,
                        ];
                        for (piece_index, piece) in start.pieces.iter().enumerate() {
                            if let Some(clip) = piece.bounds.intersection(writable) {
                                plan.clips.push(JigsawPieceClip {
                                    start_index: index,
                                    piece_index,
                                    clip,
                                    reference_point,
                                });
                            }
                        }
                    }
                    plan.starts.push(start);
                }
            }
        }
        Ok(plan)
    }
    /// Feed the actual complete resolved density context into the existing
    /// carved generation entrypoint. When a native specialized start is
    /// not yet available, return its explicit blocker, never fake terrain.
    pub fn generate_terrain_for_plan(
        &self,
        plan: &JigsawChunkPlan,
    ) -> AssetResult<crate::worldgen::GeneratedOverworldChunk> {
        require(
            plan.seed == self.generator.seed(),
            "structure plan seed mismatch",
        )?;
        let beard = plan.checked_beardifier()?;
        self.generator
            .generate_chunk_with_structures(plan.target[0], plan.target[1], &beard)
    }
}
