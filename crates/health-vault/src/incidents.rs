use crate::store::LatestCheck;
use anyhow::Result;
use mesh_health_core::{Health, Sample};
use rusqlite::{Connection, OptionalExtension, Statement, params};
use serde::Serialize;

pub const WINDOW_MS: u64 = 7 * 86_400_000;
pub const LIMIT: usize = 20;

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
    pub title: String,
    pub health: Health,
    pub detail: Option<String>,
    pub first_seen_at_ms: u64,
    pub recovered_at_ms: u64,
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
        let mut before = now.saturating_add(1);
        for _ in 0..=LIMIT {
            let Some(bad) = time(&mut self.last_bad, server_id, &check.id, since, before)? else {
                break;
            };
            let previous_ok = time(&mut self.previous_ok, server_id, &check.id, since, bad)?;
            if let Some(recovered_at_ms) = time(&mut self.next_ok, server_id, &check.id, bad, now)?
            {
                if incidents.len() == LIMIT
                    && recovered_at_ms < incidents[LIMIT - 1].recovered_at_ms
                {
                    break;
                }
                let from = previous_ok.map_or(since, |at| at + 1);
                let (first_seen_at_ms, json): (u64, String) = self
                    .first_bad
                    .query_row(params![server_id, check.id, from, bad], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?;
                // Keep the original incident start even if a warning later escalated.
                let worst: Option<String> = self
                    .first_down
                    .query_row(params![server_id, check.id, first_seen_at_ms, bad], |row| {
                        row.get(0)
                    })
                    .optional()?;
                let sample: Sample = serde_json::from_str(worst.as_deref().unwrap_or(&json))?;
                let title = match &check.application {
                    Some(app) => format!("{server_name} · {} · {}", app.name, check.label),
                    None => format!("{server_name} · {}", check.label),
                };
                incidents.push(Incident {
                    server_id: server_id.into(),
                    check_id: check.id.clone(),
                    title,
                    health: sample.health,
                    detail: sample.detail,
                    first_seen_at_ms,
                    recovered_at_ms,
                });
                incidents.sort_unstable_by(|a, b| {
                    b.recovered_at_ms
                        .cmp(&a.recovered_at_ms)
                        .then_with(|| b.first_seen_at_ms.cmp(&a.first_seen_at_ms))
                        .then_with(|| a.server_id.cmp(&b.server_id))
                        .then_with(|| a.check_id.cmp(&b.check_id))
                });
                incidents.truncate(LIMIT);
            }
            // Neither silence nor an unconfirmed reading demonstrates recovery.
            let Some(boundary) = previous_ok else { break };
            before = boundary;
        }
        Ok(())
    }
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
