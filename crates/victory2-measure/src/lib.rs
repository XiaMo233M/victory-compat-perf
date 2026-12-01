//! Measuring a frame without changing it: distributions instead of medians of runs, and
//! two configurations inside one run instead of two runs in different scenes.
//!
//! This is decision G in `docs/victory2/design.md`, and it exists because of how the
//! first layer's numbers went wrong. Its figures came from a diagnostics build (which
//! changes what it measures) and from whole runs compared across scenes, where the
//! same code gave 21 µs a draw in one window and 29 in the next — so several of its
//! conclusions had to be retracted, and one of them ("asynchronous submission is 34 %
//! faster") turned out to compare a run against a run that already had it on.
//!
//! Two pieces, both testable without a device:
//!
//! - [`Histogram`]: every frame's cost goes into fixed buckets, and a report gives
//!   p25 / median / p75 / p95. One run then says what three runs used to be asked for,
//!   and the spread is visible instead of hidden behind a median.
//! - [`Phases`]: a switch alternates with its own absence every few seconds, at a
//!   present, so that both sides see the same scene. The first second of each phase is
//!   left out, because a change of configuration is not free at the moment it happens.

/// A distribution of frame costs in microseconds, in fixed buckets.
#[derive(Clone, Debug)]
pub struct Histogram {
    /// How wide one bucket is, in microseconds.
    width_us: f64,
    /// The count in each bucket.
    buckets: Vec<u32>,
    /// How many samples were taken.
    count: u64,
}

impl Histogram {
    /// A histogram with buckets `width_us` wide, covering up to `up_to_us`.
    pub fn new(width_us: f64, up_to_us: f64) -> Self {
        assert!(width_us > 0.0 && up_to_us > 0.0, "a histogram needs a positive width and range");
        let buckets = (up_to_us / width_us).ceil() as usize + 1;
        Self { width_us, buckets: vec![0; buckets], count: 0 }
    }

    /// A histogram for frame times, in microseconds: 0.1 ms buckets up to 200 ms, which
    /// covers 5 fps to well beyond 60, and the last bucket holds anything slower.
    pub fn frames() -> Self {
        Self::new(100.0, 200_000.0)
    }

    /// Take one sample.
    pub fn add(&mut self, us: f64) {
        if !us.is_finite() || us < 0.0 {
            return;
        }
        let index = (us / self.width_us) as usize;
        let index = index.min(self.buckets.len() - 1);
        self.buckets[index] += 1;
        self.count += 1;
    }

    /// How many samples were taken.
    pub fn count(&self) -> u64 {
        self.count
    }

    /// The cost at the `q` quantile, from the bucket it falls in: `0.5` is the median.
    /// `None` when nothing was sampled.
    pub fn quantile(&self, q: f64) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let q = q.clamp(0.0, 1.0);
        // (The sample this quantile lands on, counting from one.)
        let wanted = ((q * self.count as f64).ceil() as u64).max(1);
        let mut seen = 0u64;
        for (index, bucket) in self.buckets.iter().enumerate() {
            seen += u64::from(*bucket);
            if seen >= wanted {
                // (The middle of the bucket, which is as good as a bucketed answer gets.)
                return Some((index as f64 + 0.5) * self.width_us);
            }
        }
        Some((self.buckets.len() as f64) * self.width_us)
    }

    /// The median, for the common question.
    pub fn median(&self) -> Option<f64> {
        self.quantile(0.5)
    }

    /// Fold another histogram of the same shape into this one.
    pub fn merge(&mut self, other: &Self) {
        assert_eq!(self.buckets.len(), other.buckets.len(), "histograms of different shapes");
        for (mine, theirs) in self.buckets.iter_mut().zip(&other.buckets) {
            *mine += *theirs;
        }
        self.count += other.count;
    }

    /// A report of the distribution, or `None` when nothing was sampled.
    pub fn report(&self) -> Option<Report> {
        if self.count == 0 {
            return None;
        }
        Some(Report {
            count: self.count,
            p25: self.quantile(0.25)?,
            median: self.median()?,
            p75: self.quantile(0.75)?,
            p95: self.quantile(0.95)?,
        })
    }
}

/// What a histogram says, in one line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
    /// How many frames were sampled.
    pub count: u64,
    /// The first quartile.
    pub p25: f64,
    /// The middle.
    pub median: f64,
    /// The third quartile.
    pub p75: f64,
    /// The tail that decides whether a frame rate is steady.
    pub p95: f64,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} frames: p25 {:.1} median {:.1} p75 {:.1} p95 {:.1} µs",
            self.count, self.p25, self.median, self.p75, self.p95
        )
    }
}

/// Two configurations inside one run: switch `n` is on in the phases whose number has
/// bit `n` set, and a phase lasts `seconds`.
#[derive(Clone, Debug)]
pub struct Phases {
    seconds: f64,
    switches: Vec<String>,
    /// How long into a phase a sample is still ignored, in seconds.
    settle: f64,
}

