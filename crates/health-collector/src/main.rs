mod average;
mod config;
mod dns;
mod linux;

use anyhow::{Context, Result, bail};
use config::{Config, PreparedCheck, Probe, load_additional_checks, load_applications};
use linux::Sampler;
use mesh_health_core::{
    CheckKind, CheckReport, Health, HistoryEntry, Limits, MAX_BATCH_SAMPLES, Observation, Report,
    Sample, load_config, required_secret,
};
use reqwest::{Client, StatusCode, Url, header};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    task::JoinSet,
    time::{self, MissedTickBehavior},
};
use uuid::Uuid;

const QUEUE_SIZE: usize = 1024;

#[derive(Clone)]
struct Reading {
    id: Uuid,
    measured: Instant,
    sample: Sample,
}

struct Buffer {
    checks: Vec<CheckReport>,
    latest: Vec<Option<Arc<Reading>>>,
    queue: VecDeque<(usize, Arc<Reading>)>,
    dropped: u64,
}

impl Buffer {
    fn record(&mut self, index: usize, sample: Sample) {
        let reading = Arc::new(Reading {
            id: Uuid::new_v4(),
            measured: Instant::now(),
            sample,
        });
        self.latest[index] = Some(reading.clone());
        if self.queue.len() == QUEUE_SIZE {
            self.queue.pop_front();
            self.dropped += 1;
        }
        self.queue.push_back((index, reading));
    }

    fn report(&self) -> Report {
        let now = Instant::now();
        let observe = |reading: &Reading| Observation {
            sample_id: reading.id.to_string(),
            age_ms: now.duration_since(reading.measured).as_millis() as u64,
            sample: reading.sample.clone(),
        };
        let checks = self
            .checks
            .iter()
            .zip(&self.latest)
            .map(|(check, reading)| CheckReport {
                observation: reading.as_deref().map(observe),
                ..check.clone()
            })
            .collect();
        let history = self
            .queue
            .iter()
            .take(MAX_BATCH_SAMPLES)
            .map(|(index, reading)| HistoryEntry {
                check_id: self.checks[*index].id.clone(),
                observation: observe(reading),
            })
            .collect();
        Report { checks, history }
    }

