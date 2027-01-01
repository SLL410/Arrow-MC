//! Server startup settings. This module performs configuration I/O only;
//! authoritative Minecraft data loading remains in `official/`.

use std::collections::BTreeSet;
use std::env;
use std::fmt::Display;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::sdk::TrustedNativePlugin;

/// Explicit opt-in world persistence format. Existing configurations retain
/// the original JSON startup and save path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldStorageFormat {
    #[default]
    JsonBootstrap,
    ArwV2Wal,
}

impl WorldStorageFormat {
    fn is_json_bootstrap(&self) -> bool {
        *self == Self::JsonBootstrap
    }
}

const fn default_startup_chunk_radius() -> u8 {
    1
}

fn is_default_startup_chunk_radius(radius: &u8) -> bool {
    *radius == default_startup_chunk_radius()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineConfig {
    pub bind_addr: SocketAddr,
    pub world_path: PathBuf,
    pub world_seed: i64,
    pub plugins_dir: PathBuf,
    pub generated_dir: PathBuf,
    pub tick_rate_hz: u32,
    pub view_distance: u8,
    /// Chebyshev radius of the immutable startup catalog. Radius 1 retains
    /// the original courtyard and ARW baseline bytes; larger areas are not
    /// runtime loading. The canonical ARW baseline binds this world identity.
    #[serde(
        default = "default_startup_chunk_radius",
        skip_serializing_if = "is_default_startup_chunk_radius"
    )]
    pub startup_chunk_radius: u8,
    pub max_players: usize,
    pub offline_login: bool,
    /// Operator identities resolved only after authenticated admission.
    pub operator_uuids: BTreeSet<Uuid>,
    /// Restricted loopback-only offline test operator allowlist (not authentication).
    pub loopback_offline_operator_uuids: BTreeSet<Uuid>,
    /// Explicit operator-approved native libraries. Never scan plugins_dir.
    pub trusted_plugins: Vec<TrustedNativePlugin>,
    pub network: NetworkLimits,
    pub runtime: RuntimeLimits,
    #[serde(default, skip_serializing_if = "WorldStorageFormat::is_json_bootstrap")]
    pub storage_format: WorldStorageFormat,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            // Development startup is local unless an operator explicitly binds
            // a public address. These are settings, not measured capabilities.
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 25565),
            world_path: PathBuf::from("world"),
            world_seed: 0,
            plugins_dir: PathBuf::from("plugins"),
            generated_dir: PathBuf::from("generated"),
            tick_rate_hz: 20,
            view_distance: 10,
            startup_chunk_radius: default_startup_chunk_radius(),
            max_players: 300,
            offline_login: false,
            operator_uuids: BTreeSet::new(),
            loopback_offline_operator_uuids: BTreeSet::new(),
            trusted_plugins: Vec::new(),
            network: NetworkLimits::default(),
            runtime: RuntimeLimits::default(),
            storage_format: WorldStorageFormat::JsonBootstrap,
        }
    }
}

pub const DEFAULT_MAX_OUTBOUND_BYTES: usize = 4 * 1024 * 1024;

/// D-008/R-161 initial configured queue limits; not measured capacity claims.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkLimits {
    /// Validated transport admission cap; also the N2 SDK player-snapshot cap.
    pub max_connections: usize,
    /// Bound on each of the socket inbox and scheduler inbox stages.
    pub per_conn_inbox: usize,
    pub max_per_conn_tick: usize,
    pub max_global_tick: usize,
    pub critical_cap: usize,
    pub visual_cap: usize,
    /// Logical encoded bytes retained, queued or awaiting a successful flush.
    pub max_outbound_bytes: usize,
    pub negotiation_timeout_ms: u64,
    pub compression_threshold: Option<usize>,
}

impl Default for NetworkLimits {
    fn default() -> Self {
        Self {
            max_connections: 512,
            per_conn_inbox: 64,
            max_per_conn_tick: 16,
            max_global_tick: 2048,
            critical_cap: 2048,
            visual_cap: 512,
            max_outbound_bytes: DEFAULT_MAX_OUTBOUND_BYTES,
            negotiation_timeout_ms: 15000,
            compression_threshold: Some(256),
        }
    }
}

