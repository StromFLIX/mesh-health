use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_CHECKS: usize = 64;
pub const MAX_INTERVAL: u64 = 86_400;
pub const MAX_BATCH_SAMPLES: usize = 96;
pub const MAX_REPORT_BYTES: usize = 192 * 1024;

pub fn load_config<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    // Don't echo source lines or invalid values, since probe URLs can contain secrets.
    toml::from_str(&text).map_err(|error: toml::de::Error| {
        let line = error.span().map(|span| {
            1 + text.as_bytes()[..span.start.min(text.len())]
                .iter()
                .filter(|b| **b == b'\n')
                .count()
        });
        let location = line.map_or_else(String::new, |n| format!(" near line {n}"));
        anyhow::anyhow!(
            "invalid configuration in {}{location}; check field names and types",
            path.display()
        )
    })
}

pub fn required_secret(variable: &str, min_len: usize) -> Result<String> {
    ensure!(
        !variable.is_empty()
            && variable
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
        "invalid secret environment variable name"
    );
    let secret = std::env::var(variable)
        .map_err(|_| anyhow::anyhow!("set {variable} to a valid UTF-8 secret"))?;
    ensure!(
        (min_len..=256).contains(&secret.len()) && secret.bytes().all(|b| b.is_ascii_graphic()),
        "{variable} must be {min_len}–256 printable ASCII characters without spaces"
    );
    Ok(secret)
}

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && matches!(b, b'-' | b'_'))
        })
}

pub fn valid_text(text: &str, max_bytes: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max_bytes && !text.chars().any(char::is_control)
}

/// Priority is only for aggregation. Unknown is never counted as healthy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Ok,
    Unknown,
    Degraded,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Cpu,
    Memory,
    Temperature,
    Fan,
    DiskSpace,
    DiskIo,
    Download,
    Upload,
    Dns,
    Application,
}

impl CheckKind {
    pub fn unit(self) -> &'static str {
        match self {
            Self::Cpu | Self::Memory | Self::DiskSpace | Self::DiskIo => "%",
            Self::Temperature => "°C",
            Self::Fan => " RPM",
            Self::Download | Self::Upload => " Mbps",
            Self::Dns | Self::Application => " ms",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub warn_above: Option<f64>,
    pub critical_above: Option<f64>,
    pub warn_below: Option<f64>,
    pub critical_below: Option<f64>,
}

impl Limits {
    pub fn validate(self) -> Result<()> {
        let levels = [
            self.warn_above,
            self.critical_above,
            self.warn_below,
            self.critical_below,
        ];
        ensure!(
            levels.into_iter().flatten().all(f64::is_finite),
            "limits must be finite"
        );
        let (min, max) = self.effective();
        if let (Some(min), Some(max)) = (min, max) {
            ensure!(min < max, "lower limits must be below upper limits");
        }
        Ok(())
    }

    fn effective(self) -> (Option<f64>, Option<f64>) {
        // Keep older TOMLs readable; the first crossed threshold is the only alert.
        let lower = self
            .warn_below
            .into_iter()
            .chain(self.critical_below)
            .reduce(f64::max);
        let upper = self
            .warn_above
            .into_iter()
            .chain(self.critical_above)
            .reduce(f64::min);
        (lower, upper)
    }

