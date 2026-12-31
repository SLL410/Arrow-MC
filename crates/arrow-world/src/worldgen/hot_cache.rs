//! Flat, open-addressed, zero-pointer-chasing memoization caches for worldgen hotpaths.
//!
//! All tables are strictly point-lookup caches (never iterated), preserving
//! 100% deterministic vanilla 26.3 output while eliminating `BTreeMap` node
//! allocations and O(log N) tree traversals inside per-chunk loops.

const EMPTY_NODE: u32 = u32::MAX;

#[inline(always)]
fn mix_u64(mut x: u64) -> u64 {
    x = x.wrapping_mul(0x517c_c1b7_2722_0a95);
    x ^= x >> 32;
    x.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

#[inline(always)]
fn hash_node_coord(id: u32, p: [i32; 3]) -> usize {
    let a = (u64::from(id) << 32) | u64::from(p[0] as u32);
    let b = (u64::from(p[1] as u32) << 32) | u64::from(p[2] as u32);
    (mix_u64(a) ^ mix_u64(b.rotate_left(17))) as usize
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
    node: u32,
    pos: [i32; 3],
    val: f32,
}

impl NodeSlot {
    const EMPTY: Self = Self {
        node: EMPTY_NODE,
        pos: [0; 3],
        val: 0.0,
    };
}

/// Flat open-addressed `(DensityNodeId, [i32; 3]) -> f32` memoization table.
pub(super) struct NodeCoordCache {
    slots: Vec<NodeSlot>,
    mask: usize,
    len: usize,
}

impl NodeCoordCache {
    pub(super) fn with_capacity(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(64);
        Self {
            slots: vec![NodeSlot::EMPTY; cap],
            mask: cap - 1,
            len: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill(NodeSlot::EMPTY);
            self.len = 0;
        }
    }

    #[inline(always)]
    pub(super) fn get(&self, id: usize, pos: [i32; 3]) -> Option<f32> {
        let node = id as u32;
        let mut idx = hash_node_coord(node, pos) & self.mask;
        loop {
            let s = self.slots[idx];
            if s.node == EMPTY_NODE {
                return None;
            }
            if s.node == node && s.pos == pos {
                return Some(s.val);
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline(always)]
    pub(super) fn insert(&mut self, id: usize, pos: [i32; 3], val: f32) {
        if (self.len + 1) * 10 >= self.slots.len() * 7 {
            self.grow();
        }
        let node = id as u32;
        let mut idx = hash_node_coord(node, pos) & self.mask;
        loop {
            let s = &mut self.slots[idx];
            if s.node == EMPTY_NODE {
                *s = NodeSlot { node, pos, val };
                self.len += 1;
                return;
            }
            if s.node == node && s.pos == pos {
                s.val = val;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(64);
        let new_mask = new_cap - 1;
        let mut new_slots = vec![NodeSlot::EMPTY; new_cap];
        for s in &self.slots {
            if s.node != EMPTY_NODE {
                let mut idx = hash_node_coord(s.node, s.pos) & new_mask;
                while new_slots[idx].node != EMPTY_NODE {
                    idx = (idx + 1) & new_mask;
                }
                new_slots[idx] = *s;
            }
        }
        self.slots = new_slots;
        self.mask = new_mask;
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
}

impl<V: Copy + Default> Grid3Cache<V> {
    pub(super) fn with_capacity(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(64);
        let empty = Grid3Slot {
            occupied: false,
            key: [0; 3],
            val: V::default(),
        };
        Self {
            slots: vec![empty; cap],
            mask: cap - 1,
            len: 0,
        }
    }

    #[inline(always)]
    pub(super) fn get(&self, key: [i32; 3]) -> Option<V> {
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
        if (self.len + 1) * 10 >= self.slots.len() * 7 {
            self.grow();
        }
        let mut idx = hash_coord3(key) & self.mask;
        loop {
            let s = &mut self.slots[idx];
            if !s.occupied {
                *s = Grid3Slot {
                    occupied: true,
                    key,
                    val,
                };
                self.len += 1;
                return;
            }
            if s.key == key {
                s.val = val;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(64);
        let new_mask = new_cap - 1;
        let empty = Grid3Slot {
            occupied: false,
            key: [0; 3],
            val: V::default(),
        };
        let mut new_slots = vec![empty; new_cap];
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
}

impl<V: Copy + Default> Grid2Cache<V> {
    pub(super) fn with_capacity(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(64);
        let empty = Grid2Slot {
            occupied: false,
            key: [0; 2],
            val: V::default(),
        };
        Self {
            slots: vec![empty; cap],
            mask: cap - 1,
            len: 0,
        }
    }

    #[inline(always)]
    pub(super) fn get(&self, key: [i32; 2]) -> Option<V> {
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
        if (self.len + 1) * 10 >= self.slots.len() * 7 {
            self.grow();
        }
        let mut idx = hash_coord2(key) & self.mask;
        loop {
            let s = &mut self.slots[idx];
            if !s.occupied {
                *s = Grid2Slot {
                    occupied: true,
                    key,
                    val,
                };
                self.len += 1;
                return;
            }
            if s.key == key {
                s.val = val;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(64);
        let new_mask = new_cap - 1;
        let empty = Grid2Slot {
            occupied: false,
            key: [0; 2],
            val: V::default(),
        };
        let mut new_slots = vec![empty; new_cap];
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
    }
}
