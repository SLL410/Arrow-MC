//! Immutable official 26.3 data shared by all modules in this test process.

use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

use arrow_engine::official::OfficialData;

static OFFICIAL: OnceLock<Arc<OfficialData>> = OnceLock::new();

fn official() -> &'static Arc<OfficialData> {
    OFFICIAL.get_or_init(|| {
        // Same manifest-relative repository root and env override policy as
        // t2_official_and_config and t2_engine_contracts, regardless of cwd.
        Arc::new(
            OfficialData::load_from_env_or_root(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
            )
            .expect("pinned official 26.3 data"),
        )
    })
}

pub fn shared_official_data() -> &'static OfficialData {
    official().as_ref()
}

pub fn shared_official_arc() -> Arc<OfficialData> {
    Arc::clone(official())
}
