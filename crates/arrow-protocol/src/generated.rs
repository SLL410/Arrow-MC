//! Build-time generated 26.3 packet IDs, registry IDs, and block-state tables,
//! plus runtime report parsing utilities for official `generated/reports/*.json`.

use serde_json::Value;
use std::collections::BTreeMap;

use crate::state::{PacketDirection, ProtocolState};
use crate::types::{ProtocolError, ProtocolResult};

include!(concat!(env!("OUT_DIR"), "/generated_protocol.rs"));

pub use blocks::{
    block_name_for_state, block_state_info, block_state_property, block_state_range,
    default_state_id, resolve_block_state,
};

/// Looks up a packet ID by protocol state, direction, and resource name
/// (accepts `"minecraft:add_entity"` or `"add_entity"`).
pub fn packet_id(
    state: ProtocolState,
    direction: PacketDirection,
    resource_name: &str,
) -> Option<i32> {
    match (state, direction) {
        (ProtocolState::Handshake, PacketDirection::Serverbound) => {
            packet_ids::handshake::serverbound::by_name(resource_name)
        }
        (ProtocolState::Handshake, PacketDirection::Clientbound) => None,
        (ProtocolState::Status, PacketDirection::Clientbound) => {
            packet_ids::status::clientbound::by_name(resource_name)
        }
        (ProtocolState::Status, PacketDirection::Serverbound) => {
            packet_ids::status::serverbound::by_name(resource_name)
        }
        (ProtocolState::Login, PacketDirection::Clientbound) => {
            packet_ids::login::clientbound::by_name(resource_name)
        }
        (ProtocolState::Login, PacketDirection::Serverbound) => {
            packet_ids::login::serverbound::by_name(resource_name)
        }
        (ProtocolState::Configuration, PacketDirection::Clientbound) => {
            packet_ids::configuration::clientbound::by_name(resource_name)
        }
        (ProtocolState::Configuration, PacketDirection::Serverbound) => {
            packet_ids::configuration::serverbound::by_name(resource_name)
        }
        (ProtocolState::Play, PacketDirection::Clientbound) => {
            packet_ids::play::clientbound::by_name(resource_name)
        }
        (ProtocolState::Play, PacketDirection::Serverbound) => {
            packet_ids::play::serverbound::by_name(resource_name)
        }
    }
}

/// Looks up the resource name for a packet ID in the given state and direction.
pub fn packet_name(
    state: ProtocolState,
    direction: PacketDirection,
    id: i32,
) -> Option<&'static str> {
    match (state, direction) {
        (ProtocolState::Handshake, PacketDirection::Serverbound) => {
            packet_ids::handshake::serverbound::by_id(id)
        }
        (ProtocolState::Handshake, PacketDirection::Clientbound) => None,
        (ProtocolState::Status, PacketDirection::Clientbound) => {
            packet_ids::status::clientbound::by_id(id)
        }
        (ProtocolState::Status, PacketDirection::Serverbound) => {
            packet_ids::status::serverbound::by_id(id)
        }
        (ProtocolState::Login, PacketDirection::Clientbound) => {
            packet_ids::login::clientbound::by_id(id)
        }
        (ProtocolState::Login, PacketDirection::Serverbound) => {
            packet_ids::login::serverbound::by_id(id)
        }
        (ProtocolState::Configuration, PacketDirection::Clientbound) => {
            packet_ids::configuration::clientbound::by_id(id)
        }
        (ProtocolState::Configuration, PacketDirection::Serverbound) => {
            packet_ids::configuration::serverbound::by_id(id)
        }
        (ProtocolState::Play, PacketDirection::Clientbound) => {
            packet_ids::play::clientbound::by_id(id)
        }
        (ProtocolState::Play, PacketDirection::Serverbound) => {
            packet_ids::play::serverbound::by_id(id)
        }
    }
}

/// Runtime parser for official Minecraft data-generator JSON reports
/// (`generated/reports/{packets,registries,blocks}.json`).
pub mod reports {
    use super::*;

    /// Parsed representation of `generated/reports/packets.json`.
    #[derive(Debug, Clone, Default)]
    pub struct PacketsReport {
        /// Map: `phase -> direction -> resource_id -> protocol_id`.
        pub phases: BTreeMap<String, BTreeMap<String, BTreeMap<String, i32>>>,
    }

