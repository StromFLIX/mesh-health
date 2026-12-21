use crate::{config::Server, incidents, timeline};
use anyhow::{Context, Result};
use mesh_health_core::{ApplicationGroup, CheckKind, Observation, Report, Sample, unix_ms};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct Db {
    connection: Arc<Mutex<Connection>>,
    requests: Arc<Semaphore>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LatestCheck {
    pub id: String,
    pub label: String,
    pub kind: CheckKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application: Option<ApplicationGroup>,
    pub stale_after_seconds: u64,
    pub latest: Option<StoredSample>,
    #[serde(skip)]
    pub history: Option<String>,
}

#[derive(Debug)]
pub struct LatestReport {
    pub received_at_ms: u64,
    pub checks: Vec<LatestCheck>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StoredSample {
    pub sampled_at_ms: u64,
    pub sample: Sample,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("create database directory {}", dir.display()))?;
        }
        let mut conn = Connection::open(path)
            .with_context(|| format!("open SQLite database {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS latest_reports (
               collector_id TEXT PRIMARY KEY NOT NULL,
               received_at_ms INTEGER NOT NULL,
               checks_json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS samples (
               collector_id TEXT NOT NULL,
               check_id TEXT NOT NULL,
               sample_id TEXT NOT NULL,
               sampled_at_ms INTEGER NOT NULL,
               sample_json TEXT NOT NULL,
               PRIMARY KEY (collector_id, check_id, sample_id)
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS samples_by_check ON samples (collector_id, check_id, sampled_at_ms DESC);
             CREATE INDEX IF NOT EXISTS samples_by_time ON samples (sampled_at_ms);"
        )?;
        timeline::migrate(&mut conn, unix_ms())?;
        incidents::migrate(&conn)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(conn)),
            requests: Arc::new(Semaphore::new(24)),
        })
    }

    async fn call<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let limit = self
            .requests
            .clone()
            .try_acquire_owned()
            .context("vault database is busy")?;
        let connection = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let _limit = limit;
            let mut connection = connection
                .lock()
                .map_err(|_| anyhow::anyhow!("database mutex poisoned"))?;
            action(&mut connection)
        })
        .await?
    }

    pub async fn healthy(&self) -> Result<()> {
        self.call(|conn| {
            conn.query_row("SELECT 1 FROM latest_reports LIMIT 1", [], |_| Ok(()))
                .optional()?;
            Ok(())
        })
        .await
    }

    pub async fn record(
        &self,
        collector_id: String,
        report: Report,
        received_at_ms: u64,
        retention_ms: u64,
    ) -> Result<()> {
        self.call(move |conn| {
            let transaction = conn.transaction()?;
            let cutoff = received_at_ms.saturating_sub(retention_ms);
            let app_ids = report
                .checks
                .iter()
                .filter(|check| check.kind == CheckKind::Application)
                .map(|check| check.id.as_str())
                .collect::<std::collections::HashSet<_>>();
            let mut timeline = timeline::Writer::new(&transaction)?;
            let mut insert = transaction.prepare_cached(
                "INSERT INTO samples (collector_id, check_id, sample_id, sampled_at_ms, sample_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (collector_id, check_id, sample_id) DO NOTHING"
            )?;
            let mut find = transaction.prepare_cached(
                "SELECT sampled_at_ms, sample_json FROM samples
                 WHERE collector_id = ?1 AND check_id = ?2 AND sample_id = ?3",
            )?;

            let mut store = |check_id: &str,
                             observation: &Observation,
                             latest: bool,
                             is_app: bool|
             -> Result<Option<StoredSample>> {
                let sampled_at_ms = received_at_ms.saturating_sub(observation.age_ms);
                if sampled_at_ms >= cutoff {
                    let inserted = insert.execute(params![
                        collector_id,
                        check_id,
                        observation.sample_id,
                        sampled_at_ms,
                        serde_json::to_string(&observation.sample)?
                    ])?;
                    // Use the original sample timestamp only. Retries and heartbeats
                    // must not turn subsequent, unsampled intervals green.
                    if inserted != 0 && is_app {
                        timeline.record(
                            &collector_id,
                            check_id,
                            sampled_at_ms,
                            received_at_ms,
                            observation.sample.health,
                        )?;
                    }
                }

                if !latest {
                    return Ok(None);
                }
                // Replayed observations don't reset the timestamp of a check.
                let saved = find
                    .query_row(
                        params![collector_id, check_id, observation.sample_id],
                        |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?)),
                    )
                    .optional()?;
                match saved {
                    Some((sampled_at_ms, sample)) => Ok(Some(StoredSample {
                        sampled_at_ms,
                        sample: serde_json::from_str(&sample)?,
                    })),
                    None => Ok(Some(StoredSample {
                        sampled_at_ms,
                        sample: observation.sample.clone(),
                    })),
                }
            };

            for entry in &report.history {
                store(
                    &entry.check_id,
                    &entry.observation,
                    false,
                    app_ids.contains(entry.check_id.as_str()),
                )?;
            }
            let checks = report
                .checks
                .into_iter()
                .map(|check| {
                    let latest = match &check.observation {
                        Some(observation) => store(
                            &check.id,
                            observation,
                            true,
                            check.kind == CheckKind::Application,
                        )?,
                        None => None,
                    };
                    Ok(LatestCheck {
                        id: check.id,
                        label: check.label,
                        kind: check.kind,
                        application: check.application,
                        stale_after_seconds: check.stale_after_seconds,
                        latest,
                        history: None,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            drop(insert);
            drop(find);
            drop(timeline);
            transaction.execute(
                "INSERT INTO latest_reports (collector_id, received_at_ms, checks_json)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (collector_id) DO UPDATE SET received_at_ms = excluded.received_at_ms,
                   checks_json = excluded.checks_json
                 WHERE excluded.received_at_ms >= latest_reports.received_at_ms",
                params![
                    collector_id,
                    received_at_ms,
                    serde_json::to_string(&checks)?
                ],
            )?;
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn latest(
        &self,
        enrolled: Vec<String>,
        range: timeline::Range,
    ) -> Result<HashMap<String, LatestReport>> {
        self.call(move |conn| {
            let mut statement = conn.prepare_cached(
                "SELECT received_at_ms, checks_json FROM latest_reports WHERE collector_id = ?1",
            )?;
            let mut timeline = timeline::Reader::new(conn, range)?;
            let mut reports = HashMap::new();
            for collector in enrolled {
                let row = statement
                    .query_row(params![collector], |row| {
                        Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?))
                    })
                    .optional()?;
                let Some((received_at_ms, json)) = row else {
                    continue;
                };
                let mut checks: Vec<LatestCheck> = serde_json::from_str(&json)?;
                for check in checks
                    .iter_mut()
                    .filter(|check| check.kind == CheckKind::Application)
                {
                    check.history = Some(timeline.series(&collector, &check.id)?);
                }
                reports.insert(
                    collector,
                    LatestReport {
                        received_at_ms,
                        checks,
                    },
                );
            }
            Ok(reports)
        })
        .await
    }

    pub async fn incidents(
        &self,
        servers: Vec<Server>,
        since: u64,
        now: u64,
    ) -> Result<Vec<incidents::Incident>> {
        self.call(move |conn| {
            let mut statement = conn
                .prepare_cached("SELECT checks_json FROM latest_reports WHERE collector_id = ?1")?;
            let mut reader = incidents::Reader::new(conn)?;
            let mut results = Vec::new();
            for server in servers {
                let json: Option<String> = statement
                    .query_row([&server.id], |row| row.get(0))
                    .optional()?;
                if let Some(json) = json {
                    let checks: Vec<LatestCheck> = serde_json::from_str(&json)?;
                    let mut events = Vec::new();
                    for check in &checks {
                        reader.for_check(
                            &server.id,
                            &server.name,
                            check,
                            since,
                            now,
                            &mut events,
                        )?;
                    }
                    results.extend(incidents::bundle_overlaps(events));
                }
            }
            Ok(incidents::newest(results))
        })
        .await
    }

    pub async fn prune_timeline(&self, now: u64) -> Result<usize> {
        self.call(move |conn| timeline::prune(conn, now)).await
    }

    pub async fn history(
        &self,
        collector_id: String,
        check_id: String,
        limit: u32,
    ) -> Result<Vec<StoredSample>> {
        self.call(move |conn| {
            let mut statement = conn.prepare_cached(
                "SELECT sampled_at_ms, sample_json FROM samples
                 WHERE collector_id = ?1 AND check_id = ?2 ORDER BY sampled_at_ms DESC LIMIT ?3",
            )?;
            let mut rows = statement.query(params![collector_id, check_id, limit])?;
            let mut samples = Vec::new();
            while let Some(row) = rows.next()? {
                let sample: String = row.get(1)?;
                samples.push(StoredSample {
                    sampled_at_ms: row.get(0)?,
                    sample: serde_json::from_str(&sample)?,
                });
            }
            Ok(samples)
        })
        .await
    }

    /// Delete in small transactions so retention doesn't monopolize the write lock.
    pub async fn prune_batch(&self, cutoff: u64) -> Result<usize> {
        self.call(move |conn| Ok(conn.execute(
            "DELETE FROM samples WHERE (collector_id, check_id, sample_id) IN
               (SELECT collector_id, check_id, sample_id FROM samples WHERE sampled_at_ms < ?1 LIMIT 5000)",
            params![cutoff],
        )?)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_health_core::{CheckReport, Health, HistoryEntry};

    fn payload(age_ms: u64) -> Report {
        let observation = Observation {
            sample_id: "8bb76059-af2b-48d5-a27d-fdb70db618b4".into(),
            age_ms,
            sample: Sample {
                health: Health::Ok,
                warming_up: false,
                value: Some(15.0),
                http_status: None,
                detail: None,
            },
        };
        Report {
            history: vec![HistoryEntry {
                check_id: "cpu".into(),
                observation: observation.clone(),
            }],
            checks: vec![CheckReport {
                id: "cpu".into(),
                label: "CPU".into(),
                kind: CheckKind::Cpu,
                application: None,
                stale_after_seconds: 45,
                observation: Some(observation),
            }],
        }
    }

    #[tokio::test]
    async fn duplicate_app_samples_do_not_create_new_bars() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let step = 1_800_000;
        let now = 100 * step;
        let mut report = payload(10);
        report.checks[0].id = "api".into();
        report.checks[0].kind = CheckKind::Application;
        report.checks[0].application = Some(ApplicationGroup {
            id: "example".into(),
            name: "Example".into(),
        });
        report.history[0].check_id = "api".into();

        db.record("host".into(), report.clone(), now + 20, 86_400_000)
            .await
            .unwrap();
        // Presentation metadata can change without changing the check or sample IDs.
        report.checks[0].application.as_mut().unwrap().name = "Renamed example".into();
        db.record("host".into(), report, now + step + 100, 86_400_000)
            .await
            .unwrap();
        let range = timeline::Window::parse("24h")
            .unwrap()
            .range(now + step + 100);
        let latest = db.latest(vec!["host".into()], range).await.unwrap();
        let check = &latest["host"].checks[0];
        assert!(check.history.as_deref().unwrap().ends_with(".o."));
        assert_eq!(check.application.as_ref().unwrap().name, "Renamed example");
    }

    #[tokio::test]
    async fn incidents_use_retained_observations_and_require_a_recovery() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let server = Server {
            id: "host".into(),
            name: "Home".into(),
            location: None,
            stale_after_seconds: 45,
        };
        let rows = [
            (10_000, Health::Ok),
            (20_000, Health::Degraded),
            (25_000, Health::Unknown),
            (30_000, Health::Degraded),
            (40_000, Health::Ok),
            (45_000, Health::Ok),
            (50_000, Health::Down),
            (60_000, Health::Ok),
            (360_000, Health::Degraded), // exactly five minutes: same bundle
            (370_000, Health::Ok),
            (670_001, Health::Degraded), // more than five minutes: separate
            (680_000, Health::Ok),
            (990_000, Health::Degraded),
            (995_000, Health::Ok),
            (1_000_000, Health::Degraded), // reopened and still unresolved
            (1_005_000, Health::Unknown),
        ];
        let now = 1_010_000;
        // Arrival order is not the same as occurrence order.
        for (i, (at, health)) in rows.into_iter().rev().enumerate() {
            let mut report = payload(now - at);
            let observation = report.checks[0].observation.as_mut().unwrap();
            observation.sample_id = i.to_string();
            observation.sample.health = health;
            observation.sample.detail = Some(format!("Reading at {at}"));
            report.history[0].observation = observation.clone();
            db.record("host".into(), report, now, now).await.unwrap();
        }
        let found = db.incidents(vec![server.clone()], 0, now).await.unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(
            (
                found[0].first_seen_at_ms,
                found[0].recovered_at_ms,
                found[0].occurrences
            ),
            (670_001, Some(680_000), 1)
        );
        assert_eq!(
            (
                found[1].first_seen_at_ms,
                found[1].recovered_at_ms,
                found[1].occurrences
            ),
            (20_000, Some(370_000), 3)
        );
        assert_eq!(found[1].title, "Home · CPU");
        assert_eq!(found[1].health, Health::Down);
        assert_eq!(found[1].detail.as_deref(), Some("Reading at 50000"));
        let bounded = db.incidents(vec![server], 26_000, now).await.unwrap();
        assert_eq!(bounded[1].first_seen_at_ms, 30_000);
        assert!(db.incidents(vec![], 0, now).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn ingestion_is_idempotent_and_heartbeat_does_not_refresh_sample() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.record("host".into(), payload(200), 10_000, 60_000)
            .await
            .unwrap();
        db.record("host".into(), payload(400), 12_000, 60_000)
            .await
            .unwrap();
        let history = db.history("host".into(), "cpu".into(), 10).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].sampled_at_ms, 9_800);
        let range = timeline::Window::parse("24h").unwrap().range(12_000);
        let mut latest = db.latest(vec!["host".into()], range).await.unwrap();
        let report = latest.remove("host").unwrap();
        assert_eq!(report.received_at_ms, 12_000);
        assert_eq!(
            report.checks[0].latest.as_ref().unwrap().sampled_at_ms,
            9_800
        );
        assert_eq!(db.prune_batch(9_801).await.unwrap(), 1);
        assert!(
            db.history("host".into(), "cpu".into(), 10)
                .await
                .unwrap()
                .is_empty()
        );
    }
}
