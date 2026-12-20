use anyhow::{Result, bail, ensure};
use mesh_health_core::Health;
use rusqlite::{CachedStatement, Connection, Transaction, params};
use serde::Serialize;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;
const MAX_BUCKETS: u64 = 64;
// Retain a short history at fine resolutions and a longer one at coarse resolutions.
// A 52-week view does not require a year of raw HTTP checks or 5-minute buckets.
const STEPS: [u64; 6] = [5 * MINUTE, 30 * MINUTE, 2 * HOUR, 6 * HOUR, DAY, WEEK];

#[derive(Debug)]
pub struct Window {
    pub label: String,
    step_ms: u64,
    duration_ms: u64,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Range {
    pub first_bucket_at_ms: u64,
    pub bucket_ms: u64,
    pub bucket_count: u64,
}

impl Window {
    pub fn parse(value: &str) -> Result<Self> {
        let (digits, unit_ms, suffix) = if let Some(digits) = value.strip_suffix('h') {
            (digits, HOUR, 'h')
        } else if let Some(digits) = value.strip_suffix('d') {
            (digits, DAY, 'd')
        } else if let Some(digits) = value.strip_suffix('w') {
            (digits, WEEK, 'w')
        } else {
            bail!("dashboard_history_window must use h, d, or w (for example 24h, 7d, 30d, 52w)");
        };
        let duration = digits
            .parse::<u64>()
            .ok()
            .filter(|_| digits.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|n| n.checked_mul(unit_ms));
        let Some(duration) = duration.filter(|duration| (HOUR..=52 * WEEK).contains(duration))
        else {
            bail!("dashboard_history_window must be a whole duration from 1h to 52w");
        };
        let step_ms = STEPS
            .into_iter()
            .find(|&step| duration <= step * (MAX_BUCKETS - 1))
            .expect("largest history tier must cover the configured maximum window");
        Ok(Self {
            label: format!("{}{suffix}", duration / unit_ms),
            step_ms,
            duration_ms: duration,
        })
    }

    pub fn range(&self, now: u64) -> Range {
        let first = now.saturating_sub(self.duration_ms) / self.step_ms;
        let current = now / self.step_ms;
        Range {
            first_bucket_at_ms: first * self.step_ms,
            bucket_ms: self.step_ms,
            bucket_count: current - first + 1,
        }
    }
}

fn cutoff(now: u64, step: u64) -> u64 {
    now.saturating_sub(step * MAX_BUCKETS)
}

pub fn migrate(conn: &mut Connection, now: u64) -> Result<()> {
    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        version <= 1,
        "vault database schema is newer than this binary"
    );
    if version == 1 {
        return Ok(());
    }
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TABLE app_buckets (
           step_ms INTEGER NOT NULL,
           collector_id TEXT NOT NULL,
           check_id TEXT NOT NULL,
           start_ms INTEGER NOT NULL,
           severity INTEGER NOT NULL CHECK (severity BETWEEN 0 AND 3),
           PRIMARY KEY (step_ms, collector_id, check_id, start_ms)
         ) WITHOUT ROWID;
         CREATE INDEX app_buckets_expiry ON app_buckets (step_ms, start_ms);",
    )?;
    // Upgrade from the raw-samples schema. Older samples lack a check kind, so use
    // the latest reported inventory to identify app IDs, not a guess from HTTP fields.
    let mut backfill = tx.prepare(
        "INSERT INTO app_buckets (step_ms, collector_id, check_id, start_ms, severity)
         SELECT ?1, r.collector_id, s.check_id, s.sampled_at_ms / ?1 * ?1,
                MAX(CASE json_extract(s.sample_json, '$.health')
                    WHEN 'ok' THEN 0 WHEN 'degraded' THEN 2 WHEN 'down' THEN 2 ELSE 1 END)
         FROM latest_reports AS r
         CROSS JOIN json_each(r.checks_json) AS c
         CROSS JOIN samples AS s
         WHERE json_extract(c.value, '$.kind') = 'application'
           AND s.collector_id = r.collector_id AND s.check_id = json_extract(c.value, '$.id')
           AND s.sampled_at_ms >= ?2
         GROUP BY r.collector_id, s.check_id, s.sampled_at_ms / ?1",
    )?;
    for step in STEPS {
        backfill.execute(params![step, cutoff(now, step)])?;
    }
    drop(backfill);
    tx.pragma_update(None, "user_version", 1)?;
    tx.commit()?;
    Ok(())
}

pub struct Writer<'tx>(CachedStatement<'tx>);

impl<'tx> Writer<'tx> {
    pub fn new(tx: &'tx Transaction<'_>) -> Result<Self> {
        Ok(Self(tx.prepare_cached(
            "INSERT INTO app_buckets (step_ms, collector_id, check_id, start_ms, severity)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (step_ms, collector_id, check_id, start_ms) DO UPDATE
             SET severity = excluded.severity WHERE excluded.severity > app_buckets.severity",
        )?))
    }

    pub fn record(
        &mut self,
        collector: &str,
        check: &str,
        at: u64,
        now: u64,
        health: Health,
    ) -> Result<()> {
        let severity = match health {
            Health::Ok => 0,
            Health::Unknown => 1,
            Health::Degraded => 2,
        };
        for step in STEPS {
            if at >= cutoff(now, step) {
                self.0
                    .execute(params![step, collector, check, at / step * step, severity])?;
            }
        }
        Ok(())
    }
}

pub struct Reader<'db>(CachedStatement<'db>, Range);

