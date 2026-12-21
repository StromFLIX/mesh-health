use crate::{
    config::Server,
    store::{LatestCheck, LatestReport, StoredSample},
};
use mesh_health_core::{ApplicationGroup, CheckKind, Health};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Serialize)]
pub struct Snapshot {
    pub generated_at_ms: u64,
    pub health: Health,
    pub servers: Vec<ServerView>,
    pub issues: Vec<Issue>,
}

#[derive(Debug, Serialize)]
pub struct ServerView {
    pub id: String,
    pub name: String,
    pub location: Option<String>,
    pub reporting: Reporting,
    pub health: Health,
    pub last_report_at_ms: Option<u64>,
    pub checks: Vec<CheckView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reporting {
    Fresh,
    Stale,
    Waiting,
}

#[derive(Debug, Serialize)]
pub struct CheckView {
    pub id: String,
    pub label: String,
    pub kind: CheckKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application: Option<ApplicationGroup>,
    pub health: Health,
    pub value: Option<f64>,
    pub http_status: Option<u16>,
    pub sampled_at_ms: Option<u64>,
    pub warming_up: bool,
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Server,
    Application,
    Reporting,
}

#[derive(Debug, Serialize)]
pub struct Issue {
    pub scope: Scope,
    pub health: Health,
    pub server_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
    pub title: String,
    pub detail: String,
}

pub fn current(
    servers: &[Server],
    mut reports: HashMap<String, LatestReport>,
    now: u64,
) -> Snapshot {
    let mut issues = Vec::new();
    let servers: Vec<_> = servers
        .iter()
        .map(|server| {
            let report = reports.remove(&server.id);
            let last_report_at_ms = report.as_ref().map(|report| report.received_at_ms);
            let reporting = match last_report_at_ms {
                None => Reporting::Waiting,
                Some(time) if now.saturating_sub(time) >= server.stale_after_seconds * 1_000 => {
                    Reporting::Stale
                }
                Some(_) => Reporting::Fresh,
            };
            if reporting != Reporting::Fresh {
                let (title, detail) = if reporting == Reporting::Waiting {
                    (
                        "Waiting for the first report",
                        "The vault has not received a report from this collector.".into(),
                    )
                } else {
                    (
                        "Collector not reporting",
                        format!(
                            "No report received within {} seconds.",
                            server.stale_after_seconds
                        ),
                    )
                };
                issues.push(Issue {
                    scope: Scope::Reporting,
                    health: Health::Unknown,
                    server_id: server.id.clone(),
                    check_id: None,
                    title: format!("{} · {title}", server.name),
                    detail,
                });
            }
            let mut checks: Vec<_> = report
                .into_iter()
                .flat_map(|report| report.checks)
                .map(|check| check_view(check, reporting, now))
                .collect();
            checks.sort_by(|a, b| {
                (a.kind == CheckKind::Application).cmp(&(b.kind == CheckKind::Application))
            });
            if reporting == Reporting::Fresh {
                for check in checks
                    .iter()
                    .filter(|check| check.health != Health::Ok && !check.warming_up)
                {
                    issues.push(Issue {
                        scope: if check.kind == CheckKind::Application {
                            Scope::Application
                        } else {
                            Scope::Server
                        },
                        health: check.health,
                        server_id: server.id.clone(),
                        check_id: Some(check.id.clone()),
                        title: match &check.application {
                            Some(application) => {
                                format!("{} · {} · {}", server.name, application.name, check.label)
                            }
                            None => format!("{} · {}", server.name, check.label),
                        },
                        detail: check
                            .detail
                            .clone()
                            .unwrap_or_else(|| "Check needs attention.".into()),
                    });
                }
            }
            let health = checks
                .iter()
                .filter(|check| !check.warming_up)
                .map(|check| check.health)
                .max()
                .unwrap_or(Health::Unknown);
            ServerView {
                id: server.id.clone(),
                name: server.name.clone(),
                location: server.location.clone(),
                reporting,
                health,
                last_report_at_ms,
                checks,
            }
        })
        .collect();

    issues.sort_by_key(|issue| std::cmp::Reverse(issue.health));
    let health = servers
        .iter()
        .map(|server| server.health)
        .max()
        .unwrap_or(Health::Unknown);
    Snapshot {
        generated_at_ms: now,
        health,
        servers,
        issues,
    }
}

fn check_view(check: LatestCheck, reporting: Reporting, now: u64) -> CheckView {
    let sampled_at_ms = check.latest.as_ref().map(|latest| latest.sampled_at_ms);
    let (health, value, http_status, detail, warming_up) = match (reporting, check.latest) {
        (
            Reporting::Fresh,
            Some(StoredSample {
                sampled_at_ms,
                sample,
            }),
        ) if now.saturating_sub(sampled_at_ms) < check.stale_after_seconds * 1_000 => (
            sample.health,
            sample.value,
            sample.http_status,
            sample.detail,
            sample.warming_up,
        ),
        (Reporting::Fresh, Some(_)) => (
            Health::Unknown,
            None,
            None,
            Some(format!(
                "Last reading is at least {} seconds old.",
                check.stale_after_seconds
            )),
            false,
        ),
        (Reporting::Fresh, None) => (
            Health::Unknown,
            None,
            None,
            Some("Waiting for the first reading.".into()),
            false,
        ),
        (_, _) => (
            Health::Unknown,
            None,
            None,
            Some("Collector is not reporting.".into()),
            false,
        ),
    };
    CheckView {
        id: check.id,
        label: check.label,
        kind: check.kind,
        application: check.application,
        health,
        value,
        http_status,
        sampled_at_ms,
        warming_up,
        detail,
        history: check.history,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(id: &str) -> Server {
        Server {
            id: id.into(),
            name: id.into(),
            location: None,
            stale_after_seconds: 20,
        }
    }

    fn report(at: u64, sample_at: u64, health: Health, kind: CheckKind) -> LatestReport {
        LatestReport {
            received_at_ms: at,
            checks: vec![LatestCheck {
                id: "check".into(),
                label: "Check".into(),
                kind,
                application: None,
                stale_after_seconds: 8,
                history: (kind == CheckKind::Application).then(|| "..x".into()),
                latest: Some(StoredSample {
                    sampled_at_ms: sample_at,
                    sample: mesh_health_core::Sample {
                        health,
                        warming_up: false,
                        value: Some(1.0),
                        http_status: None,
                        detail: Some("Measured issue.".into()),
                    },
                }),
            }],
        }
    }

    #[test]
    fn waiting_or_stale_collectors_are_never_green() {
        let servers = vec![server("stale"), server("never"), server("live")];
        let reports = HashMap::from([
            (
                "stale".into(),
                report(10_000, 9_000, Health::Degraded, CheckKind::Application),
            ),
            (
                "live".into(),
                report(30_000, 28_000, Health::Ok, CheckKind::Cpu),
            ),
        ]);
        let snapshot = current(&servers, reports, 30_000);
        assert_eq!(snapshot.health, Health::Unknown);
        assert_eq!(snapshot.servers[0].reporting, Reporting::Stale);
        assert_eq!(snapshot.servers[0].checks[0].value, None);
        assert_eq!(
            snapshot.servers[0].checks[0].history.as_deref(),
            Some("..x")
        );
        assert_eq!(snapshot.servers[1].reporting, Reporting::Waiting);
        assert_eq!(snapshot.issues.len(), 2);
        assert!(
            snapshot
                .issues
                .iter()
                .all(|issue| issue.scope == Scope::Reporting)
        );
    }

    #[test]
    fn individual_checks_expire_while_collector_is_reporting() {
        let snapshot = current(
            &[server("live")],
            HashMap::from([(
                "live".into(),
                report(20_000, 12_000, Health::Ok, CheckKind::Temperature),
            )]),
            20_000,
        );
        assert_eq!(snapshot.servers[0].reporting, Reporting::Fresh);
        assert_eq!(snapshot.health, Health::Unknown);
        assert_eq!(snapshot.issues[0].scope, Scope::Server);
    }

    #[test]
    fn classifies_active_issues_as_degraded() {
        let snapshot = current(
            &[server("heat"), server("api")],
            HashMap::from([
                (
                    "heat".into(),
                    report(20_000, 19_000, Health::Unknown, CheckKind::Temperature),
                ),
                (
                    "api".into(),
                    report(20_000, 19_000, Health::Degraded, CheckKind::Application),
                ),
            ]),
            20_000,
        );
        assert_eq!(snapshot.health, Health::Degraded);
        assert_eq!(snapshot.issues[0].scope, Scope::Application);
        assert_eq!(snapshot.issues[0].check_id.as_deref(), Some("check"));
        assert_eq!(snapshot.issues[1].scope, Scope::Server);
    }
}
