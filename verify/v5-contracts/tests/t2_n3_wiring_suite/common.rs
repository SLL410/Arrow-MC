//! Immutable official 26.3 data shared by all modules in this test process.

use std::{path::Path, sync::OnceLock};

use arrow_engine::official::OfficialData;

static OFFICIAL_DATA: OnceLock<OfficialData> = OnceLock::new();

pub fn shared_official_data() -> &'static OfficialData {
    OFFICIAL_DATA.get_or_init(|| {
        // Same manifest-relative repository root and env override policy as
        // t2_official_and_config and t2_engine_contracts, regardless of cwd.
        OfficialData::load_from_env_or_root(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .expect("pinned official 26.3 data")
    })
}
