use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

struct Segment {
    start: Instant,
    end: Instant,
    value: f64,
}

/// Time-weighted trailing mean, with a coverage flag for threshold evaluation.
pub struct Average {
    window: Duration,
    max_gap: Duration,
    previous: Option<(Instant, f64)>,
    segments: VecDeque<Segment>,
}

impl Average {
    pub fn new(window: Duration, cadence: Duration) -> Self {
        Self {
            window,
            max_gap: 2 * cadence,
            previous: None,
            segments: VecDeque::new(),
        }
    }

    pub fn reset(&mut self) {
        self.previous = None;
        self.segments.clear();
    }

    pub fn observe(&mut self, now: Instant, value: f64, interval_reading: bool) -> (f64, bool) {
        let Some((start, previous_value)) = self.previous.replace((now, value)) else {
            return (value, false);
        };
        let elapsed = now.duration_since(start);
        if elapsed > self.max_gap {
            self.reset();
            self.previous = Some((now, value));
            return (value, false);
        }
        if !elapsed.is_zero() {
            // CPU measures the interval ending at this reading; temperature is
            // instantaneous, so hold the previous reading until it changes.
            let value = if interval_reading {
                value
            } else {
                previous_value
            };
            self.segments.push_back(Segment {
                start,
                end: now,
                value,
            });
        }
        let cutoff = now.checked_sub(self.window).unwrap_or(start);
        while self.segments.front().is_some_and(|s| s.end <= cutoff) {
            self.segments.pop_front();
        }
        let Some(first) = self.segments.front() else {
            return (value, false);
        };
        let covered = now.duration_since(first.start.max(cutoff));
        // Sum deltas from a nearby reference. This keeps a constant reading at
        // exactly the same value, even if samples came in at irregular times.
        let reference = first.value;
        let integral: f64 = self
            .segments
            .iter()
            .map(|segment| {
                let duration = segment.end.duration_since(segment.start.max(cutoff));
                duration.as_secs_f64() * (segment.value - reference)
            })
            .sum();
        (
            reference + integral / covered.as_secs_f64(),
            covered >= self.window,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn short_spikes_do_not_trip_limit_but_sustained_load_does() {
        let start = Instant::now();
        for interval in [false, true] {
            let mut average = Average::new(secs(1800), secs(60));
            for i in 0..30 {
                let value = if i == 10 { 100.0 } else { 80.0 };
                assert!(!average.observe(start + secs(i * 60), value, interval).1);
            }
            let (first, complete) = average.observe(start + secs(1800), 80.0, interval);
            assert!(complete);
            assert!((first - (80.0 + 20.0 / 30.0)).abs() < 1e-8);
            for i in 31..=60 {
                average.observe(start + secs(i * 60), 96.0, interval);
            }
            assert_eq!(
                average.observe(start + secs(3660), 96.0, interval),
                (96.0, true)
            );
            for i in 62..=92 {
                average.observe(start + secs(i * 60), 90.0, interval);
            }
            assert_eq!(
                average.observe(start + secs(5580), 90.0, interval),
                (90.0, true)
            );
        }
    }

    #[test]
    fn weights_irregular_samples_and_clips_at_window_edge() {
        let start = Instant::now();
        let mut average = Average::new(secs(12), secs(6));
        assert_eq!(average.observe(start, 80.0, false), (80.0, false));
        assert_eq!(
            average.observe(start + secs(5), 100.0, false),
            (80.0, false)
        );
        assert_eq!(
            average.observe(start + secs(17), 90.0, false),
            (100.0, true)
        );
        assert_eq!(average.observe(start + secs(23), 90.0, false), (95.0, true));
    }

    #[test]
    fn gap_or_bad_sample_requires_new_coverage() {
        let start = Instant::now();
        let mut average = Average::new(secs(10), secs(5));
        for i in [0, 5, 10] {
            average.observe(start + secs(i), 100.0, true);
        }
        assert_eq!(
            average.observe(start + secs(22), 100.0, true),
            (100.0, false)
        );
        assert_eq!(
            average.observe(start + secs(27), 100.0, true),
            (100.0, false)
        );
        assert_eq!(
            average.observe(start + secs(32), 100.0, true),
            (100.0, true)
        );
        average.reset();
        assert_eq!(
            average.observe(start + secs(37), 100.0, true),
            (100.0, false)
        );
    }
}