impl<'db> Reader<'db> {
    pub fn new(conn: &'db Connection, range: Range) -> Result<Self> {
        Ok(Self(conn.prepare_cached(
            "SELECT start_ms, severity FROM app_buckets
             WHERE step_ms = ?1 AND collector_id = ?2 AND check_id = ?3 AND start_ms >= ?4 AND start_ms <= ?5"
        )?, range))
    }

    pub fn series(&mut self, collector: &str, check: &str) -> Result<String> {
        let Range {
            first_bucket_at_ms: first,
            bucket_ms: step,
            bucket_count: count,
        } = self.1;
        let last = first + step * (count - 1);
        let mut series = vec![b'.'; count as usize];
        let mut rows = self.0.query(params![step, collector, check, first, last])?;
        while let Some(row) = rows.next()? {
            let start: u64 = row.get(0)?;
            let severity: usize = row.get(1)?;
            // Severity 3 may remain in buckets written before the states merged.
            series[((start - first) / step) as usize] = b"o?ww"[severity];
        }
        // ASCII: operational, unconfirmed, degraded, or no data (.).
        Ok(String::from_utf8(series).expect("timeline codes are ASCII"))
    }
}

pub fn prune(conn: &mut Connection, now: u64) -> Result<usize> {
    let tx = conn.transaction()?;
    let mut delete = tx.prepare_cached(
        "DELETE FROM app_buckets WHERE (step_ms, collector_id, check_id, start_ms) IN
           (SELECT step_ms, collector_id, check_id, start_ms FROM app_buckets
            WHERE step_ms = ?1 AND start_ms < ?2 LIMIT 1000)",
    )?;
    let mut rows = 0;
    for step in STEPS {
        // Use the same aligned cutoff as ingestion, so the oldest retained bucket
        // can still receive observations near its right-hand edge.
        let earliest = cutoff(now, step) / step * step;
        rows += delete.execute(params![step, earliest])?;
    }
    drop(delete);
    tx.commit()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_retained_app_history_and_expires_old_resolution_tiers() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE latest_reports (collector_id TEXT, checks_json TEXT);
             CREATE TABLE samples (collector_id TEXT, check_id TEXT, sampled_at_ms INTEGER, sample_json TEXT);",
        ).unwrap();
        db.execute(
            "INSERT INTO latest_reports VALUES (?1, ?2)",
            params![
                "node",
                r#"[{"id":"api","kind":"application"},{"id":"cpu","kind":"cpu"}]"#
            ],
        )
        .unwrap();
        let now = 400 * DAY;
        let step = HOUR / 2;
        for (check, at, health) in [
            ("api", now - 3 * step + 1, "ok"),
            ("api", now - step + 1, "degraded"),
            ("api", now - step + 2, "down"),
            ("api", now - step + 3, "ok"),
            ("api", now + 1, "ok"),
            ("cpu", now + 1, "down"),
            ("removed", now + 1, "down"),
        ] {
            db.execute(
                "INSERT INTO samples VALUES (?1, ?2, ?3, ?4)",
                params!["node", check, at, format!(r#"{{"health":"{health}"}}"#)],
            )
            .unwrap();
        }
        migrate(&mut db, now + 1).unwrap();
        migrate(&mut db, now + 1).unwrap(); // safe to reopen
        let day = Window::parse("24h").unwrap();
        let year = Window::parse("52w").unwrap();
        {
            let mut reader = Reader::new(&db, day.range(now + 1)).unwrap();
            assert!(reader.series("node", "api").unwrap().ends_with("o.wo"));
            assert!(
                reader
                    .series("node", "cpu")
                    .unwrap()
                    .chars()
                    .all(|c| c == '.')
            );
            assert!(
                reader
                    .series("node", "removed")
                    .unwrap()
                    .chars()
                    .all(|c| c == '.')
            );
        }

        // Lose the old raw samples and advance the clock. Close-range bars are
        // removed, but a weekly outage remains visible without raw retention.
        db.execute("DELETE FROM samples", []).unwrap();
        assert!(prune(&mut db, now + 21 * DAY).unwrap() > 0);
        let mut reader = Reader::new(&db, year.range(now + 21 * DAY)).unwrap();
        assert!(reader.series("node", "api").unwrap().contains('w'));
        drop(reader);
        let short_count: usize = db
            .query_row(
                "SELECT COUNT(*) FROM app_buckets WHERE step_ms = ?1",
                [step],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(short_count, 0);
        prune(&mut db, now + 66 * WEEK).unwrap();
        assert!(
            Reader::new(&db, year.range(now + 66 * WEEK))
                .unwrap()
                .series("node", "api")
                .unwrap()
                .chars()
                .all(|c| c == '.')
        );
    }

    #[test]
    fn selects_bounded_resolution_for_each_window() {
        let now = 400 * DAY + HOUR;
        for (value, bucket_ms, bucket_count) in [
            ("1h", 5 * MINUTE, 13),
            ("24h", 30 * MINUTE, 49),
            ("72h", 2 * HOUR, 37),
            ("7d", 6 * HOUR, 29),
            ("30d", DAY, 31),
            ("52w", WEEK, 53),
        ] {
            let range = Window::parse(value).unwrap().range(now);
            assert_eq!(range.bucket_ms, bucket_ms);
            assert_eq!(range.bucket_count, bucket_count);
            assert_eq!(
                range.first_bucket_at_ms + (bucket_count - 1) * bucket_ms,
                now / bucket_ms * bucket_ms
            );
        }
        for value in [
            "",
            "week",
            "0h",
            "-1d",
            "+2h",
            "53w",
            "365d",
            "1.5d",
            "18446744073709551615w",
        ] {
            assert!(Window::parse(value).is_err(), "accepted {value:?}");
        }
    }
}