impl NetworkLimits {
    fn validate(&self, max_players: usize) -> Result<(), ConfigError> {
        if self.max_connections < max_players
            || self.max_connections > tokio::sync::Semaphore::MAX_PERMITS
        {
            return Err(ConfigError::Invalid {
                field: "network.max_connections",
                detail: "must accommodate configured players and fit the transport permit limit"
                    .into(),
            });
        }
        if self.per_conn_inbox == 0
            || self.max_per_conn_tick == 0
            || self.max_per_conn_tick > self.per_conn_inbox
            || self.max_global_tick < self.max_per_conn_tick
            || self.critical_cap == 0
            || self.visual_cap == 0
            || self.max_outbound_bytes == 0
            || self.negotiation_timeout_ms == 0
        {
            return Err(ConfigError::Invalid {
                field: "network",
                detail:
                    "queue capacities, per-tick budgets and timeout must be positive and ordered"
                        .into(),
            });
        }
        if self
            .compression_threshold
            .is_some_and(|value| i32::try_from(value).is_err())
        {
            return Err(ConfigError::Invalid {
                field: "network.compression_threshold",
                detail: "must fit the signed protocol value, or null to disable compression".into(),
            });
        }
        Ok(())
    }
}

/// D-008/R-161 initial unmeasured runtime queue limits and stop deadline.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeLimits {
    pub persist_cap: usize,
    pub bg_cap: usize,
    pub neighbor_cap: usize,
    pub stop_timeout_ms: u64,
    /// Initial unmeasured history of 1200 ticks (60 s at target 20 Hz).
    pub tick_history_capacity: NonZeroUsize,
    /// Initial unmeasured maximum neighbor dispatches per tick.
    pub neighbor_dispatch_budget: usize,
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            persist_cap: 1024,
            bg_cap: 128,
            neighbor_cap: 4096,
            stop_timeout_ms: 10000,
            tick_history_capacity: NonZeroUsize::new(1200)
                .expect("positive initial history capacity"),
            neighbor_dispatch_budget: 256,
        }
    }
}

