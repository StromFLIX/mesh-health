use crate::store::LatestCheck;
use anyhow::Result;
use mesh_health_core::{CheckKind, Health, Sample};
use rusqlite::{Connection, OptionalExtension, Statement, params};
use serde::Serialize;

pub const WINDOW_MS: u64 = 7 * 86_400_000;
pub const LIMIT: usize = 20;
const BUNDLE_GAP_MS: u64 = 5 * 60_000;

pub fn migrate(conn: &Connection) -> Result<()> {
    // Partial indexes keep the lookups bounded even during a lengthy outage.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS samples_degraded ON samples (collector_id, check_id, sampled_at_ms)
         WHERE json_extract(sample_json, '$.health') IN ('degraded', 'down');
         CREATE INDEX IF NOT EXISTS samples_down ON samples (collector_id, check_id, sampled_at_ms)
         WHERE json_extract(sample_json, '$.health') = 'down';
         CREATE INDEX IF NOT EXISTS samples_ok ON samples (collector_id, check_id, sampled_at_ms)
         WHERE json_extract(sample_json, '$.health') = 'ok';",
    )?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Incident {
    pub server_id: String,
    pub check_id: String,
    pub target_id: String,
    pub title: String,
    pub affected_checks: Vec<String>,
    pub health: Health,
    pub detail: Option<String>,
    pub first_seen_at_ms: u64,
    pub recovered_at_ms: Option<u64>,
    pub occurrences: usize,
}

struct Occurrence {
    first_seen_at_ms: u64,
    last_bad_at_ms: u64,
    recovered_at_ms: Option<u64>,
    previous_ok: Option<u64>,
    first_sample_json: String,
}

pub struct Reader<'a> {
    last_bad: Statement<'a>,
    previous_ok: Statement<'a>,
    next_ok: Statement<'a>,
    first_bad: Statement<'a>,
    first_down: Statement<'a>,
}

impl<'a> Reader<'a> {
    pub fn new(conn: &'a Connection) -> Result<Self> {
        Ok(Self {
            last_bad: conn.prepare(
                "SELECT sampled_at_ms FROM samples
                 WHERE collector_id = ?1 AND check_id = ?2 AND sampled_at_ms >= ?3 AND sampled_at_ms < ?4
                   AND json_extract(sample_json, '$.health') IN ('degraded', 'down')
                 ORDER BY sampled_at_ms DESC LIMIT 1",
            )?,
            previous_ok: conn.prepare(
                "SELECT sampled_at_ms FROM samples
                 WHERE collector_id = ?1 AND check_id = ?2 AND sampled_at_ms >= ?3 AND sampled_at_ms < ?4
                   AND json_extract(sample_json, '$.health') = 'ok'
                 ORDER BY sampled_at_ms DESC LIMIT 1",
            )?,
            next_ok: conn.prepare(
                "SELECT sampled_at_ms FROM samples
                 WHERE collector_id = ?1 AND check_id = ?2 AND sampled_at_ms > ?3 AND sampled_at_ms <= ?4
                   AND json_extract(sample_json, '$.health') = 'ok'
                 ORDER BY sampled_at_ms LIMIT 1",
            )?,
            first_bad: conn.prepare(
                "SELECT sampled_at_ms, sample_json FROM samples
                 WHERE collector_id = ?1 AND check_id = ?2 AND sampled_at_ms >= ?3 AND sampled_at_ms <= ?4
                   AND json_extract(sample_json, '$.health') IN ('degraded', 'down')
                 ORDER BY sampled_at_ms LIMIT 1",
            )?,
            first_down: conn.prepare(
                "SELECT sample_json FROM samples
                 WHERE collector_id = ?1 AND check_id = ?2 AND sampled_at_ms >= ?3 AND sampled_at_ms <= ?4
                   AND json_extract(sample_json, '$.health') = 'down'
                 ORDER BY sampled_at_ms LIMIT 1",
            )?,
        })
    }

    pub fn for_check(
        &mut self,
        server_id: &str,
        server_name: &str,
        check: &LatestCheck,
        since: u64,
        now: u64,
        incidents: &mut Vec<Incident>,
    ) -> Result<()> {
        let mut next = self.occurrence(server_id, &check.id, since, now, now.saturating_add(1))?;
        while let Some(mut earliest) = next.take() {
            let recovered_at_ms = earliest.recovered_at_ms;
            let last_bad = earliest.last_bad_at_ms;
            let mut occurrences = 1;
            while let Some(boundary) = earliest.previous_ok {
                let Some(older) = self.occurrence(server_id, &check.id, since, now, boundary)?
                else {
                    break;
                };
                if older
                    .recovered_at_ms
                    .is_none_or(|at| earliest.first_seen_at_ms.saturating_sub(at) > BUNDLE_GAP_MS)
                {
                    next = Some(older);
                    break;
                }
                earliest = older;
                occurrences += 1;
            }
            let first_seen_at_ms = earliest.first_seen_at_ms;
            let worst: Option<String> = self
                .first_down
                .query_row(
                    params![server_id, check.id, first_seen_at_ms, last_bad],
                    |row| row.get(0),
                )
                .optional()?;
            let sample: Sample =
                serde_json::from_str(worst.as_deref().unwrap_or(&earliest.first_sample_json))?;
            let title = match &check.application {
                Some(app) => format!("{server_name} · {} · {}", app.name, check.label),
                None => format!("{server_name} · {}", check.label),
            };
            let target_id = match &check.application {
                Some(app) => format!("application-{server_id}:{}", app.id),
                None if check.kind == CheckKind::Application => {
                    format!("app-{server_id}:{}", check.id)
                }
                None => format!("server-{server_id}"),
            };
            incidents.push(Incident {
                server_id: server_id.into(),
                check_id: check.id.clone(),
                target_id,
                title,
                affected_checks: vec![check.label.clone()],
                health: sample.health,
                detail: sample.detail,
                first_seen_at_ms,
                recovered_at_ms,
                occurrences,
            });
        }
        Ok(())
    }

