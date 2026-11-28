// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Ops
// SPDX-License-Identifier: Apache-2.0

//! Pure domain logic: breach probability, capacity projection and report
//! aggregation.
//!
//! Two properties are load-bearing:
//!
//! 1. **Breach risk is scored per commitment.** One combined score would hide
//!    that a ticket can be comfortably inside its resolution target while
//!    already in breach of its response target.
//! 2. **Elapsed time excludes customer-held time.** The ratio that drives the
//!    probability consumes effective elapsed time, never the raw wall clock.
//!
//! See `DESIGN.md` section 2 and section 8.

/// The breach probability for one commitment.
///
/// The heuristic is the consumed fraction of the promise, weighted by priority.
/// It is deliberately stated rather than learned: a learned model would change
/// the tuning surface without changing this function's contract.
///
/// `elapsed_secs` is **effective** elapsed time, already net of customer-held
/// minutes. `window_secs` is the promise. A non-positive window means there is
/// no clock to breach, so the probability is zero rather than a division by zero.
pub fn breach_probability(elapsed_secs: i64, window_secs: i64, priority: u8) -> f64 {
    if window_secs <= 0 {
        return 0.0;
    }
    let ratio = (elapsed_secs as f64 / window_secs as f64).clamp(0.0, 2.0);
    // Priority 1 is the most urgent. It raises the probability for the same
    // consumed fraction, because a critical ticket at 60 percent of its window
    // is closer to a problem than a low-priority one.
    let urgency = match priority {
        1 => 1.25,
        2 => 1.10,
        3 => 1.0,
        _ => 0.9,
    };
    (ratio * urgency).clamp(0.0, 1.0)
}

/// Whether a probability is at or above the escalation threshold.
pub fn is_at_risk(probability: f64, threshold: f64) -> bool {
    threshold > 0.0 && probability >= threshold
}

/// The utilisation of a capacity series, as a proportion of 100.
///
/// A zero-capacity resource is reported as fully used rather than dividing by
/// zero: an unconfigured capacity is not spare capacity.
pub fn utilisation_pct(used: f64, capacity: f64) -> f64 {
    if capacity <= 0.0 {
        return 100.0;
    }
    (used / capacity) * 100.0
}

/// Whether utilisation has crossed a threshold.
pub fn crosses_threshold(used: f64, capacity: f64, threshold_pct: f64) -> bool {
    utilisation_pct(used, capacity) >= threshold_pct
}

/// Project the instant a series exhausts its capacity.
///
/// `points` are `(epoch_seconds, used)` samples in ascending order. The
/// projection fits the mean per-second growth between the first and last sample
/// and asks how long the remaining headroom lasts. Fewer than two samples, or a
/// flat or falling series, projects nothing: a forecast of exhaustion from a
/// flat line is noise presented as a warning.
pub fn project_exhaustion(points: &[(i64, f64)], capacity: f64) -> Option<i64> {
    if points.len() < 2 || capacity <= 0.0 {
        return None;
    }
    let (t0, u0) = points[0];
    let (t1, u1) = points[points.len() - 1];
    let dt = t1 - t0;
    if dt <= 0 {
        return None;
    }
    let growth_per_sec = (u1 - u0) / dt as f64;
    if growth_per_sec <= 0.0 {
        return None;
    }
    let remaining = capacity - u1;
    if remaining <= 0.0 {
        // Already at or past capacity: the exhaustion instant is now.
        return Some(t1);
    }
    let secs_to_exhaustion = remaining / growth_per_sec;
    Some(t1 + secs_to_exhaustion.round() as i64)
}

/// A report aggregate over a set of tickets.
#[derive(Debug, Clone, PartialEq)]
pub struct TicketAggregate {
    /// How many tickets the period held.
    pub opened: i64,
    /// How many reached a resolution.
    pub resolved: i64,
    /// How many breached the response promise.
    pub tto_breached: i64,
    /// How many breached the resolution promise.
    pub ttr_breached: i64,
}

