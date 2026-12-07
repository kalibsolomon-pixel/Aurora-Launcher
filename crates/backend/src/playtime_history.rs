//! Per-day playtime, bucketed by UTC day (days since the Unix epoch) like Aurora 2.x, so imported 2.x history and
//! new sessions share one calendar. A session that crosses midnight is split between the days it covers.

use std::collections::BTreeMap;

const SECONDS_PER_DAY: u64 = 86_400;

/// Days of history kept; older days are dropped when a session is recorded.
pub const KEPT_DAYS: u64 = 366;

/// Days shown in the playtime chart, ending today.
pub const CHART_DAYS: usize = 7;

/// The UTC day containing `unix_secs`.
pub fn day_of(unix_secs: u64) -> u64 {
    unix_secs / SECONDS_PER_DAY
}

/// Adds `duration_secs` of play starting at `start_unix_secs`, split across the UTC days it covers.
pub fn add(buckets: &mut BTreeMap<u64, u64>, start_unix_secs: u64, duration_secs: u64) {
    let mut time = start_unix_secs;
    let mut left = duration_secs;
    while left > 0 {
        let day = day_of(time);
        let until_midnight = (day + 1).saturating_mul(SECONDS_PER_DAY).saturating_sub(time);
        let take = left.min(until_midnight);
        if take == 0 {
            break;
        }
        *buckets.entry(day).or_default() += take;
        time += take;
        left -= take;
    }
}

/// Drops days older than `KEPT_DAYS` before `today`.
pub fn prune(buckets: &mut BTreeMap<u64, u64>, today: u64) {
    let oldest_kept = today.saturating_sub(KEPT_DAYS - 1);
    buckets.retain(|day, _| *day >= oldest_kept);
}

/// Seconds played on each of the `CHART_DAYS` days ending with `today`, oldest first.
pub fn last_days(buckets: &BTreeMap<u64, u64>, today: u64) -> [u64; CHART_DAYS] {
    let mut days = [0; CHART_DAYS];
    for (index, slot) in days.iter_mut().enumerate() {
        let back = (CHART_DAYS - 1 - index) as u64;
        if let Some(day) = today.checked_sub(back) {
            *slot = buckets.get(&day).copied().unwrap_or(0);
        }
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_across_midnight_is_split() {
        let mut buckets = BTreeMap::new();
        let late = 10 * SECONDS_PER_DAY - 600;
        add(&mut buckets, late, 1800);
        assert_eq!(buckets.get(&9), Some(&600));
        assert_eq!(buckets.get(&10), Some(&1200));
    }

    #[test]
    fn sessions_on_one_day_accumulate() {
        let mut buckets = BTreeMap::new();
        add(&mut buckets, 5 * SECONDS_PER_DAY, 60);
        add(&mut buckets, 5 * SECONDS_PER_DAY + 3600, 120);
        assert_eq!(buckets.get(&5), Some(&180));
        add(&mut buckets, 5 * SECONDS_PER_DAY, 0);
        assert_eq!(buckets.len(), 1);
    }

    #[test]
    fn old_days_are_pruned() {
        let mut buckets = BTreeMap::from([(1, 10), (1000 - KEPT_DAYS, 20), (1000 - KEPT_DAYS + 1, 30), (1000, 40)]);
        prune(&mut buckets, 1000);
        assert_eq!(buckets.keys().copied().collect::<Vec<_>>(), vec![1000 - KEPT_DAYS + 1, 1000]);
    }

    #[test]
    fn chart_days_end_today_and_keep_empty_days_empty() {
        let buckets = BTreeMap::from([(94, 5), (97, 7), (100, 9), (101, 11)]);
        assert_eq!(last_days(&buckets, 100), [5, 0, 0, 7, 0, 0, 9]);
        assert_eq!(last_days(&buckets, 2), [0; CHART_DAYS]);
    }
}
