//! Per-day playtime, bucketed by UTC day (days since the Unix epoch) like Aurora 2.x, so imported 2.x history and
//! new sessions share one calendar. A session that crosses midnight is split between the days it covers.

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike};

const SECONDS_PER_DAY: u64 = 86_400;

/// Days of history kept; older days are dropped when a session is recorded.
pub const KEPT_DAYS: u64 = 366;

/// Days shown in the 7-day playtime chart, ending today.
pub const CHART_DAYS: usize = 7;

/// Days shown in the 30-day playtime chart, ending today.
pub const CHART_DAYS_30: usize = 30;

/// Months shown in the all-time (past 12 months) playtime chart, ending this month.
pub const CHART_MONTHS: usize = 12;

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
        let played = buckets.entry(day).or_default();
        *played = played.saturating_add(take);
        time += take;
        left -= take;
    }
}

/// Drops days older than `KEPT_DAYS` before `today`.
pub fn prune(buckets: &mut BTreeMap<u64, u64>, today: u64) {
    let oldest_kept = today.saturating_sub(KEPT_DAYS - 1);
    buckets.retain(|day, _| *day >= oldest_kept);
}

/// Seconds played on each of the last `N` UTC days ending with `today`, oldest first.
pub fn last_days<const N: usize>(buckets: &BTreeMap<u64, u64>, today: u64) -> [u64; N] {
    let mut days = [0; N];
    for (index, slot) in days.iter_mut().enumerate() {
        let back = (N - 1 - index) as u64;
        if let Some(day) = today.checked_sub(back) {
            *slot = buckets.get(&day).copied().unwrap_or(0);
        }
    }
    days
}

/// Seconds played in each of the last 12 UTC calendar months ending with `(today_year, today_month)`, oldest first.
pub fn last_12_months(buckets: &BTreeMap<u64, u64>, today_year: i32, today_month: u32) -> [u64; CHART_MONTHS] {
    let mut months = [0u64; CHART_MONTHS];
    let current_abs_month = today_year * 12 + (today_month as i32 - 1);
    for (&day, &secs) in buckets {
        let Some(unix_secs) = day.checked_mul(SECONDS_PER_DAY).and_then(|s| i64::try_from(s).ok()) else {
            continue;
        };
        let Some(dt) = DateTime::from_timestamp(unix_secs, 0) else {
            continue;
        };
        let bucket_abs_month = dt.year() * 12 + (dt.month() as i32 - 1);
        let months_back = current_abs_month - bucket_abs_month;
        if (0..CHART_MONTHS as i32).contains(&months_back) {
            let slot = CHART_MONTHS - 1 - months_back as usize;
            months[slot] = months[slot].saturating_add(secs);
        }
    }
    months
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
        assert_eq!(last_days::<CHART_DAYS>(&buckets, 100), [5, 0, 0, 7, 0, 0, 9]);
        assert_eq!(last_days::<CHART_DAYS>(&buckets, 2), [0; CHART_DAYS]);
        let thirty = last_days::<CHART_DAYS_30>(&buckets, 100);
        assert_eq!(thirty[29], 9);
        assert_eq!(thirty[26], 7);
        assert_eq!(thirty[23], 5);
        assert_eq!(thirty.iter().sum::<u64>(), 21);
    }

    #[test]
    fn monthly_buckets_roll_over_year_boundaries() {
        use chrono::NaiveDate;

        let day = |y: i32, m: u32, d: u32| -> u64 {
            let dt = NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc();
            day_of(dt.timestamp() as u64)
        };
        let buckets = BTreeMap::from([
            (day(2025, 2, 15), 100),  // 12 months before 2026-02 -> out of window
            (day(2025, 3, 1), 200),   // oldest slot (index 0)
            (day(2025, 12, 31), 300), // index 9
            (day(2026, 2, 1), 400),   // current month (index 11)
            (day(2026, 2, 10), 50),   // same month (index 11)
        ]);
        let months = last_12_months(&buckets, 2026, 2);
        assert_eq!(months[0], 200);
        assert_eq!(months[9], 300);
        assert_eq!(months[11], 450);
        assert_eq!(months.iter().sum::<u64>(), 950);
    }
}