    fn acknowledge(&mut self, report: &Report) {
        // Measurements may have arrived or evicted old entries while POST was in flight.
        let sent: std::collections::HashSet<_> = report
            .history
            .iter()
            .filter_map(|entry| Uuid::parse_str(&entry.observation.sample_id).ok())
            .collect();
        while self
            .queue
            .front()
            .is_some_and(|(_, reading)| sent.contains(&reading.id))
        {
            self.queue.pop_front();
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .unwrap_or_else(|| "config/collector.toml".into());
    if path == "--help" || path == "-h" {
        println!(
            "Usage: health-collector [collector.toml] [additional-checks file or directory] [applications file or directory]"
        );
        return Ok(());
    }
    let extra = args.next();
    let applications = args.next();
    if args.next().is_some() {
        bail!("expected at most three configuration paths");
    }
    let mut config: Config = load_config(std::path::Path::new(&path))?;
    if let Some(extra) = extra {
        config
            .checks
            .extend(load_additional_checks(std::path::Path::new(&extra))?);
    }
    if let Some(applications) = applications {
        config
            .applications
            .extend(load_applications(std::path::Path::new(&applications))?);
    }
    if let Some(value) = std::env::var_os("MESH_SUSTAINED_HOST_WARNINGS") {
        match value.to_str() {
            Some("true") => {
                let checks = config.apply_sustained_host_warnings();
                tracing::info!(checks, "enabled 30-minute CPU and temperature warnings");
            }
            Some("false" | "") => {}
            _ => bail!("MESH_SUSTAINED_HOST_WARNINGS must be true or false"),
        }
    }
    let url = config.validate()?;
    let application_groups = config.apply_applications()?;
    let token = required_secret(&config.token_env, 32)?;
    let report_interval = Duration::from_secs(config.report_every_seconds);
    let report_timeout = Duration::from_secs(config.report_timeout_seconds);
    let checks = config
        .checks
        .into_iter()
        .map(|check| {
            let id = check.id.clone();
            check
                .prepare(config.report_every_seconds, config.report_timeout_seconds)
                .with_context(|| format!("validate check {id}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let state = Arc::new(Mutex::new(Buffer {
        latest: vec![None; checks.len()],
        checks: checks
            .iter()
            .map(|check| CheckReport {
                id: check.id.clone(),
                label: check.label.clone(),
                kind: check.probe.kind(),
                application: check.application.clone(),
                stale_after_seconds: check.stale_after_seconds,
                observation: None,
            })
            .collect(),
        queue: VecDeque::new(),
        dropped: 0,
    }));
    // No ambient proxy or redirect: probe configured targets and never forward secrets elsewhere.
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent(concat!("mesh-health/", env!("CARGO_PKG_VERSION")))
        .build()?;
    tracing::info!(
        collector = config.id,
        checks = checks.len(),
        application_groups,
        grouped_checks = checks
            .iter()
            .filter(|check| check.application.is_some())
            .count(),
        "collector started"
    );
    let roots = Arc::new((config.procfs, config.sysfs));
    let mut tasks = JoinSet::new();
    for (index, check) in checks.into_iter().enumerate() {
        tasks.spawn(sample_loop(
            index,
            check,
            state.clone(),
            roots.clone(),
            client.clone(),
        ));
    }
    tasks.spawn(report_loop(
        state,
        client,
        url,
        token,
        report_interval,
        report_timeout,
    ));
    tokio::select! {
        signal = shutdown_signal() => {
            signal?;
            tasks.shutdown().await;
            Ok(())
        }
        task = tasks.join_next() => {
            match task {
                Some(Err(error)) => Err(error.into()),
                _ => bail!("collector task exited unexpectedly"),
            }
        }
    }
}

async fn shutdown_signal() -> Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = terminate.recv() => {},
    }
    Ok(())
}

async fn sample_loop(
    index: usize,
    check: PreparedCheck,
    state: Arc<Mutex<Buffer>>,
    roots: Arc<(PathBuf, PathBuf)>,
    client: Client,
) {
    let kind = check.probe.kind();
    let mut interval = time::interval_at(
        time::Instant::now() + Duration::from_secs(check.initial_delay_seconds),
        Duration::from_secs(check.every_seconds),
    );
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let timeout = Duration::from_secs(check.timeout_seconds);
    let mut last_health = None;
    match check.probe {
        Probe::Local(local) => {
            // /proc, /sys and statvfs are synchronous. Keep them off the async executor;
            // don't launch a second read on top of a stuck filesystem read.
            let mut sampler = Sampler::new(local);
            let mut average = check.average_over_seconds.map(|seconds| {
                average::Average::new(
                    Duration::from_secs(seconds),
                    Duration::from_secs(check.every_seconds),
                )
            });
            loop {
                interval.tick().await;
                let roots = roots.clone();
                let (returned, measurement) = tokio::task::spawn_blocking(move || {
                    let measurement = sampler.sample(&roots.0, &roots.1);
                    (sampler, measurement)
                })
                .await
                .expect("local sampler task panicked");
                sampler = returned;
                let sample = match measurement {
                    Ok(value) => {
                        if let Some(average) = &mut average {
                            let (mean, complete) =
                                average.observe(Instant::now(), value, kind == CheckKind::Cpu);
                            if complete {
                                let mut sample = check.limits.evaluate(mean, kind);
                                if let Some(detail) = &mut sample.detail {
                                    *detail = detail.replacen("Measured ", "Rolling average ", 1);
                                }
                                sample
                            } else {
                                Sample {
                                    value: Some(mean),
                                    warming_up: true,
                                    ..Sample::unavailable(
                                        "Partial average; alerts start after a full window.",
                                    )
                                }
                            }
                        } else {
                            check.limits.evaluate(value, kind)
                        }
                    }
                    Err(reason) => {
                        if let Some(average) = &mut average {
                            average.reset();
                        }
                        Sample::unavailable(reason)
                    }
                };
                record(&state, index, &check.id, sample, &mut last_health);
            }
        }
        probe => loop {
            interval.tick().await;
            let sample = network(&client, &probe, timeout, check.limits).await;
            if matches!(
                kind,
                CheckKind::Dns | CheckKind::Download | CheckKind::Upload
            ) {
                tracing::info!(check = check.id, health = ?sample.health, value = ?sample.value, unit = kind.unit().trim(), "network measurement");
            }
            record(&state, index, &check.id, sample, &mut last_health);
        },
    }
}

fn record(
    state: &Mutex<Buffer>,
    index: usize,
    id: &str,
    sample: Sample,
    last_health: &mut Option<Health>,
) {
    if *last_health != Some(sample.health) {
        tracing::info!(check = id, health = ?sample.health, detail = sample.detail.as_deref().unwrap_or(""), "check state changed");
        *last_health = Some(sample.health);
    }
    state
        .lock()
        .expect("collector buffer poisoned")
        .record(index, sample);
}

async fn network(client: &Client, probe: &Probe, timeout: Duration, limits: Limits) -> Sample {
    let kind = probe.kind();
    match tokio::time::timeout(timeout, async {
        let started = Instant::now();
        match probe {
            Probe::Application { url, expected_status, degraded_statuses, unconfirmed_statuses, token } => {
                let mut request = client.get(url.clone()).header(header::CACHE_CONTROL, "no-cache, no-store");
                if let Some(token) = token { request = request.bearer_auth(token); }
                let elapsed = || started.elapsed().as_secs_f64() * 1_000.0;
                match request.send().await {
                    Ok(response) => {
                        let status = response.status();
                        let value = elapsed();
                        if unconfirmed_statuses.contains(&status.as_u16()) {
                            Sample { health: Health::Unknown, warming_up: false, value: None, http_status: Some(status.as_u16()),
                                detail: Some(format!("Health endpoint returned HTTP {}, configured as unconfirmed.", status.as_u16())) }
                        } else if degraded_statuses.contains(&status.as_u16()) {
                            Sample { health: Health::Degraded, warming_up: false, value: Some(value), http_status: Some(status.as_u16()),
                                detail: Some(format!("Health endpoint returned HTTP {}, configured as degraded.", status.as_u16())) }
                        } else if expected_status.map_or_else(|| status.is_success(), |code| code == status.as_u16()) {
                            let mut sample = limits.evaluate(value, kind);
                            sample.http_status = Some(status.as_u16());
                            if status == StatusCode::UNAUTHORIZED && !response.headers().contains_key(header::WWW_AUTHENTICATE) {
                                sample.health = Health::Down;
                                sample.detail = Some("Protected endpoint did not send an authentication challenge.".into());
                            }
                            sample
                        } else {
                            let expectation = expected_status.map_or_else(|| "a 2xx response".into(), |code| format!("HTTP {code}"));
                            Sample { health: Health::Down, warming_up: false, value: Some(value), http_status: Some(status.as_u16()),
                                detail: Some(format!("Health endpoint returned HTTP {status_code}; expected {expectation}.", status_code = status.as_u16())) }
                        }
                    }
                    Err(error) => failed_probe(network_error(&error)),
                }
            }
            Probe::Dns(dns) => match dns.check().await {
                Ok(()) => limits.evaluate(started.elapsed().as_secs_f64() * 1_000.0, kind),
                Err(reason) => failed_probe(reason),
            },
            Probe::UnconfiguredApplication(reason) => Sample::unavailable(reason),
            Probe::Download { url, bytes } => {
                let response = client.get(url.clone())
                    .header(header::RANGE, format!("bytes=0-{}", bytes - 1))
                    .header(header::CACHE_CONTROL, "no-cache, no-store")
                    .header(header::ACCEPT_ENCODING, "identity")
                    .send().await;
                let mut response = match response {
                    Ok(response) if response.status().is_success() => response,
                    Ok(response) => return throughput_http_error(response.status()),
                    Err(error) => return failed_probe(network_error(&error)),
                };
                let mut transferred = 0;
                while transferred < *bytes {
                    match response.chunk().await {
                        Ok(Some(chunk)) => transferred += (chunk.len() as u64).min(bytes - transferred),
                        Ok(None) => return failed_probe("Download ended before the configured byte count."),
                        Err(error) => return failed_probe(network_error(&error)),
                    }
                }
                limits.evaluate(mbps(*bytes, started.elapsed()), kind)
            }
            Probe::Upload { url, body } => {
                let length = body.len() as u64;
                let response = client.post(url.clone())
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .body(body.clone())
                    .send().await;
                match response {
                    Ok(response) if response.status().is_success() => limits.evaluate(mbps(length, started.elapsed()), kind),
                    Ok(response) => throughput_http_error(response.status()),
                    Err(error) => failed_probe(network_error(&error)),
                }
            }
            Probe::Local(_) => unreachable!("not a network probe"),
        }
    }).await {
        Ok(sample) => sample,
        Err(_) if kind == CheckKind::Application => failed_probe("Health endpoint timed out."),
        Err(_) if kind == CheckKind::Dns => failed_probe("DNS query timed out."),
        Err(_) => failed_probe("Throughput probe timed out."),
    }
}

fn failed_probe(reason: &str) -> Sample {
    Sample {
        health: Health::Down,
        warming_up: false,
        value: None,
        http_status: None,
        detail: Some(reason.into()),
    }
}

fn throughput_http_error(status: StatusCode) -> Sample {
    let mut sample = failed_probe(&format!(
        "Throughput endpoint returned HTTP {}.",
        status.as_u16()
    ));
    sample.http_status = Some(status.as_u16());
    sample
}

fn network_error(error: &reqwest::Error) -> &'static str {
    // Request URLs can carry sensitive query strings; never print Reqwest's full error.
    if error.is_timeout() {
        "Request timed out."
    } else if error.is_connect() {
        "Could not connect to the endpoint."
    } else {
        "HTTP request or response failed."
    }
}

