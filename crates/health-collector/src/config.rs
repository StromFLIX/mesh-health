use crate::dns::DnsProbe;
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use mesh_health_core::{
    CheckKind, Limits, MAX_CHECKS, MAX_INTERVAL, load_config, required_secret, valid_id, valid_text,
};
use reqwest::Url;
use serde::Deserialize;
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub id: String,
    pub vault_url: String,
    pub token_env: String,
    #[serde(default)]
    pub allow_insecure_vault_http: bool,
    #[serde(default = "default_report_interval")]
    pub report_every_seconds: u64,
    #[serde(default = "default_timeout")]
    pub report_timeout_seconds: u64,
    #[serde(default = "default_procfs")]
    pub procfs: PathBuf,
    #[serde(default = "default_sysfs")]
    pub sysfs: PathBuf,
    pub checks: Vec<Check>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckFile {
    checks: Vec<Check>,
}

pub fn load_additional_checks(path: &Path) -> Result<Vec<Check>> {
    let metadata = path
        .metadata()
        .with_context(|| format!("read {}", path.display()))?;
    if !metadata.is_dir() {
        return Ok(load_config::<CheckFile>(path)?.checks);
    }
    let mut files = Vec::new();
    for entry in path
        .read_dir()
        .with_context(|| format!("list {}", path.display()))?
    {
        let entry = entry?;
        if entry.path().extension().is_some_and(|ext| ext == "toml") && entry.file_type()?.is_file()
        {
            files.push(entry.path());
        }
    }
    files.sort();
    let mut checks = Vec::new();
    for file in files {
        checks.extend(load_config::<CheckFile>(&file)?.checks);
        ensure!(
            checks.len() <= MAX_CHECKS,
            "additional files contain too many checks"
        );
    }
    Ok(checks)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub id: String,
    pub label: String,
    pub every_seconds: u64,
    #[serde(default)]
    pub initial_delay_seconds: u64,
    pub stale_after_seconds: Option<u64>,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub limits: Limits,
    pub source: Source,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Cpu,
    Memory,
    Temperature {
        sensor: Option<PathBuf>,
    },
    Fan {
        sensor: Option<PathBuf>,
    },
    DiskSpace {
        path: PathBuf,
    },
    DiskIo {
        device: String,
    },
    Download {
        url: String,
        bytes: usize,
    },
    Upload {
        url: String,
        bytes: usize,
    },
    Dns {
        name: String,
        resolver: Option<SocketAddr>,
        expected_ipv4: Option<Ipv4Addr>,
    },
    Application {
        url: String,
        expected_status: Option<u16>,
        #[serde(default)]
        degraded_statuses: Vec<u16>,
        bearer_token_env: Option<String>,
    },
    UnconfiguredApplication {
        reason: String,
    },
}

pub struct PreparedCheck {
    pub id: String,
    pub label: String,
    pub every_seconds: u64,
    pub initial_delay_seconds: u64,
    pub stale_after_seconds: u64,
    pub timeout_seconds: u64,
    pub limits: Limits,
    pub probe: Probe,
}

pub enum Probe {
    Local(Local),
    Dns(Box<DnsProbe>),
    UnconfiguredApplication(String),
    Application {
        url: Url,
        expected_status: Option<u16>,
        degraded_statuses: Vec<u16>,
        token: Option<String>,
    },
    Download {
        url: Url,
        bytes: u64,
    },
    Upload {
        url: Url,
        body: Bytes,
    },
}

pub enum Local {
    Cpu,
    Memory,
    Temperature(Option<PathBuf>),
    Fan(Option<PathBuf>),
    DiskSpace(PathBuf),
    DiskIo(String),
}

fn default_report_interval() -> u64 {
    5
}
fn default_timeout() -> u64 {
    5
}
fn default_procfs() -> PathBuf {
    "/proc".into()
}
fn default_sysfs() -> PathBuf {
    "/sys".into()
}

impl Config {
    pub fn validate(&self) -> Result<Url> {
        ensure!(
            valid_id(&self.id),
            "invalid collector id (use lowercase letters, digits, hyphens or underscores)"
        );
        ensure!(
            (1..=300).contains(&self.report_every_seconds),
            "report_every_seconds must be 1–300"
        );
        ensure!(
            (1..=120).contains(&self.report_timeout_seconds),
            "report_timeout_seconds must be 1–120"
        );
        ensure!(
            self.procfs.is_absolute() && self.sysfs.is_absolute(),
            "procfs and sysfs must be absolute paths"
        );
        ensure!(
            (1..=MAX_CHECKS).contains(&self.checks.len()),
            "configure 1–{MAX_CHECKS} checks"
        );
        let mut ids = HashSet::new();
        let mut upload_bytes = 0usize;
        for check in &self.checks {
            ensure!(
                valid_id(&check.id) && ids.insert(&check.id),
                "invalid or duplicate check id"
            );
            if let Source::Upload { bytes, .. } = check.source {
                upload_bytes = upload_bytes.saturating_add(bytes);
            }
        }
        ensure!(
            upload_bytes <= 64 * 1024 * 1024,
            "combined upload probe buffers cannot exceed 64 MiB"
        );

        let mut origin = http_url(&self.vault_url).context("vault_url")?;
        ensure!(
            origin.path() == "/" && origin.query().is_none(),
            "vault_url must be an origin, without path or query"
        );
        let loopback = origin.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        ensure!(
            origin.scheme() == "https" || loopback || self.allow_insecure_vault_http,
            "vault_url must use HTTPS outside loopback (or explicitly allow private HTTP)"
        );
        origin.set_path(&format!("/api/v1/collectors/{}/report", self.id));
        Ok(origin)
    }
}

