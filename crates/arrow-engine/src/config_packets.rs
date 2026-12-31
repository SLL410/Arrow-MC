//! Assemble the network configuration once from the verified immutable
//! official-data owner. The transport prepares the wire frames before bind.

use crate::{net::ConfigurationPackets, official::OfficialData};

/// Full ordered registries, tags, enabled features, and the immutable
/// official capture's pack offer. Full source data is always preserved.
pub fn build_configuration_packets(
    official: &OfficialData,
) -> Result<ConfigurationPackets, String> {
    ConfigurationPackets::with_known_packs(
        official.config_registries().to_vec(),
        official.config_tags().clone(),
        official.enabled_features().clone(),
        official.known_packs_offered().to_vec(),
    )
}
