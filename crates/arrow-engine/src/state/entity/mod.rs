//! Single generational entity authority, shared by all non-player kinds.
//! The world owns the derived spatial index; only touched slots are staged.
mod records;
mod store;

pub use records::{
    DropEntityRecord, DropSaveRecord, EntityRecord, LivingEntityRecord, LivingSaveRecord,
    PersistedDrop, ProjectileEntityRecord, ProjectileSaveRecord,
};
pub use store::{EntityStage, EntityStore, PreparedDropRestore};
