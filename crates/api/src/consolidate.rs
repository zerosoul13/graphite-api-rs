//! Consolidation pipeline and `maxDataPoints` rendering contract.
//!
//! Graphite keeps a per-series consolidation function (`average` by default;
//! `consolidateBy`/`cumulative` change it) and applies it at the JSON render
//! stage after all target functions have evaluated. That ordering matters:
//! functions such as `derivative`, `movingAverage`, `summarize`, and
//! `keepLastValue` run on the unconsolidated grid, and only then are points
//! grouped for `maxDataPoints` (graphite-web 1.1.10 `renderViewJson`).
//!
//! This module models the pure consolidation step and the `maxDataPoints`
//! bucketing so the HTTP layer and tests share one implementation.

use crate::series::Series;

/// Per-series consolidation function supported by graphite-web 1.1.10.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConsolidationFunc {
    #[default]
    Average,
    AvgZero,
    Sum,
    Min,
    Max,
    First,
    Last,
}

impl ConsolidationFunc {
    /// Parse a Graphite consolidation function name. `avg` is an alias for
    /// `average`, matching graphite-web's `__consolidation_function_aliases`.
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "average" | "avg" => Some(Self::Average),
            "avg_zero" => Some(Self::AvgZero),
            "sum" => Some(Self::Sum),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            "first" => Some(Self::First),
            "last" => Some(Self::Last),
            _ => None,
        }
    }

    /// Consolidate one bucket of values.
    ///
    /// `bucket` is the raw chunk (including `None` gaps). `avg_zero` treats
    /// gaps as zero and divides by the full bucket length; the other functions
    /// ignore gaps. A bucket with no present value consolidates to `None`,
    /// matching graphite-web's default `xFilesFactor` of 0.
    pub fn apply(self, bucket: &[Option<f64>]) -> Option<f64> {
        let usable: Vec<f64> = bucket.iter().filter_map(|value| *value).collect();
        if usable.is_empty() {
            return None;
        }
        let value = match self {
            Self::Average => usable.iter().sum::<f64>() / usable.len() as f64,
            Self::AvgZero => usable.iter().sum::<f64>() / bucket.len() as f64,
            Self::Sum => usable.iter().sum(),
            Self::Min => usable.iter().copied().fold(f64::INFINITY, f64::min),
            Self::Max => usable.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            Self::First => usable[0],
            Self::Last => usable[usable.len() - 1],
        };
        value.is_finite().then_some(value)
    }
}

/// Consolidate `values` in chunks of `values_per_point`, matching
/// graphite-web's `TimeSeries.__consolidatingGenerator`.
pub fn consolidate_chunks(
    values: &[Option<f64>],
    values_per_point: usize,
    func: ConsolidationFunc,
) -> Vec<Option<f64>> {
    if values_per_point == 0 {
        return Vec::new();
    }
    values
        .chunks(values_per_point)
        .map(|chunk| func.apply(chunk))
        .collect()
}

/// Render-stage `maxDataPoints` consolidation for JSON output.
///
/// Returns one `(value, timestamp)` list per series. The algorithm ports
/// graphite-web 1.1.10 `renderViewJson` / `TimeSeries.datapoints`:
///
/// - `maxDataPoints == 1` consolidates each series as a single bucket of
///   `len(values)` points at the series start.
/// - Otherwise the global time range across all rendered series determines
///   `numberOfDataPoints = (max_end - min_start) / series.step`. When
///   `maxDataPoints` is smaller, `valuesPerPoint = ceil(numberOfDataPoints /
///   maxDataPoints)`; the series start is nudged so buckets align, the first
///   `valuesPerPoint - 1` values are dropped, and values are grouped in
///   chunks of `valuesPerPoint` labeled at the series' new start plus
///   multiples of `valuesPerPoint * step`.
/// - When no consolidation is needed, datapoints are `(value, start + i*step)`
///   for each stored value.
///
/// `series.end` is exclusive (the timestamp one step past the last value),
/// matching the Rust `Series` model and graphite-web's fetched series.
pub fn json_datapoints(
    series_list: &[Series],
    max_data_points: u64,
) -> Vec<Vec<(Option<f64>, i64)>> {
    if series_list.is_empty() || max_data_points == 0 {
        return Vec::new();
    }
    let start_time = series_list.iter().map(|series| series.start).min();
    let end_time = series_list.iter().map(|series| series.end).max();
    let (Some(start_time), Some(end_time)) = (start_time, end_time) else {
        return Vec::new();
    };
    let time_range = (end_time - start_time).max(0);

    series_list
        .iter()
        .map(|series| {
            if series.step == 0 {
                return Vec::new();
            }
            if max_data_points == 1 {
                let vpp = series.values.len();
                if vpp == 0 {
                    return Vec::new();
                }
                let values = consolidate_chunks(&series.values, vpp, series.consolidation);
                let step = series.step as i64 * vpp as i64;
                let datapoints = zip_timestamps(&values, series.start, series.end, step);
                return datapoints;
            }
            let step = series.step as i64;
            let number_of_data_points = time_range as f64 / step as f64;
            if (max_data_points as f64) < number_of_data_points {
                let vpp = (number_of_data_points / max_data_points as f64).ceil() as i64;
                let vpp = vpp.max(1);
                let seconds_per_point = vpp.saturating_mul(step);
                if seconds_per_point <= 0 {
                    return Vec::new();
                }
                let nudge = seconds_per_point + series.start.rem_euclid(step)
                    - series.start.rem_euclid(seconds_per_point);
                let new_start = series.start + nudge;
                let values_to_lose = nudge.div_euclid(step);
                let remove = (values_to_lose - 1).max(0) as usize;
                if remove >= series.values.len() {
                    return Vec::new();
                }
                let trimmed = &series.values[remove..];
                let values = consolidate_chunks(trimmed, vpp as usize, series.consolidation);
                zip_timestamps(&values, new_start, series.end, seconds_per_point)
            } else {
                zip_timestamps(&series.values, series.start, series.end, step)
            }
        })
        .collect()
}

