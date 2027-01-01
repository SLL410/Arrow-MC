use super::{TickMetrics, TickReport, TickTelemetry};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{MapAccess, Visitor},
    ser::SerializeMap,
};
use std::time::{Duration, Instant};
use std::{
    fmt,
    iter::{FusedIterator, Zip},
    marker::PhantomData,
    num::NonZeroUsize,
    ops::Index,
    slice,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TickPhase {
    LifecycleAdmission,
    InboxDrain,
    MiningAndPlayerActions,
    DropTickAndMerge,
    EffectTick,
    WorldChunkStageAndLight,
    PersistDispatch,
    PublishFlush,
    MetricsFinalize,
}

impl TickPhase {
    /// The declaration order is the canonical fixed phase array index.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Single explicit schedule. A phase implementation cannot reorder another
/// phase. In particular, drop plans and commits stay in DropTickAndMerge.
pub const TICK_PHASE_ORDER: [TickPhase; 9] = [
    TickPhase::LifecycleAdmission,
    TickPhase::InboxDrain,
    TickPhase::MiningAndPlayerActions,
    TickPhase::DropTickAndMerge,
    TickPhase::EffectTick,
    TickPhase::WorldChunkStageAndLight,
    TickPhase::PersistDispatch,
    TickPhase::PublishFlush,
    TickPhase::MetricsFinalize,
];

/// Fixed inline storage for the nine known phase keys. The outer Option
/// tracks key presence, independently of the value (CPU None is a present
/// observation of unavailable CPU time, not an absent phase).
#[derive(Clone, PartialEq, Eq)]
pub struct FixedPhaseTimings<T> {
    slots: [Option<T>; TICK_PHASE_ORDER.len()],
}

pub type TickPhaseTimings = FixedPhaseTimings<u64>;
pub type TickPhaseCpuTimings = FixedPhaseTimings<Option<u64>>;

impl<T> FixedPhaseTimings<T> {
    pub const fn new() -> Self {
        Self {
            slots: [const { None }; TICK_PHASE_ORDER.len()],
        }
    }
    pub fn insert(&mut self, phase: TickPhase, value: T) -> Option<T> {
        self.slots[phase.index()].replace(value)
    }
    pub fn get(&self, phase: &TickPhase) -> Option<&T> {
        self.slots[phase.index()].as_ref()
    }
    pub fn get_mut(&mut self, phase: &TickPhase) -> Option<&mut T> {
        self.slots[phase.index()].as_mut()
    }
    pub fn contains_key(&self, phase: &TickPhase) -> bool {
        self.get(phase).is_some()
    }
    pub fn remove(&mut self, phase: &TickPhase) -> Option<T> {
        self.slots[phase.index()].take()
    }
    pub fn clear(&mut self) {
        *self = Self::new();
    }
    pub fn len(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }
    pub fn is_empty(&self) -> bool {
        self.slots.iter().all(Option::is_none)
    }

    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = (&TickPhase, &T)> + DoubleEndedIterator + FusedIterator + Clone
    {
        let phases: &'static [TickPhase; TICK_PHASE_ORDER.len()] = &TICK_PHASE_ORDER;
        PhaseIter {
            slots: phases.iter().zip(self.slots.iter()),
            remaining: self.len(),
        }
    }
    pub fn keys(
        &self,
    ) -> impl ExactSizeIterator<Item = &TickPhase> + DoubleEndedIterator + FusedIterator + Clone
    {
        self.iter().map(|(phase, _)| phase)
    }
    pub fn values(
        &self,
    ) -> impl ExactSizeIterator<Item = &T> + DoubleEndedIterator + FusedIterator + Clone {
        self.iter().map(|(_, value)| value)
    }
}

impl<T> Default for FixedPhaseTimings<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Extend<(TickPhase, T)> for FixedPhaseTimings<T> {
    fn extend<I: IntoIterator<Item = (TickPhase, T)>>(&mut self, iter: I) {
        for (phase, value) in iter {
            self.insert(phase, value);
        }
    }
}

impl<T> FromIterator<(TickPhase, T)> for FixedPhaseTimings<T> {
    fn from_iter<I: IntoIterator<Item = (TickPhase, T)>>(iter: I) -> Self {
        let mut timings = Self::new();
        timings.extend(iter);
        timings
    }
}

impl<T> Index<&TickPhase> for FixedPhaseTimings<T> {
    type Output = T;
    fn index(&self, phase: &TickPhase) -> &Self::Output {
        self.get(phase).expect("no entry found for key")
    }
}

/// Ordered, exact-size iteration over present keys, retaining the map's
/// reference-valued API and reverse iteration without materializing a map.
struct PhaseIter<'a, T> {
    slots: Zip<slice::Iter<'static, TickPhase>, slice::Iter<'a, Option<T>>>,
    remaining: usize,
}

impl<T> Clone for PhaseIter<'_, T> {
    fn clone(&self) -> Self {
        Self {
            slots: self.slots.clone(),
            remaining: self.remaining,
        }
    }
}

