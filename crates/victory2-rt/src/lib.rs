//! Ray tracing: three states, and never a silent one.
//!
//! Decision F in `docs/victory2/design.md`. The first layer leaves the ray-tracing path
//! off — its acceleration-structure builder is not translated — so about 237 ray-tracing
//! stages a frame are dropped. That is a defensible choice; what is not defensible is
//! that the price of turning the path on was only learned by turning it on, which took
//! the frame to 2.5 fps.
//!
//! So the switch has three states, and the third exists so that the price can be known
//! before it is paid:
//!
//! - [`Mode::Off`] — the stages are dropped, and counted.
//! - [`Mode::On`] — the structures are built and the stages dispatched.
//! - [`Mode::OffButCounted`] — the stages are dropped, and *what they would have cost* is
//!   estimated into the frame report from the work they name: a structure built over this
//!   many primitives, a dispatch over this many threads.
//!
//! The estimate is an estimate: it is a model, stated as such, and every report says so.
//! The point is to be able to answer "what would ray tracing cost here" without a run that
//! has already lost the frame rate needed to look at the answer.

/// What ray tracing is set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Dropped, and counted as dropped with no estimate.
    Off,
    /// Built and dispatched.
    On,
    /// Dropped, but with the cost it would have had estimated into the report.
    OffButCounted,
}

impl Mode {
    /// The mode named by text, as the layer's switch gives it. Anything unrecognised is
    /// `Off`: a switch that cannot be read must not turn a path on by accident.
    pub fn named(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "on" | "1" | "true" => Self::On,
            "counted" | "off-but-counted" | "estimate" => Self::OffButCounted,
            _ => Self::Off,
        }
    }

    /// What to do with a ray-tracing stage in this mode.
    pub fn stage(self) -> Action {
        match self {
            Self::On => Action::Run,
            Self::Off => Action::Drop { counted: false },
            Self::OffButCounted => Action::Drop { counted: true },
        }
    }
}

/// What happens to one stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// It runs.
    Run,
    /// It is dropped. `counted` says whether its cost goes into the estimate.
    Drop { counted: bool },
}

/// One structure build, as the estimate needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    /// How many primitives the structure covers.
    pub primitives: u64,
}

/// One dispatch over the structure, as the estimate needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trace {
    /// How many rays (threads) the dispatch asks for.
    pub rays: u64,
}

/// What was dropped, and what it is estimated to have cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dropped {
    /// How many stages were dropped.
    pub stages: u64,
    /// How many primitives would have been built over.
    pub primitives: u64,
    /// How many rays would have been traced.
    pub rays: u64,
}

/// The estimate's two constants, in nanoseconds of card time.
///
/// **These are a model, not a measurement.** They say "a primitive through a builder costs
/// this much, a ray through a structure costs this much", and they are deliberately on the
/// high side so that the estimate is a warning rather than a comfort. A run that reports
/// them should say they are a model; when the path is turned on for real, these numbers
/// are what gets replaced by the measurement.
pub const NS_A_PRIMITIVE: f64 = 2.0;
/// Nanoseconds one ray is taken to cost. See [`NS_A_PRIMITIVE`].
pub const NS_A_RAY: f64 = 40.0;

impl Dropped {
    /// Take in a dropped structure build.
    pub fn built(&mut self, build: Build) {
        self.stages += 1;
        self.primitives += build.primitives;
    }

    /// Take in a dropped trace.
    pub fn traced(&mut self, trace: Trace) {
        self.stages += 1;
        self.rays += trace.rays;
    }

    /// The card time the dropped stages are estimated to have cost, in microseconds.
    ///
    /// A model over two constants — see [`NS_A_PRIMITIVE`] and [`NS_A_RAY`].
    pub fn estimated_us(&self) -> f64 {
        (self.primitives as f64 * NS_A_PRIMITIVE + self.rays as f64 * NS_A_RAY) / 1_000.0
    }

    /// Whether anything was dropped at all.
    pub fn any(&self) -> bool {
        self.stages > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_switch_turns_nothing_on() {
        for text in ["", "no", "maybe", "off", "2", "On?"] {
            assert_eq!(Mode::named(text), Mode::Off, "{text:?}");
        }
    }

    #[test]
    fn the_three_states_are_named() {
        assert_eq!(Mode::named("on"), Mode::On);
        assert_eq!(Mode::named(" ON "), Mode::On);
        assert_eq!(Mode::named("1"), Mode::On);
        assert_eq!(Mode::named("counted"), Mode::OffButCounted);
        assert_eq!(Mode::named("off-but-counted"), Mode::OffButCounted);
        assert_eq!(Mode::named("off"), Mode::Off);
    }

    #[test]
    fn off_drops_without_a_count_and_counted_drops_with_one() {
        assert_eq!(Mode::Off.stage(), Action::Drop { counted: false });
        assert_eq!(Mode::OffButCounted.stage(), Action::Drop { counted: true });
        assert_eq!(Mode::On.stage(), Action::Run);
    }

    #[test]
    fn a_dropped_stage_is_counted_and_estimated() {
        let mut dropped = Dropped::default();
        assert!(!dropped.any());
        dropped.built(Build { primitives: 1_000 });
        dropped.traced(Trace { rays: 100 });
        assert_eq!(dropped.stages, 2);
        assert!(dropped.any());
        // (1,000 primitives × 2 ns + 100 rays × 40 ns = 6,000 ns = 6 µs.)
        assert!((dropped.estimated_us() - 6.0).abs() < 1e-9);
    }

    #[test]
    fn the_estimate_grows_with_the_work_it_names() {
        let mut small = Dropped::default();
        small.traced(Trace { rays: 1_000 });
        let mut large = Dropped::default();
        large.traced(Trace { rays: 1_000_000 });
        assert!(large.estimated_us() > small.estimated_us());
    }

    #[test]
    fn nothing_dropped_estimates_nothing() {
        let dropped = Dropped::default();
        assert_eq!(dropped.estimated_us(), 0.0);
        assert!(!dropped.any());
    }
}