fn mbps(bytes: u64, elapsed: Duration) -> f64 {
    bytes as f64 * 8.0 / (elapsed.as_secs_f64().max(0.000_001) * 1_000_000.0)
}

async fn report_loop(
    state: Arc<Mutex<Buffer>>,
    client: Client,
    url: Url,
    token: String,
    period: Duration,
    timeout: Duration,
) {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut was_failing = false;
    let mut has_reported = false;
    let mut reported_all_checks = false;
    let mut last_failure = None::<String>;
    loop {
        interval.tick().await;
        let report = state.lock().expect("collector buffer poisoned").report();
        let result = client
            .post(url.clone())
            .bearer_auth(&token)
            .timeout(timeout)
            .json(&report)
            .send()
            .await;
        let failure = match result {
            Ok(response) if response.status() == StatusCode::NO_CONTENT => {
                let dropped = {
                    let mut buffer = state.lock().expect("collector buffer poisoned");
                    buffer.acknowledge(&report);
                    std::mem::take(&mut buffer.dropped)
                };
                if !has_reported {
                    has_reported = true;
                    tracing::info!("vault accepted first report");
                } else if was_failing {
                    tracing::info!("vault reports resumed");
                }
                if dropped > 0 {
                    tracing::warn!(
                        dropped,
                        "older samples were dropped from the in-memory backlog"
                    );
                }
                if !reported_all_checks
                    && report
                        .checks
                        .iter()
                        .all(|check| check.observation.is_some())
                {
                    reported_all_checks = true;
                    tracing::info!(
                        checks = report.checks.len(),
                        "vault accepted a report with readings from all configured checks"
                    );
                }
                was_failing = false;
                None
            }
            Ok(response) => Some(format!(
                "vault returned HTTP {}",
                response.status().as_u16()
            )),
            Err(error) => Some(network_error(&error).into()),
        };
        if let Some(reason) = &failure {
            if last_failure.as_ref() != Some(reason) {
                tracing::warn!(
                    reason,
                    "report not accepted by vault; keeping recent samples"
                );
            }
            was_failing = true;
        }
        last_failure = failure;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_decimal_megabits_per_second() {
        assert_eq!(mbps(1_000_000, Duration::from_secs(2)), 4.0);
    }

    #[test]
    fn acknowledging_a_report_keeps_new_samples() {
        let mut buffer = Buffer {
            checks: vec![CheckReport {
                id: "cpu".into(),
                label: "CPU".into(),
                kind: CheckKind::Cpu,
                application: None,
                stale_after_seconds: 20,
                observation: None,
            }],
            latest: vec![None],
            queue: VecDeque::new(),
            dropped: 0,
        };
        buffer.record(0, Limits::default().evaluate(55.0, CheckKind::Cpu));
        let report = buffer.report();
        buffer.record(0, Limits::default().evaluate(23.0, CheckKind::Cpu));
        buffer.acknowledge(&report);
        assert_eq!(buffer.queue.len(), 1);
        assert_eq!(
            buffer.report().history[0].observation.sample.value,
            Some(23.0)
        );
    }
}
