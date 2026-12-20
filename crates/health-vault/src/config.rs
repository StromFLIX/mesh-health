use crate::timeline::Window;
use anyhow::{Result, ensure};
use mesh_health_core::{required_secret, valid_id, valid_text};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub database: PathBuf,
    #[serde(default)]
    pub dashboard_enabled: bool,
    #[serde(default = "default_refresh")]
    pub dashboard_refresh_seconds: u64,
    #[serde(default = "default_history_window")]
    pub dashboard_history_window: String,
    pub read_user: String,
    pub read_token_env: String,
    #[serde(default = "default_retention")]
    pub retention_days: u32,
    #[serde(default)]
    pub collectors: Vec<Collector>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collector {
    pub id: String,
    pub name: String,
    pub location: Option<String>,
    pub token_env: String,
    #[serde(default = "default_stale")]
    pub stale_after_seconds: u64,
}

#[derive(Debug, Clone)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub location: Option<String>,
    pub stale_after_seconds: u64,
}

pub struct Prepared {
    pub listen: SocketAddr,
    pub database: PathBuf,
    pub dashboard_enabled: bool,
    pub dashboard_refresh_seconds: u64,
    pub dashboard_history_window: Window,
    pub read_user: String,
    pub read_token: String,
    pub retention_ms: u64,
    pub servers: Vec<Server>,
    pub collector_tokens: HashMap<String, String>,
}

fn default_retention() -> u32 {
    7
}
fn default_refresh() -> u64 {
    5
}
fn default_history_window() -> String {
    "24h".into()
}
fn default_stale() -> u64 {
    30
}

impl Config {
    pub fn prepare(self) -> Result<Prepared> {
        ensure!(
            (1..=365).contains(&self.retention_days),
            "retention_days must be 1–365"
        );
        ensure!(
            (1..=300).contains(&self.dashboard_refresh_seconds),
            "dashboard_refresh_seconds must be 1–300"
        );
        ensure!(
            !self.database.as_os_str().is_empty(),
            "database path is required"
        );
        ensure!(
            valid_id(&self.read_user),
            "read_user must be a lowercase identifier"
        );
        ensure!(
            self.collectors.len() <= 128,
            "at most 128 collectors can be enrolled"
        );
        let read_token = required_secret(&self.read_token_env, 32)?;
        let mut used = HashSet::new();
        used.insert(read_token.clone());
        let mut servers = Vec::new();
        let mut collector_tokens = HashMap::new();
        for collector in self.collectors {
            ensure!(
                valid_id(&collector.id) && !collector_tokens.contains_key(&collector.id),
                "invalid or duplicate collector id"
            );
            ensure!(
                valid_text(&collector.name, 96)
                    && collector
                        .location
                        .as_deref()
                        .is_none_or(|s| valid_text(s, 96)),
                "invalid collector display name or location"
            );
            ensure!(
                (3..=3_600).contains(&collector.stale_after_seconds),
                "collector stale_after_seconds must be 3–3600"
            );
            let token = required_secret(&collector.token_env, 32)?;
            ensure!(
                used.insert(token.clone()),
                "collector and read tokens must all be distinct"
            );
            collector_tokens.insert(collector.id.clone(), token);
            servers.push(Server {
                id: collector.id,
                name: collector.name,
                location: collector.location,
                stale_after_seconds: collector.stale_after_seconds,
            });
        }
        Ok(Prepared {
            listen: self.listen,
            database: self.database,
            dashboard_enabled: self.dashboard_enabled,
            dashboard_refresh_seconds: self.dashboard_refresh_seconds,
            dashboard_history_window: Window::parse(&self.dashboard_history_window)?,
            read_user: self.read_user,
            read_token,
            retention_ms: u64::from(self.retention_days) * 86_400_000,
            servers,
            collector_tokens,
        })
    }
}
