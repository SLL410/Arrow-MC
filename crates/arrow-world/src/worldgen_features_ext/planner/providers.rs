use super::ore::*;
use super::types::*;
use serde_json::Value;

impl Builder<'_> {
    pub(super) fn registry(&self, name: &str, id: &str) -> R<&Value> {
        self.assets
            .registries
            .get(name)
            .and_then(|r| r.get(id))
            .ok_or_else(|| invalid(format!("unknown {name} {id}")))
    }
    pub(super) fn int_provider(&mut self, v: &Value, depth: usize) -> R<i32> {
        if depth > MAX_RECURSION {
            return Err(ExtFeatureError::Capacity);
        }
        if v.is_i64() {
            return int(v);
        }
        let t = text(field(v, "type")?)?;
        if t == "minecraft:uniform" {
            return self.random.inclusive(
                int(field(v, "min_inclusive")?)?,
                int(field(v, "max_inclusive")?)?,
            );
        }
        if t == "minecraft:biased_to_bottom" {
            let lo = int(field(v, "min_inclusive")?)?;
            let hi = int(field(v, "max_inclusive")?)?;
            let upper = self
                .random
                .inclusive(0, hi.checked_sub(lo).ok_or(ExtFeatureError::Overflow)?)?;
            return lo
                .checked_add(self.random.inclusive(0, upper)?)
                .ok_or(ExtFeatureError::Overflow);
        }
        if t == "minecraft:weighted_list" {
            let a = array(field(v, "distribution")?)?;
            let i = self
                .pick_weighted(a)?
                .ok_or_else(|| invalid("empty int distribution"))?;
            return self.int_provider(field(&a[i], "data")?, depth + 1);
        }
        Err(ExtFeatureError::UnverifiedFeature(format!(
            "int provider {t}"
        )))
    }
    pub(super) fn pick_weighted(&mut self, a: &[Value]) -> R<Option<usize>> {
        let mut total = 0u32;
        for row in a {
            let w = u32::try_from(int(field(row, "weight")?)?)
                .map_err(|_| invalid("negative weight"))?;
            total = total.checked_add(w).ok_or(ExtFeatureError::Overflow)?;
        }
        if total == 0 {
            return Ok(None);
        }
        let mut n = self.random.bounded(total)?;
        for (i, row) in a.iter().enumerate() {
            let w = u32::try_from(int(field(row, "weight")?)?)
                .map_err(|_| invalid("negative weight"))?;
            if n < w {
                return Ok(Some(i));
            }
            n -= w;
        }
        Err(invalid("weighted selection invariant"))
    }
    pub(super) fn predicate(&self, v: &Value, p: Pos, depth: usize) -> R<bool> {
        if depth > MAX_RECURSION {
            return Err(ExtFeatureError::Capacity);
        }
        let t = text(field(v, "type")?)?;
        if t == "minecraft:any_of" {
            for a in array(field(v, "predicates")?)? {
                if self.predicate(a, p, depth + 1)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if t == "minecraft:all_of" {
            for a in array(field(v, "predicates")?)? {
                if !self.predicate(a, p, depth + 1)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if t == "minecraft:not" {
            return Ok(!self.predicate(field(v, "predicate")?, p, depth + 1)?);
        }
        let p = add(p, v.get("offset").map_or(Ok([0; 3]), pos)?)?;
        if t == "minecraft:matching_blocks" {
            return self.holder_blocks(field(v, "blocks")?, self.state(p)?);
        }
        if t == "minecraft:matching_block_tag" {
            return self.tag(text(field(v, "tag")?)?, self.state(p)?);
        }
        if t == "minecraft:solid" {
            return self.solid(p);
        }
        if t == "minecraft:matching_fluids" {
            let s = self.state(p)?;
            let fluid = self.fluid(s)?;
            let f = fluid.as_ref().map_or("minecraft:empty", |v| v.id.as_str());
            return Ok(names(field(v, "fluids")?)?.iter().any(|n| n == f));
        }
        Err(ExtFeatureError::UnverifiedFeature(format!(
            "block predicate {t}"
        )))
    }
    pub(super) fn provider(&mut self, v: &Value, p: Pos, depth: usize) -> R<Option<u32>> {
        if depth > MAX_RECURSION {
            return Err(ExtFeatureError::Capacity);
        }
        if let Some(id) = v.as_str() {
            let value = self.registry("block_state_provider", id)?.clone();
            return self.provider(&value, p, depth + 1);
        }
        if v.get("type").is_none() {
            return Ok(Some(self.config_state(v)?));
        }
        let t = text(field(v, "type")?)?;
        if t == "minecraft:simple_state_provider" {
            return Ok(Some(self.config_state(field(v, "state")?)?));
        }
        if t == "minecraft:rule_based" {
            for rule in array(field(v, "rules")?)? {
                if self.predicate(field(rule, "if_true")?, p, depth + 1)? {
                    // RuleBasedStateProvider calls getState on selected holder.
                    let result = self.provider(field(rule, "then")?, p, depth + 1)?;
                    return Ok(Some(match result {
                        Some(s) => s,
                        None => self.state(p)?,
                    }));
                }
            }
            if let Some(fallback) = v.get("fallback") {
                let result = self.provider(fallback, p, depth + 1)?;
                return Ok(Some(match result {
                    Some(s) => s,
                    None => self.state(p)?,
                }));
            }
            return Ok(None);
        }
        if t == "minecraft:weighted" {
            let a = array(field(v, "entries")?)?;
            let i = self
                .pick_weighted(a)?
                .ok_or_else(|| invalid("empty weighted state provider"))?;
            return Ok(Some(self.config_state(field(&a[i], "data")?)?));
        }
        if t == "minecraft:randomized_int" {
            let source = self.provider(field(v, "source")?, p, depth + 1)?;
            let s = match source {
                Some(s) => s,
                None => self.state(p)?,
            };
            let property = text(field(v, "property")?)?;
            let desc = self
                .assets
                .transforms
                .describe(s)
                .ok_or_else(|| invalid("state"))?;
            if !desc.properties.contains_key(property) {
                return Ok(Some(s));
            }
            let n = self.int_provider(field(v, "values")?, depth + 1)?;
            return Ok(Some(self.property(s, property, &n.to_string())?));
        }
        Err(ExtFeatureError::UnverifiedFeature(format!(
            "block state provider {t}"
        )))
    }
    pub(super) fn rule_test(&self, v: &Value, p: Pos, state: u32, depth: usize) -> R<bool> {
        if depth > MAX_RECURSION {
            return Err(ExtFeatureError::Capacity);
        }
        let t = text(field(v, "predicate_type")?)?;
        if t == "minecraft:block_match" {
            return Ok(self.name(state)? == text(field(v, "block")?)?);
        }
        if t == "minecraft:tag_match" {
            return self.tag(text(field(v, "tag")?)?, state);
        }
        if t == "minecraft:height_match" {
            return Ok(
                (int(field(v, "min_inclusive")?)?..=int(field(v, "max_inclusive")?)?)
                    .contains(&p[1]),
            );
        }
        if t == "minecraft:not" {
            return Ok(!self.rule_test(field(v, "rule")?, p, state, depth + 1)?);
        }
        if t == "minecraft:all_of" {
            for a in array(field(v, "rules")?)? {
                if !self.rule_test(a, p, state, depth + 1)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if t == "minecraft:any_of" {
            for a in array(field(v, "rules")?)? {
                if self.rule_test(a, p, state, depth + 1)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        Err(ExtFeatureError::UnverifiedFeature(format!("ore rule {t}")))
    }

    pub(super) fn end_island(&mut self, origin: Pos) -> R<bool> {
        let mut radius = self.random.bounded(3)? as f32 + 4.0;
        let mut y = 0;
        while radius > 0.5 {
            for x in (-radius).floor() as i32..=radius.ceil() as i32 {
                for z in (-radius).floor() as i32..=radius.ceil() as i32 {
                    if ((x * x + z * z) as f32) <= (radius + 1.0) * (radius + 1.0) {
                        // EndIslandFeature ignores setBlock return; clipped
                        // layers still consume the exact per-layer RNG draw.
                        let p = add(origin, [x, y, z])?;
                        if self.input.inside(p) {
                            self.write(p, self.default_state("minecraft:end_stone")?, 3)?;
                        }
                    }
                }
            }
            radius -= self.random.bounded(2)? as f32 + 0.5;
            y -= 1;
        }
        Ok(true)
    }
    pub(super) fn spring(&mut self, v: &Value, p: Pos) -> R<bool> {
        let valid = field(v, "valid_blocks")?;
        let above = add(p, [0, 1, 0])?;
        if !self.input.inside(above) || !self.holder_blocks(valid, self.state(above)?)? {
            return Ok(false);
        }
        let below = add(p, [0, -1, 0])?;
        if flag(v, "requires_block_below", true)?
            && (!self.input.inside(below) || !self.holder_blocks(valid, self.state(below)?)?)
        {
            return Ok(false);
        }
        let old = self.state(p)?;
        if !self.air_state(old)? && !self.holder_blocks(valid, old)? {
            return Ok(false);
        }
        let dirs = [[-1, 0, 0], [1, 0, 0], [0, 0, -1], [0, 0, 1], [0, -1, 0]];
        let mut rocks = 0;
        let mut holes = 0;
        for d in dirs {
            let q = add(p, d)?;
            if self.input.inside(q) && self.holder_blocks(valid, self.state(q)?)? {
                rocks += 1
            }
        }
        for d in dirs {
            let q = add(p, d)?;
            if !self.input.inside(q) || self.air(q)? {
                holes += 1
            }
        }
        if rocks != opt_int(v, "rock_count", 4)? || holes != opt_int(v, "hole_count", 1)? {
            return Ok(false);
        }
        let state = field(v, "state")?;
        let fluid = text(field(state, "id")?)?;
        // Both official Source classes report isSource=true even when FALLING is true.
        if !matches!(fluid, "minecraft:water" | "minecraft:lava") {
            return Err(ExtFeatureError::UnverifiedFeature(format!(
                "spring fluid {fluid}"
            )));
        }
        let s = self.property(self.default_state(fluid)?, "level", "0")?;
        self.write(p, s, 2)?;
        self.ticks.push(TickIntent {
            pos: p,
            id: fluid.into(),
            fluid: true,
            delay: 0,
        });
        Ok(true)
    }
    pub(super) fn disk(&mut self, v: &Value, origin: Pos) -> R<bool> {
        let hh = int(field(v, "half_height")?)?;
        let radius = self.int_provider(field(v, "radius")?, 0)?;
        if !(0..=64).contains(&radius) || !(0..=64).contains(&hh) {
            return Err(ExtFeatureError::Capacity);
        }
        let target = field(v, "target")?;
        let provider = field(v, "state_provider")?;
        let mut placed = false;
        // BlockPos.betweenClosed: X varies fastest, Z outermost for one Y.
        for z in -radius..=radius {
            for x in -radius..=radius {
                if x * x + z * z > radius * radius {
                    continue;
                }
                let mut previous = false;
                for y in (-hh..=hh).rev() {
                    let p = add(origin, [x, y, z])?;
                    if self.predicate(target, p, 0)? {
                        if let Some(s) = self.provider(provider, p, 0)? {
                            self.write(p, s, 2)?;
                            if !previous {
                                for above in 1..=2 {
                                    let pos = add(p, [0, above, 0])?;
                                    if self.air(pos)? {
                                        break;
                                    }
                                    self.post.insert(pos);
                                }
                            }
                            placed = true;
                            previous = true;
                        }
                    } else {
                        previous = false
                    }
                }
            }
        }
        Ok(placed)
    }
}

impl Builder<'_> {
    pub(super) fn block_column(&mut self, v: &Value, origin: Pos) -> R<bool> {
        let d = match text(field(v, "direction")?)? {
            "down" => DIRECTIONS[0],
            "up" => DIRECTIONS[1],
            "north" => DIRECTIONS[2],
            "south" => DIRECTIONS[3],
            "west" => DIRECTIONS[4],
            "east" => DIRECTIONS[5],
            _ => return Err(invalid("column direction")),
        };
        let layers = array(field(v, "layers")?)?;
        let mut heights = Vec::with_capacity(layers.len());
        let mut total = 0i32;
        for layer in layers {
            let n = self.int_provider(field(layer, "height")?, 0)?;
            if n < 0 {
                return Err(invalid("negative layer height"));
            }
            total = total.checked_add(n).ok_or(ExtFeatureError::Capacity)?;
            heights.push(n)
        }
        if total == 0 {
            return Ok(false);
        }
        if total > MAX_WRITES as i32 {
            return Err(ExtFeatureError::Capacity);
        }
        let mut cursor = add(origin, d)?;
        let pred = field(v, "allowed_placement")?;
        for i in 0..total {
            if !self.predicate(pred, cursor, 0)? {
                let mut remove = total - i;
                if flag(v, "prioritize_tip", false)? {
                    for n in &mut heights {
                        let amount = remove.min(*n);
                        *n -= amount;
                        remove -= amount;
                        if remove == 0 {
                            break;
                        }
                    }
                } else {
                    for n in heights.iter_mut().rev() {
                        let amount = remove.min(*n);
                        *n -= amount;
                        remove -= amount;
                        if remove == 0 {
                            break;
                        }
                    }
                }
                break;
            }
            cursor = add(cursor, d)?;
        }
        cursor = origin;
        for (layer, n) in layers.iter().zip(heights) {
            for _ in 0..n {
                let p = field(layer, "provider")?;
                let state = match self.provider(p, cursor, 0)? {
                    Some(s) => s,
                    None => self.state(cursor)?,
                };
                self.write(cursor, state, 2)?;
                cursor = add(cursor, d)?;
            }
        }
        Ok(true)
    }
    pub(super) fn simple_block(&mut self, v: &Value, p: Pos) -> R<bool> {
        let Some(s) = self.provider(field(v, "to_place")?, p, 0)? else {
            return Ok(false);
        };
        self.place_aquatic(v, p, s)
    }
    pub(super) fn place_aquatic(&mut self, v: &Value, p: Pos, s: u32) -> R<bool> {
        let name = self.name(s)?.to_owned();
        if !matches!(
            name.as_str(),
            "minecraft:sea_pickle" | "minecraft:seagrass" | "minecraft:tall_seagrass"
        ) {
            return Err(ExtFeatureError::UnverifiedFeature(format!(
                "SimpleBlock survival/placement {name}"
            )));
        }
        if !self.aquatic_survives(p, s)? {
            return Ok(false);
        }
        if name == "minecraft:tall_seagrass" {
            let above = add(p, [0, 1, 0])?;
            let old = self.state(above)?;
            if !self.air_state(old)?
                && (self.fluid(old)? != self.fluid(s)? || !self.replaceable(old)?)
            {
                return Ok(false);
            }
            let lower = self.property(s, "half", "lower")?;
            let upper = self.property(s, "half", "upper")?;
            self.write(p, lower, 2)?;
            self.write(above, upper, 2)?;
        } else {
            self.write(p, s, 2)?;
        }
        if flag(v, "schedule_tick", false)? {
            self.ticks.push(TickIntent {
                pos: p,
                id: name,
                fluid: false,
                delay: 1,
            })
        }
        Ok(true)
    }
    pub(super) fn gateway(&mut self, v: &Value, origin: Pos) -> R<bool> {
        let air = self.default_state("minecraft:air")?;
        let bedrock = self.default_state("minecraft:bedrock")?;
        let gateway = self.default_state("minecraft:end_gateway")?;
        for z in -1..=1 {
            for y in -2i32..=2 {
                for x in -1..=1 {
                    let p = add(origin, [x, y, z])?;
                    let s = if x == 0 && y == 0 && z == 0 {
                        gateway
                    } else if y == 0 {
                        air
                    } else if y.abs() == 2 {
                        if x == 0 && z == 0 { bedrock } else { air }
                    } else if x == 0 || z == 0 {
                        bedrock
                    } else {
                        air
                    };
                    if self.input.inside(p) {
                        self.write(p, s, 3)?;
                    }
                }
            }
        }
        if let Some(exit) = v.get("exit") {
            self.gateway.push(GatewayIntent {
                pos: origin,
                exit: pos(exit)?,
                exact: flag(v, "exact", false)?,
            });
        }
        Ok(true)
    }
    pub(super) fn selector(
        &mut self,
        t: &str,
        v: &Value,
        origin: Pos,
        config_id: &str,
        depth: usize,
    ) -> R<AttemptOutcome> {
        if depth > MAX_RECURSION {
            return Err(ExtFeatureError::Capacity);
        }
        let (child, placed) = match t {
            "minecraft:simple_random_selector" => {
                let a = array(field(v, "features")?)?;
                let i = self
                    .random
                    .bounded(u32::try_from(a.len()).map_err(|_| ExtFeatureError::Capacity)?)?
                    as usize;
                (ChildLocator::Index(i), &a[i])
            }
            "minecraft:random_boolean_selector" => {
                if self.random.boolean() {
                    (ChildLocator::True, field(v, "feature_true")?)
                } else {
                    (ChildLocator::False, field(v, "feature_false")?)
                }
            }
            "minecraft:random_selector" => {
                let mut result = (ChildLocator::Default, field(v, "default")?);
                for (i, row) in array(field(v, "features")?)?.iter().enumerate() {
                    if self.random.float() < probability(field(row, "chance")?)? {
                        result = (ChildLocator::Index(i), field(row, "feature")?);
                        break;
                    }
                }
                result
            }
            "minecraft:weighted_random_selector" => {
                let a = array(field(v, "features")?)?;
                let Some(i) = self.pick_weighted(a)? else {
                    return Ok(AttemptOutcome::Completed(false));
                };
                (ChildLocator::Index(i), field(&a[i], "data")?)
            }
            _ => return Err(ExtFeatureError::UnverifiedFeature(t.into())),
        };
        let reference = placed.as_str().map(str::to_owned);
        let owned = if let Some(id) = &reference {
            self.registry("placed_feature", id)?.clone()
        } else {
            placed.clone()
        };
        let continuation = AttemptOutcome::Deferred(FeatureContinuation {
            configured_id: config_id.into(),
            child,
            placed_reference: reference,
            origin,
        });
        // Do not consume a selected child's RNG when the native placement pipeline
        // is unsupported. Only predicate-only placement can be evaluated locally.
        let placement = array(field(&owned, "placement")?)?;
        for modifier in placement {
            if text(field(modifier, "type")?)? != "minecraft:block_predicate_filter" {
                return Ok(continuation);
            }
        }
        let feature = field(&owned, "feature")?;
        let (id, config) = if let Some(name) = feature.as_str() {
            (name.to_owned(), self.registry("feature", name)?.clone())
        } else {
            (config_id.to_owned(), feature.clone())
        };
        let t = text(field(&config, "type")?)?;
        if !matches!(t, "minecraft:simple_block" | "minecraft:block_column") {
            return Ok(continuation);
        }
        for modifier in placement {
            if !self.predicate(field(modifier, "predicate")?, origin, 0)? {
                return Ok(AttemptOutcome::Completed(false));
            }
        }
        self.feature(&config, origin, &id, depth + 1)
    }
    pub(super) fn feature(
        &mut self,
        config: &Value,
        origin: Pos,
        id: &str,
        depth: usize,
    ) -> R<AttemptOutcome> {
        if depth > MAX_RECURSION {
            return Err(ExtFeatureError::Capacity);
        }
        let t = text(field(config, "type")?)?;
        if !self.input.inside(origin) && t != "minecraft:ore" {
            return Err(missing(format!("outside feature origin {origin:?}")));
        }
        let v = config;
        let result = match t {
            "minecraft:ore" => self.ore(v, origin, false)?,
            "minecraft:scattered_ore" => self.ore(v, origin, true)?,
            "minecraft:disk" => self.disk(v, origin)?,
            "minecraft:spring_feature" => self.spring(v, origin)?,
            "minecraft:end_island" => self.end_island(origin)?,
            "minecraft:block_column" => self.block_column(v, origin)?,
            "minecraft:simple_block" => self.simple_block(v, origin)?,
            "minecraft:end_gateway" => self.gateway(v, origin)?,
            "minecraft:monster_room" => self.monster_room(origin)?,
            "minecraft:huge_red_mushroom" => self.mushroom(v, origin, true)?,
            "minecraft:huge_brown_mushroom" => self.mushroom(v, origin, false)?,
            "minecraft:bamboo" => self.bamboo(v, origin)?,
            "minecraft:delta_feature" => self.delta(v, origin)?,
            "minecraft:simple_random_selector"
            | "minecraft:random_boolean_selector"
            | "minecraft:random_selector"
            | "minecraft:weighted_random_selector" => {
                return self.selector(t, v, origin, id, depth + 1);
            }
            _ => return Err(ExtFeatureError::UnverifiedFeature(t.into())),
        };
        Ok(AttemptOutcome::Completed(result))
    }
}