impl Phases {
    /// Phases of `seconds` each, cycling through every combination of `switches`.
    /// `settle` seconds at the start of each phase are left out.
    pub fn new(seconds: f64, switches: &[&str], settle: f64) -> Self {
        assert!(seconds > 0.0, "a phase needs a length");
        assert!(!switches.is_empty() && switches.len() <= 8, "one to eight switches");
        Self {
            seconds,
            switches: switches.iter().map(|s| (*s).to_string()).collect(),
            settle,
        }
    }

    /// The phase number `elapsed` seconds into the run.
    pub fn number(&self, elapsed: f64) -> u64 {
        (elapsed.max(0.0) / self.seconds) as u64
    }

    /// Whether `elapsed` seconds into the run is far enough into its phase to be sampled.
    pub fn settled(&self, elapsed: f64) -> bool {
        let into = elapsed.max(0.0) % self.seconds;
        into >= self.settle
    }

    /// The switches that are on at `elapsed`.
    pub fn on(&self, elapsed: f64) -> Vec<&str> {
        let number = self.number(elapsed);
        self.switches
            .iter()
            .enumerate()
            .filter(|(bit, _)| number >> bit & 1 != 0)
            .map(|(_, name)| name.as_str())
            .collect()
    }

    /// Whether `switch` is on at `elapsed`; `None` if it is not one of those that change.
    pub fn is_on(&self, switch: &str, elapsed: f64) -> Option<bool> {
        let bit = self.switches.iter().position(|s| s == switch)?;
        Some(self.number(elapsed) >> bit & 1 != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_histogram_says_nothing() {
        let histogram = Histogram::frames();
        assert_eq!(histogram.count(), 0);
        assert_eq!(histogram.median(), None);
        assert_eq!(histogram.report(), None);
    }

    #[test]
    fn one_sample_is_the_median() {
        let mut histogram = Histogram::new(100.0, 10_000.0);
        histogram.add(1_234.0);
        let median = histogram.median().expect("one sample");
        // (The bucket's middle: 12 × 100 µs plus half a bucket.)
        assert!((median - 1_250.0).abs() < 51.0, "median was {median}");
    }

    #[test]
    fn the_quantiles_climb_with_the_data() {
        let mut histogram = Histogram::new(100.0, 100_000.0);
        for i in 1..=100 {
            histogram.add(f64::from(i) * 100.0);
        }
        let report = histogram.report().expect("a hundred samples");
        assert_eq!(report.count, 100);
        assert!(report.p25 < report.median, "{report}");
        assert!(report.median < report.p75, "{report}");
        assert!(report.p75 < report.p95, "{report}");
        // (Roughly where the data puts them.)
        assert!((report.median - 5_050.0).abs() < 200.0, "{report}");
    }

    #[test]
    fn a_slow_frame_lands_in_the_last_bucket_and_does_not_break_the_report() {
        let mut histogram = Histogram::new(100.0, 1_000.0);
        histogram.add(50.0);
        histogram.add(9_999_999.0);
        let report = histogram.report().expect("two samples");
        assert_eq!(report.count, 2);
        assert!(report.p95 <= 1_100.0, "{report}");
    }

    #[test]
    fn nonsense_samples_are_ignored() {
        let mut histogram = Histogram::frames();
        histogram.add(f64::NAN);
        histogram.add(-1.0);
        histogram.add(f64::INFINITY);
        assert_eq!(histogram.count(), 0);
    }

    #[test]
    fn two_histograms_add_up() {
        let mut one = Histogram::new(100.0, 10_000.0);
        let mut two = Histogram::new(100.0, 10_000.0);
        one.add(100.0);
        two.add(900.0);
        two.add(900.0);
        one.merge(&two);
        assert_eq!(one.count(), 3);
        assert!(one.median().expect("three") > 500.0);
    }

    #[test]
    fn the_phases_walk_every_combination() {
        let phases = Phases::new(10.0, &["A"], 1.0);
        assert_eq!(phases.number(0.0), 0);
        assert_eq!(phases.on(0.0), Vec::<&str>::new());
        assert_eq!(phases.on(10.0), vec!["A"]);
        assert_eq!(phases.on(20.0), Vec::<&str>::new());
        assert_eq!(phases.number(25.0), 2);
    }

    #[test]
    fn two_switches_make_four_phases() {
        let phases = Phases::new(5.0, &["A", "B"], 1.0);
        assert_eq!(phases.on(0.5), Vec::<&str>::new());
        assert_eq!(phases.on(5.5), vec!["A"]);
        assert_eq!(phases.on(10.5), vec!["B"]);
        assert_eq!(phases.on(15.5), vec!["A", "B"]);
        assert_eq!(phases.on(20.5), Vec::<&str>::new());
    }

    #[test]
    fn the_start_of_a_phase_is_not_sampled() {
        let phases = Phases::new(10.0, &["A"], 1.0);
        assert!(!phases.settled(0.0));
        assert!(!phases.settled(0.5));
        assert!(phases.settled(1.0));
        assert!(phases.settled(9.9));
        assert!(!phases.settled(10.2));
        assert!(phases.settled(11.5));
    }

    #[test]
    fn a_switch_not_in_the_phases_is_not_decided_by_them() {
        let phases = Phases::new(10.0, &["A"], 1.0);
        assert_eq!(phases.is_on("A", 10.0), Some(true));
        assert_eq!(phases.is_on("B", 10.0), None);
    }
}