impl RuntimeLimits {
    fn validate(&self) -> Result<(), ConfigError> {
        if self.persist_cap == 0
            || self.bg_cap == 0
            || self.neighbor_cap == 0
            || self.stop_timeout_ms == 0
        {
            return Err(ConfigError::Invalid {
                field: "runtime",
                detail:
                    "persistence, background, neighbor capacities and stop timeout must be positive"
                        .into(),
            });
        }
        if !(1..=self.neighbor_cap).contains(&self.neighbor_dispatch_budget) {
            return Err(ConfigError::Invalid {
                field: "runtime.neighbor_dispatch_budget",
                detail: "must be in 1..=runtime.neighbor_cap".into(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot read server config {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot parse server config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("cannot read environment variable {key}: {source}")]
    Environment {
        key: &'static str,
        #[source]
        source: env::VarError,
    },
    #[error("invalid config setting {field}: {detail}")]
    Invalid { field: &'static str, detail: String },
}

impl EngineConfig {
    /// Explicit CLI replacement of the restricted offline test allowlist.
    /// UUID parsing stays in the configuration boundary.
    pub fn set_loopback_offline_operator_uuids(
        &mut self,
        values: Vec<String>,
    ) -> Result<(), ConfigError> {
        let mut parsed = BTreeSet::new();
        for value in values {
            let uuid = Uuid::parse_str(&value).map_err(|error| ConfigError::Invalid {
                field: "loopback_offline_operator_uuids",
                detail: error.to_string(),
            })?;
            if !parsed.insert(uuid) {
                return Err(ConfigError::Invalid {
                    field: "loopback_offline_operator_uuids",
                    detail: "duplicate UUID".into(),
                });
            }
        }
        self.loopback_offline_operator_uuids = parsed;
        Ok(())
    }

    /// Explicit CLI manifest path. It must contain a JSON array of actual
    /// trusted plugin specifications, never a directory scan.
    pub fn load_trusted_native_manifest(&mut self, path: &Path) -> Result<(), ConfigError> {
        let bytes = std::fs::read(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let plugins = serde_json::from_slice(&bytes).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        self.trusted_plugins = plugins;
        Ok(())
    }

    /// Repeatable singular CLI manifest paths. Each must contain exactly one
    /// trusted native plugin specification; no implicit path or digest.
    pub fn load_trusted_native_manifests(&mut self, paths: &[PathBuf]) -> Result<(), ConfigError> {
        let mut plugins = Vec::with_capacity(paths.len());
        for path in paths {
            let bytes = std::fs::read(path).map_err(|source| ConfigError::Read {
                path: path.clone(),
                source,
            })?;
            let plugin: TrustedNativePlugin =
                serde_json::from_slice(&bytes).map_err(|source| ConfigError::Parse {
                    path: path.clone(),
                    source,
                })?;
            plugins.push(plugin);
        }
        self.trusted_plugins = plugins;
        Ok(())
    }

    /// Apply defaults, then JSON settings, then environment overrides.
    /// The executable may apply explicit CLI flags after this call and must
    /// validate the combined configuration before bootstrapping.
    pub fn load(config_path: Option<&Path>) -> Result<Self, ConfigError> {
        let mut config = match config_path {
            Some(path) => {
                let bytes = std::fs::read(path).map_err(|source| ConfigError::Read {
                    path: path.to_path_buf(),
                    source,
                })?;
                serde_json::from_slice(&bytes).map_err(|source| ConfigError::Parse {
                    path: path.to_path_buf(),
                    source,
                })?
            }
            None => Self::default(),
        };
        override_parsed("ARROW_BIND", &mut config.bind_addr)?;
        override_path("ARROW_WORLD", &mut config.world_path);
        override_parsed("ARROW_SEED", &mut config.world_seed)?;
        override_path("ARROW_PLUGINS_DIR", &mut config.plugins_dir);
        override_path("ARROW_OFFICIAL_GENERATED", &mut config.generated_dir);
        override_parsed("ARROW_TICK_RATE_HZ", &mut config.tick_rate_hz)?;
        override_parsed("ARROW_VIEW_DISTANCE", &mut config.view_distance)?;
        override_parsed(
            "ARROW_STARTUP_CHUNK_RADIUS",
            &mut config.startup_chunk_radius,
        )?;
        override_parsed("ARROW_MAX_PLAYERS", &mut config.max_players)?;
        override_parsed("ARROW_OFFLINE_LOGIN", &mut config.offline_login)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        for (field, value) in [
            ("world_path", &self.world_path),
            ("plugins_dir", &self.plugins_dir),
            ("generated_dir", &self.generated_dir),
        ] {
            if value.as_os_str().is_empty() {
                return Err(ConfigError::Invalid {
                    field,
                    detail: "path must not be empty".into(),
                });
            }
        }
        if self.tick_rate_hz != 20 {
            return Err(ConfigError::Invalid {
                field: "tick_rate_hz",
                detail: "N1/N2 uses the 50 ms (20 Hz) tick schedule".into(),
            });
        }
        if !(2..=32).contains(&self.view_distance) {
            return Err(ConfigError::Invalid {
                field: "view_distance",
                detail: "configured chunk view distance must be 2 through 32".into(),
            });
        }
        if !(1..=16).contains(&self.startup_chunk_radius) {
            return Err(ConfigError::Invalid {
                field: "startup_chunk_radius",
                detail: "startup chunk radius must be 1 through 16".into(),
            });
        }
        if self.max_players == 0 || i32::try_from(self.max_players).is_err() {
            return Err(ConfigError::Invalid {
                field: "max_players",
                detail: "must be positive and fit the signed protocol count".into(),
            });
        }
        if !self.operator_uuids.is_empty() {
            return Err(ConfigError::Invalid {
                field: "operator_uuids",
                detail: "online authentication is not enabled in N2; authenticated operator UUIDs cannot be honored; use explicit restricted loopback offline policy only for offline testing".into(),
            });
        }
        if self.offline_login && !self.bind_addr.ip().is_loopback() {
            return Err(ConfigError::Invalid {
                field: "offline_login",
                detail: "unauthenticated N1/N2 login is restricted to loopback binding".into(),
            });
        }
        self.network.validate(self.max_players)?;
        self.runtime.validate()?;
        Ok(())
    }
}

fn override_path(key: &str, destination: &mut PathBuf) {
    if let Some(value) = env::var_os(key) {
        *destination = PathBuf::from(value);
    }
}

fn override_parsed<T>(key: &'static str, destination: &mut T) -> Result<(), ConfigError>
where
    T: FromStr,
    T::Err: Display,
{
    match env::var(key) {
        Ok(value) => {
            *destination = value.parse::<T>().map_err(|error| ConfigError::Invalid {
                field: key,
                detail: error.to_string(),
            })?;
            Ok(())
        }
        Err(env::VarError::NotPresent) => Ok(()),
        Err(source) => Err(ConfigError::Environment { key, source }),
    }
}

#[cfg(test)]
mod startup_radius_tests {
    use super::*;

    #[test]
    fn startup_radius_defaults_and_bounds() {
        let legacy: EngineConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.startup_chunk_radius, 1);
        assert!(
            serde_json::to_value(&legacy)
                .unwrap()
                .get("startup_chunk_radius")
                .is_none()
        );
        for radius in [1, 2, 16] {
            let config = EngineConfig {
                startup_chunk_radius: radius,
                ..EngineConfig::default()
            };
            config.validate().unwrap();
            let serialized = serde_json::to_vec(&config).unwrap();
            let restored: EngineConfig = serde_json::from_slice(&serialized).unwrap();
            assert_eq!(restored.startup_chunk_radius, radius);
        }
        for radius in [0, 17, u8::MAX] {
            let config = EngineConfig {
                startup_chunk_radius: radius,
                ..EngineConfig::default()
            };
            assert!(matches!(
                config.validate(),
                Err(ConfigError::Invalid {
                    field: "startup_chunk_radius",
                    ..
                })
            ));
        }
    }
}