    impl PacketsReport {
        pub fn from_json_str(json: &str) -> ProtocolResult<Self> {
            let root: Value = serde_json::from_str(json)
                .map_err(|e| ProtocolError::Nbt(format!("invalid packets.json: {e}")))?;
            let Some(root_obj) = root.as_object() else {
                return Err(ProtocolError::Nbt(
                    "packets.json root must be an object".into(),
                ));
            };

            let mut phases = BTreeMap::new();
            for (phase, phase_val) in root_obj {
                let mut dirs = BTreeMap::new();
                if let Some(phase_obj) = phase_val.as_object() {
                    for (dir, dir_val) in phase_obj {
                        let mut entries = BTreeMap::new();
                        if let Some(dir_obj) = dir_val.as_object() {
                            for (pkt_name, pkt_val) in dir_obj {
                                if let Some(pid) =
                                    pkt_val.get("protocol_id").and_then(Value::as_i64)
                                {
                                    entries.insert(pkt_name.clone(), pid as i32);
                                }
                            }
                        }
                        dirs.insert(dir.clone(), entries);
                    }
                }
                phases.insert(phase.clone(), dirs);
            }
            Ok(Self { phases })
        }

        pub fn get(&self, state: ProtocolState, dir: PacketDirection, name: &str) -> Option<i32> {
            let dir_map = self
                .phases
                .get(state.as_report_key())?
                .get(dir.as_report_key())?;
            if let Some(&id) = dir_map.get(name) {
                return Some(id);
            }
            if !name.contains(':') {
                return dir_map.get(&format!("minecraft:{name}")).copied();
            }
            None
        }
    }

    /// Parsed representation of `generated/reports/registries.json`.
    #[derive(Debug, Clone, Default)]
    pub struct RegistriesReport {
        pub protocol_ids: BTreeMap<String, i32>,
        pub entries: BTreeMap<String, BTreeMap<String, i32>>,
    }

    impl RegistriesReport {
        pub fn from_json_str(json: &str) -> ProtocolResult<Self> {
            let root: Value = serde_json::from_str(json)
                .map_err(|e| ProtocolError::Nbt(format!("invalid registries.json: {e}")))?;
            let Some(root_obj) = root.as_object() else {
                return Err(ProtocolError::Nbt(
                    "registries.json root must be an object".into(),
                ));
            };

            let mut protocol_ids = BTreeMap::new();
            let mut entries = BTreeMap::new();
            for (reg_name, reg_val) in root_obj {
                if let Some(pid) = reg_val.get("protocol_id").and_then(Value::as_i64) {
                    protocol_ids.insert(reg_name.clone(), pid as i32);
                }
                let mut map = BTreeMap::new();
                if let Some(ent_obj) = reg_val.get("entries").and_then(Value::as_object) {
                    for (entry_name, entry_val) in ent_obj {
                        if let Some(pid) = entry_val.get("protocol_id").and_then(Value::as_i64) {
                            map.insert(entry_name.clone(), pid as i32);
                        }
                    }
                }
                entries.insert(reg_name.clone(), map);
            }
            Ok(Self {
                protocol_ids,
                entries,
            })
        }

        pub fn entry_id(&self, registry: &str, entry: &str) -> Option<i32> {
            self.entries.get(registry)?.get(entry).copied()
        }
    }

    /// Parsed representation of `generated/reports/blocks.json`.
    #[derive(Debug, Clone, Default)]
    pub struct BlocksReport {
        pub default_states: BTreeMap<String, i32>,
        pub state_to_block: BTreeMap<i32, String>,
        pub state_count: usize,
    }

    impl BlocksReport {
        pub fn from_json_str(json: &str) -> ProtocolResult<Self> {
            let root: Value = serde_json::from_str(json)
                .map_err(|e| ProtocolError::Nbt(format!("invalid blocks.json: {e}")))?;
            let Some(root_obj) = root.as_object() else {
                return Err(ProtocolError::Nbt(
                    "blocks.json root must be an object".into(),
                ));
            };

            let mut default_states = BTreeMap::new();
            let mut state_to_block = BTreeMap::new();
            let mut max_id = -1i32;

            for (block_name, block_val) in root_obj {
                if let Some(states) = block_val.get("states").and_then(Value::as_array) {
                    let mut first_id = None;
                    let mut def_id = None;
                    for st in states {
                        if let Some(id) = st.get("id").and_then(Value::as_i64) {
                            let id = id as i32;
                            first_id.get_or_insert(id);
                            max_id = max_id.max(id);
                            state_to_block.insert(id, block_name.clone());
                            if st.get("default").and_then(Value::as_bool).unwrap_or(false) {
                                def_id = Some(id);
                            }
                        }
                    }
                    if let Some(chosen) = def_id.or(first_id) {
                        default_states.insert(block_name.clone(), chosen);
                    }
                }
            }

            let state_count = if max_id >= 0 {
                (max_id as usize) + 1
            } else {
                0
            };
            Ok(Self {
                default_states,
                state_to_block,
                state_count,
            })
        }
    }
}
