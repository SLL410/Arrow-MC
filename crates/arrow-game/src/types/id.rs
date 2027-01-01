use serde::{Deserialize, Serialize};

macro_rules! id {
    ($name:ident, $repr:ty) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub $repr);
    };
}

id!(BlockStateId, u32);
id!(BlockId, u32);
id!(ItemId, u32);
id!(EnchantId, u16);
id!(EntityTypeId, u16);
id!(MobEffectId, u16);
id!(PlayerId, u64);
id!(EntityId, u64);
id!(EntityGen, u32);

impl BlockStateId {
    pub const AIR: Self = Self(0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EntityKey {
    pub id: EntityId,
    pub r#gen: EntityGen,
}

/// Each revision only describes its own state owner or lifecycle.
macro_rules! revision {
    ($name:ident) => {
        id!($name, u64);

        impl $name {
            /// Do not wrap: an exhausted generation cannot safely be reused.
            #[must_use]
            pub const fn next(self) -> Self {
                Self(self.0.checked_add(1).expect("revision exhausted"))
            }
        }
    };
}

revision!(WorldRev);
revision!(ChunkRev);
revision!(InventoryRev);
revision!(BlockEntityGen);
revision!(ConnGen);
revision!(SaveGen);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    pub fn chunk_pos(self) -> ChunkPos {
        ChunkPos::new(self.x.div_euclid(16), self.z.div_euclid(16))
    }

    /// Local horizontal coordinates, with an absolute world height.
    pub fn local_pos(self) -> Option<LocalPos> {
        LocalPos::new(
            self.x.rem_euclid(16) as u8,
            i16::try_from(self.y).ok()?,
            self.z.rem_euclid(16) as u8,
        )
    }

    pub fn distance_sq(self, other: Self) -> f64 {
        // Convert before subtracting so opposite i32 extremes cannot overflow.
        let dx = f64::from(self.x) - f64::from(other.x);
        let dy = f64::from(self.y) - f64::from(other.y);
        let dz = f64::from(self.z) - f64::from(other.z);
        dx * dx + dy * dy + dz * dz
    }

    pub fn offset(self, dx: i32, dy: i32, dz: i32) -> Option<Self> {
        Some(Self::new(
            self.x.checked_add(dx)?,
            self.y.checked_add(dy)?,
            self.z.checked_add(dz)?,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ChunkPos {
    pub x: i32,
    pub z: i32,
}

impl ChunkPos {
    pub const fn new(x: i32, z: i32) -> Self {
        Self { x, z }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LocalPos {
    pub x: u8,
    pub y: i16,
    pub z: u8,
}

impl LocalPos {
    pub const fn new(x: u8, y: i16, z: u8) -> Option<Self> {
        if x < 16 && z < 16 && y >= -64 && y < 320 {
            Some(Self { x, y, z })
        } else {
            None
        }
    }

    /// Relative section index in the Overworld height range [-64, 320).
    pub fn section_index(self) -> Option<usize> {
        // Fields are public (including deserialization); check again at indexing.
        Self::new(self.x, self.y, self.z)?;
        Some(((self.y + 64) / 16) as usize)
    }

    /// X varies fastest, then Z, then section-local Y.
    pub fn section_block_index(self) -> Option<usize> {
        Self::new(self.x, self.y, self.z)?;
        Some(
            ((self.y.rem_euclid(16) as usize) << 8)
                | (usize::from(self.z) << 4)
                | usize::from(self.x),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Vec3d {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3d {
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub fn distance_sq(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rotation {
    pub yaw: f32,
    pub pitch: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum GameMode {
    Survival,
    Creative,
    Adventure,
    Spectator,
}
