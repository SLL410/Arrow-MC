//! Assemble the network configuration once from the verified immutable
//! official-data owner. The transport prepares the wire frames before bind.

use crate::{net::ConfigurationPackets, official::OfficialData};

/// Full ordered registries, tags and enabled features. No known-pack elision
/// is requested: the transport advertises an empty known-pack offer and each
/// registry entry must carry its full official data.
pub fn build_configuration_packets(
    official: &OfficialData,
) -> Result<ConfigurationPackets, String> {
    ConfigurationPackets::new(
        official.config_registries().to_vec(),
        official.config_tags().clone(),
        official.enabled_features().clone(),
    )
}