impl Check {
    pub fn prepare(self, report_interval: u64, report_timeout: u64) -> Result<PreparedCheck> {
        ensure!(valid_text(&self.label, 96), "invalid check label");
        ensure!(
            (1..=MAX_INTERVAL).contains(&self.every_seconds),
            "every_seconds must be 1–{MAX_INTERVAL}"
        );
        ensure!(
            self.initial_delay_seconds < self.every_seconds,
            "initial_delay_seconds must be less than every_seconds"
        );
        ensure!(
            (1..=120).contains(&self.timeout_seconds),
            "timeout_seconds must be 1–120"
        );
        self.limits.validate()?;
        let stale_after_seconds = self.stale_after_seconds.unwrap_or(
            2 * self.every_seconds + 2 * report_interval + self.timeout_seconds + report_timeout,
        );
        ensure!(
            (2..=4 * MAX_INTERVAL).contains(&stale_after_seconds),
            "stale_after_seconds is out of range"
        );
        ensure!(
            stale_after_seconds > self.every_seconds + report_interval,
            "stale_after_seconds must exceed every_seconds + report_every_seconds"
        );

        let probe = match self.source {
            Source::Cpu => Probe::Local(Local::Cpu),
            Source::Memory => Probe::Local(Local::Memory),
            Source::Temperature { sensor } => {
                Probe::Local(Local::Temperature(validate_sensor(sensor)?))
            }
            Source::Fan { sensor } => Probe::Local(Local::Fan(validate_sensor(sensor)?)),
            Source::DiskSpace { path } => {
                ensure!(path.is_absolute(), "disk_space path must be absolute");
                Probe::Local(Local::DiskSpace(path))
            }
            Source::DiskIo { device } => {
                ensure!(
                    !device.is_empty()
                        && device.len() <= 128
                        && device
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
                    "use the device name from /proc/diskstats, not a path"
                );
                Probe::Local(Local::DiskIo(device))
            }
            Source::Dns {
                name,
                resolver,
                expected_ipv4,
            } => Probe::Dns(Box::new(DnsProbe::new(&name, resolver, expected_ipv4)?)),
            Source::UnconfiguredApplication { reason } => {
                ensure!(
                    valid_text(&reason, 240),
                    "invalid unconfigured application reason"
                );
                Probe::UnconfiguredApplication(reason)
            }
            Source::Application {
                url,
                expected_status,
                degraded_statuses,
                bearer_token_env,
            } => {
                ensure!(
                    expected_status.is_none_or(|s| (200..=299).contains(&s) || s == 401),
                    "expected_status must be 2xx or 401 for a protected route"
                );
                ensure!(
                    expected_status != Some(401) || bearer_token_env.is_none(),
                    "401 route checks must not send credentials"
                );
                ensure!(
                    degraded_statuses.len() <= 16
                        && degraded_statuses
                            .iter()
                            .all(|s| (200..=599).contains(s) && Some(*s) != expected_status),
                    "invalid degraded_statuses (use up to 16 statuses excluding expected_status)"
                );
                let token = bearer_token_env
                    .map(|name| required_secret(&name, 1))
                    .transpose()?;
                Probe::Application {
                    url: http_url(&url)?,
                    expected_status,
                    degraded_statuses,
                    token,
                }
            }
            Source::Download { url, bytes } => {
                validate_transfer_size(bytes)?;
                Probe::Download {
                    url: http_url(&url)?,
                    bytes: bytes as u64,
                }
            }
            Source::Upload { url, bytes } => {
                validate_transfer_size(bytes)?;
                // Reqwest's buffered body shares the payload across probe iterations.
                Probe::Upload {
                    url: http_url(&url)?,
                    body: vec![0xa5; bytes].into(),
                }
            }
        };
        Ok(PreparedCheck {
            id: self.id,
            label: self.label,
            every_seconds: self.every_seconds,
            initial_delay_seconds: self.initial_delay_seconds,
            stale_after_seconds,
            timeout_seconds: self.timeout_seconds,
            limits: self.limits,
            probe,
        })
    }
}

impl Probe {
    pub fn kind(&self) -> CheckKind {
        match self {
            Self::Local(local) => match local {
                Local::Cpu => CheckKind::Cpu,
                Local::Memory => CheckKind::Memory,
                Local::Temperature(_) => CheckKind::Temperature,
                Local::Fan(_) => CheckKind::Fan,
                Local::DiskSpace(_) => CheckKind::DiskSpace,
                Local::DiskIo(_) => CheckKind::DiskIo,
            },
            Self::Dns(_) => CheckKind::Dns,
            Self::Application { .. } | Self::UnconfiguredApplication(_) => CheckKind::Application,
            Self::Download { .. } => CheckKind::Download,
            Self::Upload { .. } => CheckKind::Upload,
        }
    }
}

fn http_url(value: &str) -> Result<Url> {
    // Don't echo malformed URLs: they may contain query credentials.
    let Ok(url) = Url::parse(value) else {
        bail!("invalid HTTP(S) URL");
    };
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host().is_some(),
        "use an absolute HTTP(S) URL"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "URLs cannot contain user info or fragments"
    );
    Ok(url)
}

fn validate_sensor(sensor: Option<PathBuf>) -> Result<Option<PathBuf>> {
    if let Some(path) = &sensor {
        ensure!(
            !path.as_os_str().is_empty()
                && path.components().all(|c| matches!(c, Component::Normal(_))),
            "sensor must be relative to sysfs, for example class/hwmon/hwmon0/fan1_input"
        );
    }
    Ok(sensor)
}

fn validate_transfer_size(bytes: usize) -> Result<()> {
    ensure!(
        (16 * 1024..=32 * 1024 * 1024).contains(&bytes),
        "throughput bytes must be 16 KiB–32 MiB per probe"
    );
    Ok(())
}
