//! Flat, open-addressed, zero-pointer-chasing memoization caches for worldgen hotpaths.
//!
//! All tables are strictly point-lookup caches (never iterated), preserving
//! 100% deterministic vanilla 26.3 output while eliminating `BTreeMap` node
//! allocations and O(log N) tree traversals inside per-chunk loops.

const MIN_CAPACITY: usize = 64;
// Capacity is an allocation hint, not an authoritative result count. The
// actual callers request at most 4096 slots; larger hints can grow normally.
const MAX_INITIAL_CAPACITY: usize = 4096;

fn allocate_slots<T: Copy>(capacity: usize, empty: T) -> Option<Vec<T>> {
    let mut slots = Vec::new();
    slots.try_reserve_exact(capacity).ok()?;
    slots.resize(capacity, empty);
    Some(slots)
}

fn initial_slots<T: Copy>(hint: usize, empty: T) -> Vec<T> {
    let capacity = hint
        .clamp(MIN_CAPACITY, MAX_INITIAL_CAPACITY)
        .checked_next_power_of_two()
        .unwrap_or(MAX_INITIAL_CAPACITY);
    // An unavailable table is an empty memo cache, not an authoritative
    // failure: callers compute the real result whenever get returns None.
    allocate_slots(capacity, empty).unwrap_or_default()
}

#[inline(always)]
fn needs_growth(len: usize, capacity: usize) -> bool {
    // Exactly ceil(capacity * 7 / 10), without the overflowing product.
    let threshold = (capacity / 10) * 7 + ((capacity % 10) * 7).div_ceil(10);
    len.saturating_add(1) >= threshold
}

fn grown_slots<T: Copy>(slots: &[T], empty: T) -> Option<Vec<T>> {
    allocate_slots(slots.len().checked_mul(2)?, empty)
}

#[inline(always)]
fn mix_u64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x517c_c1b7_2722_0a95);
    x ^= x >> 32;
    x.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

#[inline(always)]
fn hash_node_coord(id: usize, p: [i32; 3]) -> usize {
    let a = (u64::from(p[0] as u32) << 32) | u64::from(p[1] as u32);
    let b = u64::from(p[2] as u32);
    (mix_u64(id as u64) ^ mix_u64(a.rotate_left(17)) ^ mix_u64(b.wrapping_add(0x9e37_79b9)))
        as usize
}

#[inline(always)]
fn hash_coord3(p: [i32; 3]) -> usize {
    let a = (u64::from(p[0] as u32) << 32) | u64::from(p[1] as u32);
    let b = u64::from(p[2] as u32);
    (mix_u64(a) ^ mix_u64(b.wrapping_add(0x9e37_79b9))) as usize
}

#[inline(always)]
fn hash_coord2(p: [i32; 2]) -> usize {
    let a = (u64::from(p[0] as u32) << 32) | u64::from(p[1] as u32);
    mix_u64(a) as usize
}

#[derive(Clone, Copy)]
pub(super) struct LastNodeEntry {
    pub(super) pos: [i32; 3],
    pub(super) val: f32,
    pub(super) valid: bool,
}

impl Default for LastNodeEntry {
    #[inline(always)]
    fn default() -> Self {
        Self {
            pos: [0; 3],
            val: 0.0,
            valid: false,
        }
    }
}

#[derive(Clone, Copy)]
struct NodeSlot {
    node: usize,
    pos: [i32; 3],
    val: f32,
    occupied: bool,
}

impl NodeSlot {
    const EMPTY: Self = Self {
        node: 0,
        pos: [0; 3],
        val: 0.0,
        occupied: false,
    };
}

/// Flat open-addressed `(DensityNodeId, [i32; 3]) -> f32` memoization table.
pub(super) struct NodeCoordCache {
    slots: Vec<NodeSlot>,
    mask: usize,
    len: usize,
    growth_failed: bool,
}

impl NodeCoordCache {
    pub(super) fn with_capacity(cap_pow2: usize) -> Self {
        let slots = initial_slots(cap_pow2, NodeSlot::EMPTY);
        let mask = slots.len().saturating_sub(1);
        Self {
            slots,
            mask,
            len: 0,
            growth_failed: false,
        }
    }

