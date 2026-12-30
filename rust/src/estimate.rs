//! Drain-rate and active-use time-left estimates from rolling battery history.
//!
//! Splits history into continuous active discharging sessions so overnight sleep,
//! shutdown gaps, and unmarked stealth-charging jumps do not distort the estimate,
//! then applies exponential recency weighting (7-day half-life) so the prediction
//! accumulates experience over time while adapting to recent usage changes.
use crate::history::Point;

/// Maximum gap between consecutive points in one active discharging session (75 min).
/// Online devices record a heartbeat every 20 min, so a longer gap indicates sleep,
/// shutdown, or disconnection and must not be counted as active drain time.
const MAX_ACTIVE_GAP_MS: u64 = 75 * 60 * 1000;
/// Upward jump above this threshold splits the session to exclude stealth/unflagged charging.
/// Smaller upward ticks (<= 3%) are tolerated as ADC voltage rebound and cancel out across the session.
const RECHARGE_JUMP: i32 = 3;
/// Exponential recency half-life in days: a 7-day-old session carries half the weight of today's.
const HALF_LIFE_DAYS: f64 = 7.0;
const MS_PER_HOUR: f64 = 3_600_000.0;
const MS_PER_DAY: f64 = 86_400_000.0;

/// Average active-use drain in % per hour while not charging.
/// Returns None until there is enough active discharging signal.
pub fn drain_rate_per_hour(history: &[Point]) -> Option<f64> {
    if history.len() < 2 {
        return None;
    }
    let latest_t = history.last()?.t;
    let mut sessions: Vec<Vec<&Point>> = Vec::new();
    let mut current: Vec<&Point> = Vec::new();
    let mut min_c = i32::MAX;

    for point in history {
        if point.ch {
            if current.len() >= 2 {
                sessions.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            min_c = i32::MAX;
            continue;
        }
        if let Some(&prev) = current.last() {
            let gap = point.t.saturating_sub(prev.t);
            let jumped_up = point.c - prev.c > RECHARGE_JUMP || point.c - min_c > RECHARGE_JUMP;
            if point.t <= prev.t || gap > MAX_ACTIVE_GAP_MS || jumped_up {
                if current.len() >= 2 {
                    sessions.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
                min_c = i32::MAX;
            }
        }
        min_c = min_c.min(point.c);
        current.push(point);
    }
    if current.len() >= 2 {
        sessions.push(current);
    }

    let mut weighted_drop = 0.0;
    let mut weighted_hours = 0.0;
    let mut raw_drop = 0.0;
    let mut raw_hours = 0.0;

    for session in sessions {
        let first = session[0];
        let last = *session.last().unwrap();
        let span_ms = last.t.saturating_sub(first.t);
        if span_ms == 0 {
            continue;
        }
        let hours = span_ms as f64 / MS_PER_HOUR;
        // Clamp minor end-of-session voltage rebound to 0% drop while still counting active time.
        let drop = f64::from((first.c - last.c).max(0));
        let mid_t = first.t.saturating_add(span_ms / 2);
        let age_days = latest_t.saturating_sub(mid_t) as f64 / MS_PER_DAY;
        let weight = 0.5_f64.powf(age_days / HALF_LIFE_DAYS);

        weighted_drop += weight * drop;
        weighted_hours += weight * hours;
        raw_drop += drop;
        raw_hours += hours;
    }

    if raw_drop < 2.0 || raw_hours < 0.5 || weighted_drop <= 0.0 || weighted_hours <= 0.0 {
        return None;
    }
    Some(weighted_drop / weighted_hours)
}

pub fn estimate_hours_left(history: &[Point], current_cap: i32) -> Option<f64> {
    if !(0..=100).contains(&current_cap) { return None }
    let rate = drain_rate_per_hour(history)?;
    if rate <= 0.0 { return None }
    Some(f64::from(current_cap) / rate)
}

#[allow(dead_code)]
pub fn last_charged_at(history: &[Point]) -> Option<u64> {
    for i in (0..history.len()).rev() {
        if history[i].ch { return Some(history[i].t) }
        if i > 0 && history[i].c > history[i - 1].c { return Some(history[i].t) }
    }
    None
}

/// Short label for the flyout: "~4.2 h left", "Charging", or "Need more for runtime".
pub fn time_left_label(history: &[Point], percent: i32, charging: bool, connected: bool, asleep: bool) -> String {
    use wireless_battery::i18n::tr;
    if charging && (connected || asleep) { return tr("Charging") }
    if !connected && !asleep { return tr("disconnected") }
    if asleep { return tr("asleep") }
    match estimate_hours_left(history, percent) {
        Some(hours) if hours >= 24.0 => {
            let days = hours / 24.0;
            format!("~{:.1} {}", days, tr("days left"))
        }
        Some(hours) if hours >= 1.0 => format!("~{:.1} {}", hours, tr("hours left")),
        Some(hours) => {
            let minutes = (hours * 60.0).round().max(1.0) as i32;
            format!("~{minutes} {}", tr("min left"))
        }
        None => tr("Need more for runtime"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(t: u64, c: i32, ch: bool) -> Point { Point { t, c, ch } }

    #[test]
    fn estimates_hours_from_steady_drain() {
        // 20% over 2 hours => 10%/h; at 50% => 5 hours left.
        let history = vec![
            pt(0, 70, false),
            pt(3_600_000, 60, false),
            pt(7_200_000, 50, false),
        ];
        let rate = drain_rate_per_hour(&history).unwrap();
        assert!((rate - 10.0).abs() < 0.01);
        let left = estimate_hours_left(&history, 50).unwrap();
        assert!((left - 5.0).abs() < 0.01);
    }

    #[test]
    fn ignores_overnight_sleep_gap() {
        // Day 1: 10% over 1 h (10%/h); overnight 16 h sleep gap; Day 2: 10% over 1 h (10%/h).
        let h = 3_600_000;
        let history = vec![
            pt(0, 80, false),
            pt(h, 70, false),
            pt(17 * h, 69, false),
            pt(18 * h, 59, false),
        ];
        let rate = drain_rate_per_hour(&history).unwrap();
        assert!((rate - 10.0).abs() < 0.2, "got {rate}");
    }

    #[test]
    fn cancels_small_voltage_rebound_and_splits_stealth_charge() {
        let m = 60_000;
        let history = vec![
            // Active session 1: 62 -> 63 (small rebound) -> 61 -> 59 over 60 min => 3%/h.
            pt(0, 62, false),
            pt(20 * m, 63, false),
            pt(40 * m, 61, false),
            pt(60 * m, 59, false),
            // Unflagged +10% charge jump splits session without subtracting from drain.
            pt(80 * m, 69, false),
            pt(110 * m, 67, false),
            pt(140 * m, 66, false),
        ];
        let rate = drain_rate_per_hour(&history).unwrap();
        assert!((rate - 3.0).abs() < 0.1, "got {rate}");
    }

    #[test]
    fn weights_recent_usage_higher_than_old_usage() {
        let h = 3_600_000;
        let day = 24 * h;
        let history = vec![
            // 14 days ago (weight ~0.25): 2%/h
            pt(0, 80, false),
            pt(h, 78, false),
            // Today (weight ~1.0): 10%/h
            pt(14 * day, 80, false),
            pt(14 * day + h, 70, false),
        ];
        let rate = drain_rate_per_hour(&history).unwrap();
        // Weighted average of 2%/h (0.25) and 10%/h (1.0) => (0.5 + 10) / 1.25 = 8.4%/h.
        assert!(rate > 8.0 && rate < 8.8, "got {rate}");
    }

    #[test]
    fn ignores_charging_intervals() {
        let history = vec![
            pt(0, 40, true),
            pt(3_600_000, 80, true),
            pt(7_200_000, 80, false),
        ];
        assert_eq!(drain_rate_per_hour(&history), None);
    }

    #[test]
    fn needs_enough_signal() {
        let history = vec![pt(0, 90, false), pt(60_000, 89, false)];
        assert_eq!(drain_rate_per_hour(&history), None);
    }

    #[test]
    fn finds_last_charge() {
        let history = vec![
            pt(0, 50, false),
            pt(1_000, 80, true),
            pt(2_000, 75, false),
        ];
        assert_eq!(last_charged_at(&history), Some(1_000));
    }
}
