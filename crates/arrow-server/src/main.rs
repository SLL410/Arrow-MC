#![forbid(unsafe_code)]
//! Arrow v5 Minecraft 26.3 server entry point. All engine lifecycle and game
//! state ownership remain in arrow-engine.

use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use arrow_engine::config::{EngineConfig, WorldStorageFormat};
use arrow_engine::engine::ArrowEngine;

#[derive(Default)]
struct Cli {
    config: Option<PathBuf>,
    bind: Option<SocketAddr>,
    world: Option<PathBuf>,
    seed: Option<i64>,
    plugins_dir: Option<PathBuf>,
    generated_dir: Option<PathBuf>,
    view_distance: Option<u8>,
    storage_format: Option<WorldStorageFormat>,
    // Outer None means no CLI override; Some(None) explicitly disables compression.
    compression_threshold: Option<Option<usize>>,
    offline_login: bool,
    loopback_offline_operator_uuids: Vec<String>,
    trusted_native_plugins: Option<PathBuf>,
    trusted_native_plugin: Vec<PathBuf>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn set_once<T>(slot: &mut Option<T>, value: T, name: &str) -> io::Result<()> {
    if slot.is_some() {
        return Err(invalid(format!("duplicate option {name}")));
    }
    *slot = Some(value);
    Ok(())
}

fn parsed<T>(value: OsString, flag: &str) -> io::Result<T>
where
    T: FromStr,
    T::Err: Display,
{
    let value = value
        .into_string()
        .map_err(|_| invalid(format!("{flag}: invalid UTF-8")))?;
    value
        .parse()
        .map_err(|error| invalid(format!("{flag}: {error}")))
}

impl Cli {
    fn parse(mut arguments: impl Iterator<Item = OsString>) -> io::Result<Self> {
        let mut cli = Self::default();
        while let Some(flag) = arguments.next() {
            let name = flag.to_str().ok_or_else(|| invalid("non-UTF-8 option"))?;
            if name == "--offline-login" {
                if cli.offline_login {
                    return Err(invalid("duplicate option --offline-login"));
                }
                cli.offline_login = true;
                continue;
            }
            let value = arguments
                .next()
                .ok_or_else(|| invalid(format!("{name}: missing value")))?;
            match name {
                "--config" => set_once(&mut cli.config, value.into(), name)?,
                "--bind" => set_once(&mut cli.bind, parsed(value, name)?, name)?,
                "--world" | "--data-dir" => set_once(&mut cli.world, value.into(), name)?,
                "--seed" => set_once(&mut cli.seed, parsed(value, name)?, name)?,
                "--plugins-dir" => set_once(&mut cli.plugins_dir, value.into(), name)?,
                "--generated-dir" => set_once(&mut cli.generated_dir, value.into(), name)?,
                "--view-distance" => set_once(&mut cli.view_distance, parsed(value, name)?, name)?,
                "--storage-format" => {
                    let format = match value.to_str() {
                        Some("json_bootstrap") => WorldStorageFormat::JsonBootstrap,
                        Some("arw_v2_wal") => WorldStorageFormat::ArwV2Wal,
                        _ => {
                            return Err(invalid(
                                "--storage-format must be json_bootstrap or arw_v2_wal",
                            ));
                        }
                    };
                    set_once(&mut cli.storage_format, format, name)?;
                }
                "--compression-threshold" => {
                    let threshold = if matches!(value.to_str(), Some("off" | "none")) {
                        None
                    } else {
                        Some(parsed(value, name)?)
                    };
                    set_once(&mut cli.compression_threshold, threshold, name)?;
                }
                "--loopback-offline-op-uuid" => cli.loopback_offline_operator_uuids.push(
                    value
                        .into_string()
                        .map_err(|_| invalid(format!("{name}: invalid UTF-8")))?,
                ),
                "--trusted-native-plugins" => {
                    set_once(&mut cli.trusted_native_plugins, value.into(), name)?
                }
                "--trusted-native-plugin" => cli.trusted_native_plugin.push(value.into()),
                _ => return Err(invalid(format!("unknown option {name}"))),
            }
        }
        Ok(cli)
    }

    fn engine_config(self) -> Result<EngineConfig, Box<dyn Error>> {
        let mut config = EngineConfig::load(self.config.as_deref())?;
        if let Some(value) = self.bind {
            config.bind_addr = value;
        }
        if let Some(value) = self.world {
            config.world_path = value;
        }
        if let Some(value) = self.seed {
            config.world_seed = value;
        }
        if let Some(value) = self.plugins_dir {
            config.plugins_dir = value;
        }
        if let Some(value) = self.generated_dir {
            config.generated_dir = value;
        }
        if let Some(value) = self.view_distance {
            config.view_distance = value;
        }
        if let Some(value) = self.storage_format {
            config.storage_format = value;
        }
        if let Some(value) = self.compression_threshold {
            config.network.compression_threshold = value;
        }
        if self.offline_login {
            config.offline_login = true;
        }
        if !self.loopback_offline_operator_uuids.is_empty() {
            config.set_loopback_offline_operator_uuids(self.loopback_offline_operator_uuids)?;
        }
        if self.trusted_native_plugins.is_some() && !self.trusted_native_plugin.is_empty() {
            return Err(invalid("choose one --trusted-native-plugins array or repeat --trusted-native-plugin object manifests").into());
        }
        if let Some(path) = self.trusted_native_plugins {
            config.load_trusted_native_manifest(&path)?;
        } else if !self.trusted_native_plugin.is_empty() {
            config.load_trusted_native_manifests(&self.trusted_native_plugin)?;
        }
        config.validate()?;
        Ok(config)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();

    if arguments.len() == 1 && arguments[0] == OsStr::new("--engine-id") {
        // Must not read configuration, bind a socket, or open an asset for
        // binary identity probing.
        println!("{}", arrow_engine::ENGINE_ID);
        return Ok(());
    }
    if arguments.len() == 1 && arguments[0] == OsStr::new("--help") {
        println!(
            "arrow-server [--config PATH] [--bind IP:PORT] [--data-dir PATH | --world PATH] [--seed I64] [--plugins-dir PATH] [--generated-dir PATH] [--view-distance U8] [--storage-format json_bootstrap|arw_v2_wal] [--compression-threshold N|off] [--offline-login] [--loopback-offline-op-uuid UUID]... [--trusted-native-plugin MANIFEST_JSON]... | [--trusted-native-plugins MANIFEST_JSON]"
        );
        println!(
            "  --loopback-offline-op-uuid UUID: restricted loopback-only offline test role, not authentication"
        );
        println!(
            "  --trusted-native-plugin MANIFEST_JSON: one approved native plugin object, repeatable"
        );
        println!(
            "  --trusted-native-plugins MANIFEST_JSON: alternative approved native plugin array"
        );
        println!("arrow-server --engine-id");
        return Ok(());
    }

    let config = Cli::parse(arguments.into_iter())?.engine_config()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(io::Error::other)?;
    ArrowEngine::run_dedicated_until_signal(config).await?;
    Ok(())
}