impl TicketAggregate {
    /// The resolution rate as a proportion of 100.
    pub fn resolution_rate_pct(&self) -> f64 {
        if self.opened <= 0 {
            return 0.0;
        }
        (self.resolved as f64 / self.opened as f64) * 100.0
    }

    /// The response breach rate as a proportion of 100.
    pub fn tto_breach_rate_pct(&self) -> f64 {
        if self.opened <= 0 {
            return 0.0;
        }
        (self.tto_breached as f64 / self.opened as f64) * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unstarted_clock_is_not_at_risk() {
        assert_eq!(breach_probability(0, 3600, 2), 0.0);
    }

    #[test]
    fn a_half_consumed_window_is_around_half() {
        let p = breach_probability(1_800, 3_600, 3);
        assert!((p - 0.5).abs() < 1e-9);
    }

    #[test]
    fn a_passed_window_saturates_at_one() {
        assert_eq!(breach_probability(7_200, 3_600, 1), 1.0);
    }

    #[test]
    fn priority_raises_the_probability_for_the_same_fraction() {
        let low = breach_probability(1_800, 3_600, 4);
        let critical = breach_probability(1_800, 3_600, 1);
        assert!(critical > low);
    }

    #[test]
    fn a_zero_window_is_not_a_breach() {
        assert_eq!(breach_probability(100, 0, 1), 0.0);
    }

    #[test]
    fn the_risk_threshold_is_inclusive_and_needs_a_value() {
        assert!(is_at_risk(0.8, 0.8));
        assert!(!is_at_risk(0.79, 0.8));
        assert!(!is_at_risk(0.99, 0.0));
    }

    #[test]
    fn zero_capacity_is_fully_used() {
        assert_eq!(utilisation_pct(10.0, 0.0), 100.0);
        assert!(crosses_threshold(10.0, 0.0, 80.0));
    }

    #[test]
    fn a_threshold_crossing_is_inclusive() {
        assert!(crosses_threshold(80.0, 100.0, 80.0));
        assert!(!crosses_threshold(79.9, 100.0, 80.0));
    }

    #[test]
    fn a_rising_series_projects_an_instant() {
        // 100 units a day, 300 used of 400 after two days.
        let points = vec![(0, 100.0), (86_400, 200.0), (172_800, 300.0)];
        let at = project_exhaustion(&points, 400.0).expect("a rising series");
        // 100 remaining at 100 per day is one more day past the last sample.
        assert_eq!(at, 172_800 + 86_400);
    }

    #[test]
    fn a_flat_or_falling_series_projects_nothing() {
        assert_eq!(
            project_exhaustion(&[(0, 100.0), (86_400, 100.0)], 400.0),
            None
        );
        assert_eq!(
            project_exhaustion(&[(0, 200.0), (86_400, 100.0)], 400.0),
            None
        );
    }

    #[test]
    fn a_single_sample_projects_nothing() {
        assert_eq!(project_exhaustion(&[(0, 100.0)], 400.0), None);
        assert_eq!(project_exhaustion(&[], 400.0), None);
    }

    #[test]
    fn a_series_past_capacity_exhausts_now() {
        let points = vec![(0, 100.0), (86_400, 500.0)];
        assert_eq!(project_exhaustion(&points, 400.0), Some(86_400));
    }

    #[test]
    fn aggregate_rates_handle_an_empty_period() {
        let empty = TicketAggregate {
            opened: 0,
            resolved: 0,
            tto_breached: 0,
            ttr_breached: 0,
        };
        assert_eq!(empty.resolution_rate_pct(), 0.0);
        assert_eq!(empty.tto_breach_rate_pct(), 0.0);
    }

    #[test]
    fn aggregate_rates_compute_from_the_counts() {
        let agg = TicketAggregate {
            opened: 200,
            resolved: 150,
            tto_breached: 10,
            ttr_breached: 20,
        };
        assert!((agg.resolution_rate_pct() - 75.0).abs() < 1e-9);
        assert!((agg.tto_breach_rate_pct() - 5.0).abs() < 1e-9);
    }
}