    pub fn evaluate(self, value: f64, kind: CheckKind) -> Sample {
        let unit = kind.unit();
        let (lower, upper) = self.effective();
        for (limit, above) in [(upper, true), (lower, false)] {
            if let Some(limit) = limit
                && if above { value > limit } else { value < limit }
            {
                let direction = if above { "above" } else { "below" };
                return Sample {
                    health: Health::Degraded,
                    warming_up: false,
                    value: Some(value),
                    http_status: None,
                    detail: Some(format!(
                        "Measured {}{unit}; {direction} the {}{unit} limit.",
                        display_number(value),
                        display_number(limit)
                    )),
                };
            }
        }
        Sample {
            health: Health::Ok,
            warming_up: false,
            value: Some(value),
            http_status: None,
            detail: None,
        }
    }
}

fn display_number(n: f64) -> String {
    // Keep more precision for small limits while avoiding trailing zeroes.
    let rounded = format!("{n:.3}");
    rounded
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub health: Health,
    pub value: Option<f64>,
    pub http_status: Option<u16>,
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub warming_up: bool,
}

impl Sample {
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            health: Health::Unknown,
            warming_up: false,
            value: None,
            http_status: None,
            detail: Some(detail.into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    /// A stable UUID string used to deduplicate the same sample across reports.
    pub sample_id: String,
    /// Monotonic sample age at send time; collectors need not share the vault clock.
    pub age_ms: u64,
    pub sample: Sample,
}

/// Logical application identity within one collector's inventory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationGroup {
    pub id: String,
    pub name: String,
}

impl ApplicationGroup {
    pub fn validate(&self) -> Result<()> {
        ensure!(valid_id(&self.id), "invalid application group id");
        ensure!(valid_text(&self.name, 96), "invalid application group name");
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckReport {
    pub id: String,
    pub label: String,
    pub kind: CheckKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application: Option<ApplicationGroup>,
    pub stale_after_seconds: u64,
    pub observation: Option<Observation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub check_id: String,
    pub observation: Observation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub checks: Vec<CheckReport>,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

impl Report {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_CHECKS).contains(&self.checks.len()),
            "invalid check count"
        );
        ensure!(
            self.history.len() <= MAX_BATCH_SAMPLES,
            "too many queued samples"
        );
        let mut ids = std::collections::HashSet::new();
        let mut names = std::collections::HashMap::new();
        for check in &self.checks {
            ensure!(
                valid_id(&check.id)
                    && ids.insert(check.id.as_str())
                    && valid_text(&check.label, 96),
                "invalid check identity"
            );
            if let Some(application) = &check.application {
                ensure!(
                    check.kind == CheckKind::Application,
                    "only application checks can be grouped"
                );
                application.validate()?;
                ensure!(
                    names
                        .insert(application.id.as_str(), application.name.as_str())
                        .is_none_or(|name| name == application.name),
                    "conflicting names for the same application group"
                );
            }
            ensure!(
                (2..=4 * MAX_INTERVAL).contains(&check.stale_after_seconds),
                "invalid check freshness window"
            );
            if let Some(obs) = &check.observation {
                obs.validate()?;
            }
        }
        for entry in &self.history {
            ensure!(
                ids.contains(entry.check_id.as_str()),
                "queued sample has no matching check"
            );
            entry.observation.validate()?;
        }
        Ok(())
    }
}

impl Observation {
    fn validate(&self) -> Result<()> {
        if self.sample_id.len() != 36
            || !self.sample_id.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
        {
            bail!("invalid sample ID");
        }
        ensure!(
            self.sample.value.is_none_or(f64::is_finite),
            "invalid value"
        );
        ensure!(
            self.sample
                .http_status
                .is_none_or(|s| (100..=599).contains(&s)),
            "invalid HTTP status"
        );
        ensure!(
            self.sample
                .detail
                .as_deref()
                .is_none_or(|s| valid_text(s, 240)),
            "invalid sample detail"
        );
        ensure!(
            !self.sample.warming_up
                || (self.sample.health == Health::Unknown && self.sample.value.is_some()),
            "warm-up requires an unconfirmed measurement"
        );
        ensure!(
            self.sample.health != Health::Ok || self.sample.value.is_some(),
            "healthy sample has no measurement"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_legacy_severities_use_the_first_crossed_limit() {
        let limits = Limits {
            warn_above: Some(90.0),
            critical_above: Some(97.0),
            ..Limits::default()
        };
        assert_eq!(
            limits.evaluate(90.0, CheckKind::Temperature).health,
            Health::Ok
        );
        let warning = limits.evaluate(92.0, CheckKind::Temperature);
        assert_eq!(warning.health, Health::Degraded);
        assert_eq!(
            warning.detail.as_deref(),
            Some("Measured 92°C; above the 90°C limit.")
        );
        assert_eq!(
            limits.evaluate(98.0, CheckKind::Temperature).health,
            Health::Degraded
        );
    }

    #[test]
    fn down_deserializes_and_outranks_other_states() {
        let down = serde::de::value::StrDeserializer::<serde::de::value::Error>::new("down");
        assert_eq!(Health::deserialize(down).unwrap(), Health::Down);
        assert_eq!(
            [Health::Down, Health::Degraded, Health::Unknown, Health::Ok]
                .into_iter()
                .max(),
            Some(Health::Down)
        );
    }

    #[test]
    fn lower_limits_for_fan_or_throughput() {
        let limits = Limits {
            warn_below: Some(30.0),
            critical_below: Some(10.0),
            ..Limits::default()
        };
        assert!(limits.validate().is_ok());
        assert_eq!(
            limits.evaluate(25.0, CheckKind::Download).health,
            Health::Degraded
        );
        assert_eq!(
            limits.evaluate(2.0, CheckKind::Download).health,
            Health::Degraded
        );
        assert!(
            Limits {
                warn_above: Some(10.0),
                ..limits
            }
            .validate()
            .is_err()
        );
    }
}