impl<'a, T> Iterator for PhaseIter<'a, T> {
    type Item = (&'a TickPhase, &'a T);

    fn next(&mut self) -> Option<Self::Item> {
        for (phase, slot) in self.slots.by_ref() {
            if let Some(value) = slot {
                self.remaining -= 1;
                return Some((phase, value));
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T> DoubleEndedIterator for PhaseIter<'_, T> {
    fn next_back(&mut self) -> Option<Self::Item> {
        for (phase, slot) in self.slots.by_ref().rev() {
            if let Some(value) = slot {
                self.remaining -= 1;
                return Some((phase, value));
            }
        }
        None
    }
}

impl<T> ExactSizeIterator for PhaseIter<'_, T> {}
impl<T> FusedIterator for PhaseIter<'_, T> {}

impl<T: fmt::Debug> fmt::Debug for FixedPhaseTimings<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<T: Serialize> Serialize for FixedPhaseTimings<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.len()))?;
        for (phase, value) in self.iter() {
            map.serialize_entry(phase, value)?;
        }
        map.end()
    }
}

// Retain the prior map's deserialization shape, including empty/sparse maps,
// present null CPU values and the last value for a repeated key.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for FixedPhaseTimings<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PhaseVisitor<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for PhaseVisitor<T> {
            type Value = FixedPhaseTimings<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a tick phase timing map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut timings = FixedPhaseTimings::new();
                while let Some((phase, value)) = map.next_entry()? {
                    timings.insert(phase, value);
                }
                Ok(timings)
            }
        }
        deserializer.deserialize_map(PhaseVisitor(PhantomData::<T>))
    }
}

/// A fatal phase failure from the actual owner. No subsequent phase may run
/// and no successful tick report may be recorded after this error.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("tick phase {phase:?}: {message}")]
pub struct TickPhaseError {
    pub phase: TickPhase,
    pub message: String,
}

impl TickPhaseError {
    pub fn new(phase: TickPhase, message: impl Into<String>) -> Self {
        Self {
            phase,
            message: message.into(),
        }
    }
}

/// The engine owns the actual phase logic. Calls must finish synchronously
/// without waiting on disk, network, or other threads. Return measured CPU
/// microseconds for this phase, or None if CPU time is unavailable; wall
/// time is independently measured by the scheduler. Return Err on a fatal
/// phase error; the scheduler aborts without calling any remaining phases.
pub trait TickPhaseHook {
    fn run_phase(&mut self, phase: TickPhase) -> Result<Option<u64>, TickPhaseError>;
}

pub trait TickHooks: TickPhaseHook {
    /// Observe actual owner-side counters and gauges at the end of the tick.
    /// Snapshotting here must not wait on background work or poll external I/O.
    fn sample_telemetry(&mut self, tick_index: u64) -> TickTelemetry;
}

pub struct TickScheduler {
    metrics: TickMetrics,
}

impl TickScheduler {
    pub fn new(history_capacity: NonZeroUsize) -> Self {
        Self {
            metrics: TickMetrics::new(history_capacity),
        }
    }

    /// Deterministic single step; no wall-clock pacing, sleeping, retry, or
    /// game-specific branching. Wall time covers phase execution and the final
    /// telemetry snapshot and bounded history insertion, not external tick
    /// pacing or report serialization.
    pub fn run_tick(
        &mut self,
        tick_index: u64,
        hooks: &mut impl TickHooks,
    ) -> Result<TickReport, TickPhaseError> {
        let tick_started = Instant::now();
        let mut phase_timings = TickPhaseTimings::new();
        let mut phase_cpu_timings = TickPhaseCpuTimings::new();
        for phase in TICK_PHASE_ORDER {
            let phase_started = Instant::now();
            let cpu_us = hooks.run_phase(phase)?;
            phase_timings.insert(phase, elapsed_us(phase_started.elapsed()));
            phase_cpu_timings.insert(phase, cpu_us);
        }

        // Sampling is accounted in the tick wall duration, not mislabelled as
        // CPU time or attributed to a different phase callback.
        let telemetry = hooks.sample_telemetry(tick_index);

        let mut report = TickReport {
            tick_index,
            duration_us: elapsed_us(tick_started.elapsed()),
            phase_timings,
            phase_cpu_timings,
            telemetry,
        };
        report.duration_us = self
            .metrics
            .record_with_duration(report.clone(), || elapsed_us(tick_started.elapsed()));
        Ok(report)
    }

    pub fn metrics(&self) -> &TickMetrics {
        &self.metrics
    }
}

/// Round positive sub-microsecond observations upward so a duration strictly
/// longer than the budget cannot be silently classified as within it.
fn elapsed_us(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos().div_ceil(1_000)).unwrap_or(u64::MAX)
}