    fn occurrence(
        &mut self,
        server: &str,
        check: &str,
        since: u64,
        now: u64,
        before: u64,
    ) -> Result<Option<Occurrence>> {
        let Some(last_bad_at_ms) = time(&mut self.last_bad, server, check, since, before)? else {
            return Ok(None);
        };
        let previous_ok = time(&mut self.previous_ok, server, check, since, last_bad_at_ms)?;
        // Neither silence nor an unconfirmed reading demonstrates recovery.
        let recovered_at_ms = time(&mut self.next_ok, server, check, last_bad_at_ms, now)?;
        let from = previous_ok.map_or(since, |at| at + 1);
        let (first_seen_at_ms, first_sample_json) = self
            .first_bad
            .query_row(params![server, check, from, last_bad_at_ms], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        Ok(Some(Occurrence {
            first_seen_at_ms,
            last_bad_at_ms,
            recovered_at_ms,
            previous_ok,
            first_sample_json,
        }))
    }
}

/// Group overlapping intervals with the same investigation target. Keep open
/// intervals in the sweep so a related, still-active incident isn't called recovered.
pub fn bundle_overlaps(mut events: Vec<Incident>) -> Vec<Incident> {
    events.sort_unstable_by(|a, b| {
        a.target_id
            .cmp(&b.target_id)
            .then_with(|| a.first_seen_at_ms.cmp(&b.first_seen_at_ms))
            .then_with(|| a.check_id.cmp(&b.check_id))
    });
    let mut bundles: Vec<Incident> = Vec::new();
    for event in events {
        if let Some(last) = bundles.last_mut()
            && last.target_id == event.target_id
            && last
                .recovered_at_ms
                .is_none_or(|end| event.first_seen_at_ms <= end)
        {
            last.recovered_at_ms = last
                .recovered_at_ms
                .zip(event.recovered_at_ms)
                .map(|(a, b)| a.max(b));
            last.occurrences += event.occurrences;
            for label in event.affected_checks {
                if !last.affected_checks.contains(&label) {
                    last.affected_checks.push(label);
                }
            }
            if event.health > last.health {
                last.health = event.health;
                last.detail = event.detail;
                last.title = event.title;
                last.check_id = event.check_id;
            }
        } else {
            bundles.push(event);
        }
    }
    bundles.retain(|item| item.recovered_at_ms.is_some());
    newest(bundles)
}

pub fn newest(mut bundles: Vec<Incident>) -> Vec<Incident> {
    bundles.sort_unstable_by(|a, b| {
        b.recovered_at_ms
            .cmp(&a.recovered_at_ms)
            .then_with(|| b.first_seen_at_ms.cmp(&a.first_seen_at_ms))
            .then_with(|| a.target_id.cmp(&b.target_id))
    });
    bundles.truncate(LIMIT);
    bundles
}

fn time(
    statement: &mut Statement<'_>,
    server: &str,
    check: &str,
    lower: u64,
    upper: u64,
) -> Result<Option<u64>> {
    Ok(statement
        .query_row(params![server, check, lower, upper], |row| row.get(0))
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incident(target_id: &str, check_id: &str, first: u64, recovery: Option<u64>) -> Incident {
        Incident {
            server_id: "host".into(),
            target_id: target_id.into(),
            check_id: check_id.into(),
            title: check_id.into(),
            affected_checks: vec![check_id.into()],
            health: Health::Degraded,
            detail: None,
            first_seen_at_ms: first,
            recovered_at_ms: recovery,
            occurrences: 1,
        }
    }

    #[test]
    fn bundles_transitive_overlaps_per_target_and_preserves_worst_severity() {
        let server = "server-host";
        let mut heat = incident(server, "temperature", 3, Some(7));
        heat.health = Health::Down;
        heat.detail = Some("Too hot".into());
        let bundles = bundle_overlaps(vec![
            incident(server, "cpu", 6, Some(8)),
            incident("application-host:media", "ui", 2, Some(4)),
            incident(server, "cpu", 1, Some(4)),
            incident("server-other", "cpu", 2, Some(3)),
            heat,
            incident("application-host:media", "api", 3, Some(5)),
            incident(server, "memory", 9, Some(10)),
            incident("app-host:standalone", "standalone", 3, Some(6)),
        ]);
        assert_eq!(bundles.len(), 5);
        assert_eq!(bundles[0].affected_checks, ["memory"]);
        let host = &bundles[1];
        assert_eq!(host.first_seen_at_ms, 1);
        assert_eq!(host.recovered_at_ms, Some(8));
        assert_eq!(host.affected_checks, ["cpu", "temperature"]);
        assert_eq!(host.occurrences, 3);
        assert_eq!(host.health, Health::Down);
        assert_eq!(host.detail.as_deref(), Some("Too hot"));
        assert_eq!(bundles[3].affected_checks, ["ui", "api"]);
    }

    #[test]
    fn an_open_check_keeps_its_overlapping_bundle_out_of_recovered_history() {
        let target = "server-host";
        let bundles = bundle_overlaps(vec![
            incident(target, "cpu", 2, Some(4)),
            incident(target, "memory", 5, Some(8)),
            incident(target, "temperature", 6, None),
        ]);
        assert_eq!(bundles.len(), 1);
        assert_eq!(bundles[0].check_id, "cpu");
    }
}
