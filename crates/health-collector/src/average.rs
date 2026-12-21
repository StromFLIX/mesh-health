use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

struct Segment {
    start: Instant,
    end: Instant,
    value: f64,
}

/// Time-weighted trailing mean. A full, uninterrupted window is required.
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

    pub fn observe(&mut self, now: Instant, value: f64, interval_reading: bool) -> Option<f64> {
        let previous = self.previous.replace((now, value));
        let (start, previous_value) = previous?;
        let elapsed = now.duration_since(start);
        if elapsed > self.max_gap {
            self.reset();
            self.previous = Some((now, value));
            return None;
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
        let cutoff = now.checked_sub(self.window)?;
        while self.segments.front().is_some_and(|s| s.end <= cutoff) {
            self.segments.pop_front();
        }
        let first = self.segments.front()?;
        if first.start > cutoff {
            return None;
        }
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
        Some(reference + integral / self.window.as_secs_f64())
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
                assert_eq!(average.observe(start + secs(i * 60), value, interval), None);
            }
            let first = average.observe(start + secs(1800), 80.0, interval).unwrap();
            assert!((first - (80.0 + 20.0 / 30.0)).abs() < 1e-8);
            for i in 31..=60 {
                average
                    .observe(start + secs(i * 60), 96.0, interval)
                    .unwrap();
            }
            assert_eq!(
                average.observe(start + secs(3660), 96.0, interval),
                Some(96.0)
            );
            for i in 62..=92 {
                average
                    .observe(start + secs(i * 60), 90.0, interval)
                    .unwrap();
            }
            assert_eq!(
                average.observe(start + secs(5580), 90.0, interval),
                Some(90.0)
            );
        }
    }

    #[test]
    fn weights_irregular_samples_and_clips_at_window_edge() {
        let start = Instant::now();
        let mut average = Average::new(secs(12), secs(6));
        average.observe(start, 80.0, false);
        average.observe(start + secs(5), 100.0, false);
        assert_eq!(average.observe(start + secs(17), 90.0, false), Some(100.0));
        assert_eq!(average.observe(start + secs(23), 90.0, false), Some(95.0));
    }

    #[test]
    fn gap_or_bad_sample_requires_new_coverage() {
        let start = Instant::now();
        let mut average = Average::new(secs(10), secs(5));
        for i in [0, 5, 10] {
            average.observe(start + secs(i), 100.0, true);
        }
        assert_eq!(average.observe(start + secs(22), 100.0, true), None);
        assert_eq!(average.observe(start + secs(27), 100.0, true), None);
        assert_eq!(average.observe(start + secs(32), 100.0, true), Some(100.0));
        average.reset();
        assert_eq!(average.observe(start + secs(37), 100.0, true), None);
    }
}