/// Zip values with `range(start, end + 1, step)` (the graphite-web
/// `TimeSeries.datapoints` timestamp sequence), stopping at the shorter side.
/// `end` is exclusive in the Rust series model; graphite-web's inclusive end
/// arithmetic is equivalent to the `<= end` bound here.
fn zip_timestamps(
    values: &[Option<f64>],
    start: i64,
    end: i64,
    step: i64,
) -> Vec<(Option<f64>, i64)> {
    if step <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut timestamp = start;
    for value in values {
        if timestamp > end {
            break;
        }
        out.push((*value, timestamp));
        timestamp += step;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn series(start: i64, step: u64, values: Vec<Option<f64>>, func: ConsolidationFunc) -> Series {
        let end = start + values.len() as i64 * step as i64;
        Series::new(
            "m".into(),
            "m".into(),
            start,
            end,
            step,
            values,
            BTreeMap::new(),
        )
        .with_consolidation(func)
    }

    #[test]
    fn consolidates_each_supported_function() {
        let values = vec![Some(1.0), Some(2.0), None, Some(4.0)];
        assert_eq!(
            consolidate_chunks(&values, 2, ConsolidationFunc::Average),
            vec![Some(1.5), Some(4.0)]
        );
        assert_eq!(
            consolidate_chunks(&values, 2, ConsolidationFunc::Sum),
            vec![Some(3.0), Some(4.0)]
        );
        assert_eq!(
            consolidate_chunks(&values, 2, ConsolidationFunc::Max),
            vec![Some(2.0), Some(4.0)]
        );
        assert_eq!(
            consolidate_chunks(&values, 2, ConsolidationFunc::Min),
            vec![Some(1.0), Some(4.0)]
        );
        assert_eq!(
            consolidate_chunks(&values, 2, ConsolidationFunc::First),
            vec![Some(1.0), Some(4.0)]
        );
        assert_eq!(
            consolidate_chunks(&values, 2, ConsolidationFunc::Last),
            vec![Some(2.0), Some(4.0)]
        );
        // avg_zero treats the gap as zero and divides by the bucket length.
        assert_eq!(
            consolidate_chunks(&values, 2, ConsolidationFunc::AvgZero),
            vec![Some(1.5), Some(2.0)]
        );
        assert_eq!(
            consolidate_chunks(&[None, None], 2, ConsolidationFunc::Average),
            vec![None]
        );
    }

    #[test]
    fn matches_graphite_web_max_data_points_alignment() {
        // 6 points at 60s steps, global range 360s -> numberOfDataPoints=6.
        let s = series(
            1_700_000_040,
            60,
            vec![
                Some(1.0),
                Some(2.0),
                Some(3.0),
                Some(4.0),
                Some(5.0),
                Some(6.0),
            ],
            ConsolidationFunc::Average,
        );
        let start = s.start;
        let out = json_datapoints(&[s], 3);
        assert_eq!(
            out[0],
            vec![
                (Some(2.5), start + 120),
                (Some(4.5), start + 240),
                (Some(6.0), start + 360)
            ]
        );
        // maxDataPoints=1 consolidates the whole series to one point at start.
        let single = json_datapoints(
            &[series(
                start,
                60,
                vec![Some(1.0), Some(2.0), Some(3.0)],
                ConsolidationFunc::Average,
            )],
            1,
        );
        assert_eq!(single[0], vec![(Some(2.0), start)]);
    }

    #[test]
    fn consolidation_function_and_global_range_apply() {
        let start = 1_700_000_040;
        let a = series(
            start,
            60,
            vec![Some(1.0), Some(2.0), Some(3.0), Some(4.0)],
            ConsolidationFunc::Sum,
        );
        // Second series starts one step later and ends one step earlier; the
        // global range still covers 4 intervals.
        let b = series(
            start + 60,
            60,
            vec![Some(10.0), Some(20.0), Some(30.0)],
            ConsolidationFunc::Max,
        );
        let out = json_datapoints(&[a, b], 2);
        assert_eq!(
            out[0],
            vec![(Some(5.0), start + 120), (Some(4.0), start + 240)]
        );
        assert_eq!(
            out[1],
            vec![(Some(20.0), start + 120), (Some(30.0), start + 240)]
        );
    }
}