    pub(super) fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill(NodeSlot::EMPTY);
            self.len = 0;
        }
        self.growth_failed = false;
    }

    #[inline(always)]
    pub(super) fn get(&self, id: usize, pos: [i32; 3]) -> Option<f32> {
        if self.slots.is_empty() {
            return None;
        }
        let mut idx = hash_node_coord(id, pos) & self.mask;
        loop {
            let s = self.slots[idx];
            if !s.occupied {
                return None;
            }
            if s.node == id && s.pos == pos {
                return Some(s.val);
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline(always)]
    pub(super) fn insert(&mut self, id: usize, pos: [i32; 3], val: f32) {
        if self.slots.is_empty() {
            return;
        }
        let mut idx = hash_node_coord(id, pos) & self.mask;
        loop {
            let s = self.slots[idx];
            if !s.occupied {
                if needs_growth(self.len, self.slots.len()) {
                    if !self.grow() {
                        return;
                    }
                    idx = hash_node_coord(id, pos) & self.mask;
                    continue;
                }
                self.slots[idx] = NodeSlot {
                    node: id,
                    pos,
                    val,
                    occupied: true,
                };
                self.len += 1;
                return;
            }
            if s.node == id && s.pos == pos {
                self.slots[idx].val = val;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) -> bool {
        if self.growth_failed {
            return false;
        }
        let Some(mut new_slots) = grown_slots(&self.slots, NodeSlot::EMPTY) else {
            // Keep every existing hit/update exact. At the load threshold
            // decline only new memo entries so an empty probe always exists.
            self.growth_failed = true;
            return false;
        };
        let new_mask = new_slots.len() - 1;
        for s in &self.slots {
            if s.occupied {
                let mut idx = hash_node_coord(s.node, s.pos) & new_mask;
                while new_slots[idx].occupied {
                    idx = (idx + 1) & new_mask;
                }
                new_slots[idx] = *s;
            }
        }
        self.slots = new_slots;
        self.mask = new_mask;
        true
    }
}

#[derive(Debug, Clone, Copy)]
struct Grid3Slot<V: Copy> {
    occupied: bool,
    key: [i32; 3],
    val: V,
}

/// Flat open-addressed `[i32; 3] -> V` cache.
#[derive(Debug)]
pub(super) struct Grid3Cache<V: Copy + Default> {
    slots: Vec<Grid3Slot<V>>,
    mask: usize,
    len: usize,
    growth_failed: bool,
}

impl<V: Copy + Default> Grid3Cache<V> {
    pub(super) fn with_capacity(cap_pow2: usize) -> Self {
        let empty = Grid3Slot {
            occupied: false,
            key: [0; 3],
            val: V::default(),
        };
        let slots = initial_slots(cap_pow2, empty);
        let mask = slots.len().saturating_sub(1);
        Self {
            slots,
            mask,
            len: 0,
            growth_failed: false,
        }
    }

    #[inline(always)]
    pub(super) fn get(&self, key: [i32; 3]) -> Option<V> {
        if self.slots.is_empty() {
            return None;
        }
        let mut idx = hash_coord3(key) & self.mask;
        loop {
            let s = self.slots[idx];
            if !s.occupied {
                return None;
            }
            if s.key == key {
                return Some(s.val);
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline(always)]
    pub(super) fn insert(&mut self, key: [i32; 3], val: V) {
        if self.slots.is_empty() {
            return;
        }
        let mut idx = hash_coord3(key) & self.mask;
        loop {
            let s = self.slots[idx];
            if !s.occupied {
                if needs_growth(self.len, self.slots.len()) {
                    if !self.grow() {
                        return;
                    }
                    idx = hash_coord3(key) & self.mask;
                    continue;
                }
                self.slots[idx] = Grid3Slot {
                    occupied: true,
                    key,
                    val,
                };
                self.len += 1;
                return;
            }
            if s.key == key {
                self.slots[idx].val = val;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) -> bool {
        if self.growth_failed {
            return false;
        }
        let empty = Grid3Slot {
            occupied: false,
            key: [0; 3],
            val: V::default(),
        };
        let Some(mut new_slots) = grown_slots(&self.slots, empty) else {
            self.growth_failed = true;
            return false;
        };
        let new_mask = new_slots.len() - 1;
        for s in &self.slots {
            if s.occupied {
                let mut idx = hash_coord3(s.key) & new_mask;
                while new_slots[idx].occupied {
                    idx = (idx + 1) & new_mask;
                }
                new_slots[idx] = *s;
            }
        }
        self.slots = new_slots;
        self.mask = new_mask;
        true
    }
}

#[derive(Debug, Clone, Copy)]
struct Grid2Slot<V: Copy> {
    occupied: bool,
    key: [i32; 2],
    val: V,
}

/// Flat open-addressed `[i32; 2] -> V` cache.
#[derive(Debug)]
pub(super) struct Grid2Cache<V: Copy + Default> {
    slots: Vec<Grid2Slot<V>>,
    mask: usize,
    len: usize,
    growth_failed: bool,
}

impl<V: Copy + Default> Grid2Cache<V> {
    pub(super) fn with_capacity(cap_pow2: usize) -> Self {
        let empty = Grid2Slot {
            occupied: false,
            key: [0; 2],
            val: V::default(),
        };
        let slots = initial_slots(cap_pow2, empty);
        let mask = slots.len().saturating_sub(1);
        Self {
            slots,
            mask,
            len: 0,
            growth_failed: false,
        }
    }

    #[inline(always)]
    pub(super) fn get(&self, key: [i32; 2]) -> Option<V> {
        if self.slots.is_empty() {
            return None;
        }
        let mut idx = hash_coord2(key) & self.mask;
        loop {
            let s = self.slots[idx];
            if !s.occupied {
                return None;
            }
            if s.key == key {
                return Some(s.val);
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline(always)]
    pub(super) fn insert(&mut self, key: [i32; 2], val: V) {
        if self.slots.is_empty() {
            return;
        }
        let mut idx = hash_coord2(key) & self.mask;
        loop {
            let s = self.slots[idx];
            if !s.occupied {
                if needs_growth(self.len, self.slots.len()) {
                    if !self.grow() {
                        return;
                    }
                    idx = hash_coord2(key) & self.mask;
                    continue;
                }
                self.slots[idx] = Grid2Slot {
                    occupied: true,
                    key,
                    val,
                };
                self.len += 1;
                return;
            }
            if s.key == key {
                self.slots[idx].val = val;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) -> bool {
        if self.growth_failed {
            return false;
        }
        let empty = Grid2Slot {
            occupied: false,
            key: [0; 2],
            val: V::default(),
        };
        let Some(mut new_slots) = grown_slots(&self.slots, empty) else {
            self.growth_failed = true;
            return false;
        };
        let new_mask = new_slots.len() - 1;
        for s in &self.slots {
            if s.occupied {
                let mut idx = hash_coord2(s.key) & new_mask;
                while new_slots[idx].occupied {
                    idx = (idx + 1) & new_mask;
                }
                new_slots[idx] = *s;
            }
        }
        self.slots = new_slots;
        self.mask = new_mask;
        true
    }
}
