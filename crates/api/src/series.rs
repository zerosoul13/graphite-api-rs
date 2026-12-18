//! Series model, time-window resolution, grid consolidation, metric discovery,
//! and Graphite tag canonicalization.
//!
//! Grid semantics follow Graphite-web / Whisper (`(from, until]`): the lower
//! bound is exclusive and the upper bound is inclusive. An existing series is
//! emitted on the full aligned grid: it starts at the first step-aligned slot
//! strictly after `from`, continues through `until`, and emits `null` for
//! missing steps (including leading steps before the first stored sample).

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum number of grid points a single render may produce.
pub const MAX_DATA_POINTS: usize = 100_000;

/// Metadata row for one stored metric.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricMeta {
    pub name: String,
    pub min_ts: i64,
    pub max_ts: i64,
}

/// A rendered time series on a regular grid.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub name: String,
    pub path_expr: String,
    /// Timestamp of the first point (inclusive).
    pub start: i64,
    /// Timestamp one step past the last point (exclusive).
    pub end: i64,
    pub step: u64,
    pub values: Vec<Option<f64>>,
    pub tags: BTreeMap<String, String>,
}

impl Series {
    pub fn new(
        name: String,
        path_expr: String,
        start: i64,
        end: i64,
        step: u64,
        values: Vec<Option<f64>>,
        tags: BTreeMap<String, String>,
    ) -> Self {
        Self {
            name,
            path_expr,
            start,
            end,
            step,
            values,
            tags,
        }
    }

    pub fn point_count(&self) -> usize {
        self.values.len()
    }

    /// Value at an absolute grid timestamp, if it lies in this series.
    pub fn value_at(&self, timestamp: i64) -> Option<f64> {
        if timestamp < self.start || timestamp >= self.end {
            return None;
        }
        let delta = (timestamp - self.start) as u64;
        if !delta.is_multiple_of(self.step) {
            return None;
        }
        self.values
            .get((delta / self.step) as usize)
            .copied()
            .flatten()
    }
}

/// A node returned by `/metrics/find`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FindNode {
    pub path: String,
    pub is_leaf: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub intervals: Vec<[i64; 2]>,
}

/// A metric name split into its canonical tag-aware form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedMetric {
    /// Canonical name: `base;k1=v1;k2=v2` with keys sorted, or just `base`.
    pub canonical: String,
    /// Base name before the first `;`.
    pub base: String,
    /// Tag key/value pairs (excluding the implicit `name` tag).
    pub tags: BTreeMap<String, String>,
}

impl NormalizedMetric {
    /// Graphite JSON `tags` object: the implicit `name` tag plus sorted tags.
    pub fn output_tags(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        out.insert("name".to_string(), self.base.clone());
        for (key, value) in &self.tags {
            out.insert(key.clone(), value.clone());
        }
        out
    }
}

/// Parse and canonicalize a stored metric name.
///
/// Returns `None` when a tagged segment is malformed (does not contain
/// `key=value`), matching Graphite's rule that such an input record does not
/// create a series. Repeated tag keys are last-write-wins.
pub fn normalize_metric_name(raw: &str) -> Option<NormalizedMetric> {
    let mut parts = raw.split(';');
    let base = parts.next().unwrap_or("");
    if base.is_empty() {
        return None;
    }
    let mut tags = BTreeMap::new();
    for segment in parts {
        let (key, value) = segment.split_once('=')?;
        if key.is_empty() || value.is_empty() || key == "name" {
            return None;
        }
        tags.insert(key.to_string(), value.to_string());
    }
    let canonical = if tags.is_empty() {
        base.to_string()
    } else {
        let mut name = base.to_string();
        for (key, value) in &tags {
            name.push(';');
            name.push_str(key);
            name.push('=');
            name.push_str(value);
        }
        name
    };
    Some(NormalizedMetric {
        canonical,
        base: base.to_string(),
        tags,
    })
}

/// One canonical metric in the catalog, with the raw stored names that map to it.
#[derive(Clone, Debug)]
pub struct CatalogEntry {
    pub canonical: String,
    pub normalized: NormalizedMetric,
    pub raw_names: Vec<String>,
    pub min_ts: i64,
    pub max_ts: i64,
}

/// Canonical view over raw `MetricMeta` rows.
#[derive(Clone, Debug, Default)]
pub struct MetricCatalog {
    pub entries: BTreeMap<String, CatalogEntry>,
}

impl MetricCatalog {
    pub fn from_metadata(metadata: &[MetricMeta]) -> Self {
        let mut entries: BTreeMap<String, CatalogEntry> = BTreeMap::new();
        for meta in metadata {
            let Some(normalized) = normalize_metric_name(&meta.name) else {
                continue;
            };
            match entries.get_mut(&normalized.canonical) {
                Some(entry) => {
                    if !entry.raw_names.contains(&meta.name) {
                        entry.raw_names.push(meta.name.clone());
                    }
                    entry.min_ts = entry.min_ts.min(meta.min_ts);
                    entry.max_ts = entry.max_ts.max(meta.max_ts);
                }
                None => {
                    entries.insert(
                        normalized.canonical.clone(),
                        CatalogEntry {
                            canonical: normalized.canonical.clone(),
                            normalized,
                            raw_names: vec![meta.name.clone()],
                            min_ts: meta.min_ts,
                            max_ts: meta.max_ts,
                        },
                    );
                }
            }
        }
        Self { entries }
    }

    /// Canonical metadata rows for discovery endpoints.
    pub fn canonical_meta(&self) -> Vec<MetricMeta> {
        self.entries
            .values()
            .map(|entry| MetricMeta {
                name: entry.canonical.clone(),
                min_ts: entry.min_ts,
                max_ts: entry.max_ts,
            })
            .collect()
    }

    /// Entries whose canonical name matches `pattern` (exact or wildcard).
    pub fn matching(&self, pattern: &str) -> Vec<&CatalogEntry> {
        let wildcard = has_wildcard(pattern);
        self.entries
            .values()
            .filter(|entry| {
                if wildcard {
                    glob_match(pattern, &entry.canonical)
                } else {
                    entry.canonical == pattern
                }
            })
            .collect()
    }

    /// Entries matching all `key=value` tag predicates (equality only).
    pub fn matching_tags(&self, predicates: &[(String, String)]) -> Vec<&CatalogEntry> {
        self.entries
            .values()
            .filter(|entry| {
                predicates.iter().all(|(key, value)| {
                    if key == "name" {
                        entry.normalized.base == *value
                    } else {
                        entry.normalized.tags.get(key) == Some(value)
                    }
                })
            })
            .collect()
    }
}

/// Current Unix time in seconds.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Resolve a Graphite time expression against `now`.
///
/// Supports Unix epoch seconds, `now`, `now-1h`, `-1h`, `-3600`, `+30s`, and
/// units `s/m/h/d/w/mo/y` (with common long names).
pub fn resolve_time(expr: &str, now: i64) -> Result<i64, String> {
    let raw = expr.trim();
    let lowered = raw.to_ascii_lowercase();
    if lowered.is_empty() || lowered == "now" {
        return Ok(now);
    }
    if let Some(rest) = lowered.strip_prefix("now") {
        let rest = rest.trim();
        if rest.is_empty() {
            return Ok(now);
        }
        return apply_relative(now, rest);
    }
    if lowered.chars().all(|c| c.is_ascii_digit()) {
        return lowered
            .parse::<i64>()
            .map_err(|_| format!("invalid timestamp: {expr}"));
    }
    if lowered.starts_with('-') || lowered.starts_with('+') {
        return apply_relative(now, &lowered);
    }
    Err(format!("unsupported time expression: {expr}"))
}

fn apply_relative(now: i64, expr: &str) -> Result<i64, String> {
    let (sign, rest) = match expr.chars().next() {
        Some('-') => (-1_i64, &expr[1..]),
        Some('+') => (1_i64, &expr[1..]),
        _ => return Err(format!("expected a signed time offset: {expr}")),
    };
    let seconds = parse_duration(rest).ok_or_else(|| format!("invalid time offset: {expr}"))?;
    Ok(now + sign * seconds)
}

/// Parse a Graphite duration such as `60`, `60s`, `2min`, `1h`, `7d`.
pub fn parse_duration(expr: &str) -> Option<i64> {
    let value = expr.trim().to_ascii_lowercase();
    if value.is_empty() {
        return None;
    }
    let split = value
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit() && *c != '.')
        .map(|(i, _)| i)
        .unwrap_or(value.len());
    if split == 0 {
        return None;
    }
    let number = value[..split].parse::<f64>().ok()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    let unit = &value[split..];
    let multiplier = match unit {
        "" | "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86400.0,
        "w" | "wk" | "wks" | "week" | "weeks" => 7.0 * 86400.0,
        "mon" | "month" | "months" => 30.0 * 86400.0,
        "y" | "yr" | "yrs" | "year" | "years" => 365.0 * 86400.0,
        _ => return None,
    };
    Some((number * multiplier).round() as i64)
}

/// An aligned render window.
///
/// `from` is the exclusive aligned lower bound; `until` is the inclusive
/// aligned upper bound. Grid timestamps are `k * step` for `step`-aligned
/// timestamps in `(from, until]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from: i64,
    pub until: i64,
    pub step: u64,
}

impl Window {
    /// Number of grid slots in `(from, until]`.
    pub fn slot_count(&self) -> usize {
        if self.until <= self.from || self.step == 0 {
            return 0;
        }
        ((self.until - self.from) as u64 / self.step) as usize
    }
}

/// Align a `from`/`until` pair to the query grid and apply bounds.
pub fn align_window(
    from: i64,
    until: i64,
    default_step_seconds: u64,
    max_data_points: Option<u64>,
    max_range_seconds: i64,
) -> Result<Window, String> {
    let start = from.min(until);
    let mut end = from.max(until);
    let default_step = default_step_seconds.max(1);
    if end <= start {
        end = start + default_step as i64;
    }
    if end - start > max_range_seconds {
        return Err(format!(
            "requested range {}s exceeds MAX_RANGE_SECONDS {}s",
            end - start,
            max_range_seconds
        ));
    }
    let mut step = default_step;
    if let Some(max_points) = max_data_points.filter(|value| *value > 0) {
        let needed = ((end - start) as u64).div_ceil(max_points);
        let aligned = needed.div_ceil(step) * step;
        step = step.max(aligned);
    }
    let step_i = step as i64;
    let aligned_from = start.div_euclid(step_i) * step_i;
    let mut aligned_until = end.div_euclid(step_i) * step_i;
    if aligned_until <= aligned_from {
        aligned_until = aligned_from + step_i;
    }
    let slots = ((aligned_until - aligned_from) as u64 / step) as usize;
    if slots > MAX_DATA_POINTS {
        return Err("requested range produces too many data points".into());
    }
    Ok(Window {
        from: aligned_from,
        until: aligned_until,
        step,
    })
}

/// Smallest `step`-aligned timestamp greater than or equal to `ts`.
pub fn align_up(ts: i64, step: u64) -> i64 {
    let step_i = step as i64;
    let floored = ts.div_euclid(step_i) * step_i;
    if floored < ts {
        floored + step_i
    } else {
        floored
    }
}

/// Result of projecting stored points onto a query grid.
#[derive(Clone, Debug, PartialEq)]
pub struct GridValues {
    pub start: i64,
    pub end: i64,
    pub step: u64,
    pub values: Vec<Option<f64>>,
}

/// Build the rendered grid for a set of raw points.
///
/// Points are restricted to `(from, until]` where `from` is exclusive and
/// `until` is inclusive (both aligned to `step`). The grid spans the full
/// aligned window: it starts at `from + step` (the first step-aligned slot
/// strictly after `from`) and continues through `until`; missing buckets,
/// including leading ones before the first stored sample, become `None`.
/// An empty `points` slice therefore yields an all-`null` grid for an existing
/// series rather than no grid. Returns `None` only for an empty/invalid window
/// or when the grid exceeds [`MAX_DATA_POINTS`].
pub fn grid_from_points(
    points: &[(i64, f64)],
    from: i64,
    until: i64,
    step: u64,
) -> Option<GridValues> {
    if until <= from || step == 0 {
        return None;
    }
    let start = from.checked_add(step as i64)?;
    if start > until {
        return None;
    }
    let slot_count = ((until - start) as u64 / step) as usize + 1;
    if slot_count > MAX_DATA_POINTS {
        return None;
    }
    let mut buckets: BTreeMap<i64, (f64, u32)> = BTreeMap::new();
    for (timestamp, value) in points {
        if *timestamp <= from || *timestamp > until {
            continue;
        }
        let bucket = align_up(*timestamp, step);
        if bucket < start || bucket > until {
            continue;
        }
        let entry = buckets.entry(bucket).or_insert((0.0, 0));
        entry.0 += *value;
        entry.1 += 1;
    }
    let mut values = vec![None; slot_count];
    for (bucket, (sum, count)) in buckets {
        let index = ((bucket - start) as u64 / step) as usize;
        if index < values.len() && count > 0 {
            values[index] = Some(sum / count as f64);
        }
    }
    Some(GridValues {
        start,
        end: start + slot_count as i64 * step as i64,
        step,
        values,
    })
}

/// Consolidate `(timestamp, value)` points onto a fixed grid.
///
/// Kept for callers that already know the grid extent (for example tests and
/// resampling in function evaluation). Values in the same bucket average.
pub fn consolidate_into_grid(
    points: &[(i64, f64)],
    start: i64,
    end: i64,
    step: u64,
) -> Vec<Option<f64>> {
    if end <= start || step == 0 {
        return Vec::new();
    }
    let count = ((end - start) as u64 / step) as usize;
    let mut sums = vec![0.0_f64; count];
    let mut counts = vec![0_u32; count];
    for (timestamp, value) in points {
        if *timestamp < start || *timestamp >= end {
            continue;
        }
        let index = ((*timestamp - start) as u64 / step) as usize;
        if index < count {
            sums[index] += *value;
            counts[index] += 1;
        }
    }
    sums.into_iter()
        .zip(counts)
        .map(|(sum, count)| {
            if count > 0 {
                Some(sum / count as f64)
            } else {
                None
            }
        })
        .collect()
}

pub fn has_wildcard(pattern: &str) -> bool {
    pattern.chars().any(|c| matches!(c, '*' | '?' | '[' | '{'))
}

/// Match a dotted Graphite pattern. `*` matches within one dot segment, `**`
/// matches zero or more segments, and `{a,b}` expands alternatives.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern.split('.').collect();
    let text_segments: Vec<&str> = text.split('.').collect();
    match_segments(&pattern_segments, &text_segments)
}

fn match_segments(pattern: &[&str], text: &[&str]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    if pattern[0] == "**" {
        return match_segments(&pattern[1..], text)
            || (!text.is_empty() && match_segments(pattern, &text[1..]));
    }
    if text.is_empty() {
        return false;
    }
    segment_matches(pattern[0], text[0]) && match_segments(&pattern[1..], &text[1..])
}

fn segment_matches(pattern: &str, text: &str) -> bool {
    for expanded in expand_braces(pattern) {
        let p: Vec<char> = expanded.chars().collect();
        let t: Vec<char> = text.chars().collect();
        if glob_chars(&p, &t) {
            return true;
        }
    }
    false
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_string()];
    };
    let Some(relative_close) = pattern[open + 1..].find('}') else {
        return vec![pattern.to_string()];
    };
    let close = open + 1 + relative_close;
    let prefix = &pattern[..open];
    let body = &pattern[open + 1..close];
    let suffix = &pattern[close + 1..];
    let mut alternatives = Vec::new();
    let mut last = 0;
    let mut depth = 0usize;
    for (index, character) in body.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                alternatives.push(&body[last..index]);
                last = index + 1;
            }
            _ => {}
        }
    }
    alternatives.push(&body[last..]);
    if alternatives.len() == 1 {
        return vec![pattern.to_string()];
    }
    let mut expanded = Vec::new();
    for alternative in alternatives {
        let combined = format!("{prefix}{alternative}{suffix}");
        expanded.extend(expand_braces(&combined));
    }
    expanded
}

fn glob_chars(pattern: &[char], text: &[char]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    match pattern[0] {
        '*' => {
            glob_chars(&pattern[1..], text) || (!text.is_empty() && glob_chars(pattern, &text[1..]))
        }
        '?' => !text.is_empty() && glob_chars(&pattern[1..], &text[1..]),
        '[' => {
            let Some(end) = pattern[1..].iter().position(|c| *c == ']').map(|i| i + 1) else {
                return !text.is_empty() && text[0] == '[' && glob_chars(&pattern[1..], &text[1..]);
            };
            if text.is_empty() {
                return false;
            }
            let class = &pattern[1..end];
            let (negated, class) = match class.first() {
                Some('!') | Some('^') => (true, &class[1..]),
                _ => (false, class),
            };
            let mut matched = false;
            let mut index = 0;
            while index < class.len() {
                if index + 2 < class.len() && class[index + 1] == '-' {
                    if class[index] <= text[0] && text[0] <= class[index + 2] {
                        matched = true;
                    }
                    index += 3;
                } else {
                    if class[index] == text[0] {
                        matched = true;
                    }
                    index += 1;
                }
            }
            if matched != negated {
                glob_chars(&pattern[end + 1..], &text[1..])
            } else {
                false
            }
        }
        character => {
            !text.is_empty() && text[0] == character && glob_chars(&pattern[1..], &text[1..])
        }
    }
}

/// Build discovery nodes for `/metrics/find`.
///
/// The metadata passed here should already be canonical (see
/// [`MetricCatalog::canonical_meta`]) so malformed tagged records are hidden.
pub fn find_nodes(metrics: &[MetricMeta], query: &str) -> Vec<FindNode> {
    let query = query.trim();
    let mut nodes: BTreeMap<String, FindNode> = BTreeMap::new();
    if query.is_empty() {
        return Vec::new();
    }
    let wildcard = has_wildcard(query);
    let pattern_segments: Vec<&str> = query.split('.').collect();
    for metric in metrics {
        let segments: Vec<&str> = metric.name.split('.').collect();
        let intervals = if metric.max_ts >= metric.min_ts {
            vec![[metric.min_ts, metric.max_ts + 60]]
        } else {
            Vec::new()
        };
        if !wildcard {
            if metric.name == query {
                add_leaf(&mut nodes, metric.name.clone(), intervals.clone());
            }
            continue;
        }

        if pattern_segments.last().copied() == Some("**") {
            let prefix_len = pattern_segments.len() - 1;
            if prefix_len < segments.len()
                && match_segments(&pattern_segments[..prefix_len], &segments[..prefix_len])
            {
                for depth in (prefix_len + 1)..segments.len() {
                    add_branch(&mut nodes, segments[..depth].join("."));
                }
                add_leaf(&mut nodes, metric.name.clone(), intervals.clone());
            }
            continue;
        }

        if pattern_segments.len() == segments.len() && glob_match(query, &metric.name) {
            add_leaf(&mut nodes, metric.name.clone(), intervals.clone());
        } else if pattern_segments.len() < segments.len()
            && match_segments(&pattern_segments, &segments[..pattern_segments.len()])
        {
            add_branch(&mut nodes, segments[..pattern_segments.len()].join("."));
        }
    }

    let mut result: Vec<FindNode> = nodes.into_values().collect();
    result.sort_by(|a, b| a.path.cmp(&b.path));
    result
}

fn add_leaf(nodes: &mut BTreeMap<String, FindNode>, path: String, intervals: Vec<[i64; 2]>) {
    let node = FindNode {
        path: path.clone(),
        is_leaf: true,
        intervals,
    };
    nodes.insert(path, node);
}

fn add_branch(nodes: &mut BTreeMap<String, FindNode>, path: String) {
    if path.is_empty() {
        return;
    }
    nodes.entry(path.clone()).or_insert(FindNode {
        path,
        is_leaf: false,
        intervals: Vec::new(),
    });
}

/// Unique `path_expr` values in first-seen order (used for function names).
pub fn unique_path_expressions(series: &[&Series]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in series {
        if seen.insert(item.path_expr.clone()) {
            out.push(item.path_expr.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_epoch_and_relative_times() {
        let now = 1_700_000_000;
        assert_eq!(resolve_time("1700000000", now).unwrap(), now);
        assert_eq!(resolve_time("now-1h", now).unwrap(), now - 3600);
        assert_eq!(resolve_time("-30min", now).unwrap(), now - 1800);
        assert_eq!(resolve_time("-3600", now).unwrap(), now - 3600);
        assert_eq!(resolve_time("now", now).unwrap(), now);
        assert!(resolve_time("yesterday", now).is_err());
    }

    #[test]
    fn aligns_windows_with_exclusive_from_and_inclusive_until() {
        // Graphite-web contract example: samples at -240..0, query from=-240
        // until=0 yields grid -180,-120,-60,0.
        let window = align_window(-240, 0, 60, None, 86_400).unwrap();
        assert_eq!(window.from, -240);
        assert_eq!(window.until, 0);
        assert_eq!(window.step, 60);
        assert_eq!(window.slot_count(), 4);

        let (start, end, step) = (window.from, window.until, window.step);
        let points: Vec<(i64, f64)> = vec![(-240, 11.0), (-180, 12.0), (-120, 13.0), (-60, 14.0)];
        let grid = grid_from_points(&points, start, end, step).unwrap();
        assert_eq!(grid.start, -180);
        assert_eq!(grid.end, 60);
        assert_eq!(grid.values, vec![Some(12.0), Some(13.0), Some(14.0), None]);
        // A sample exactly at `from` is excluded; the aligned grid starts on
        // the first slot strictly after `from`.
        assert_eq!(grid.values[0], Some(12.0));
    }

    #[test]
    fn consolidates_onto_epoch_steps_and_respects_max_data_points() {
        let window = align_window(101, 701, 60, Some(5), 86_400).unwrap();
        assert_eq!(window.from, 0);
        assert_eq!(window.until, 600);
        assert_eq!(window.step, 120);
        assert_eq!(window.slot_count(), 5);

        let grid = grid_from_points(
            &[(60, 1.0), (180, 2.0)],
            window.from,
            window.until,
            window.step,
        )
        .unwrap();
        // 60 aligns up to 120 (the first grid point), 180 aligns up to 240;
        // the full 120..600 window is emitted with trailing nulls.
        assert_eq!(grid.start, 120);
        assert_eq!(grid.values, vec![Some(1.0), Some(2.0), None, None, None]);
    }

    #[test]
    fn empty_window_emits_aligned_null_grid() {
        // An existing series over an empty-data window keeps the full aligned
        // grid with null values, matching both pinned oracles.
        let grid = grid_from_points(&[], -300, 0, 60).unwrap();
        assert_eq!(grid.start, -240);
        assert_eq!(grid.end, 60);
        assert_eq!(grid.values, vec![None; 5]);
        let outside = grid_from_points(&[(-420, 1.0)], -300, 0, 60).unwrap();
        assert_eq!(outside.start, -240);
        assert_eq!(outside.values, vec![None; 5]);
        // A zero-length or reversed aligned window has no grid.
        assert!(grid_from_points(&[], 0, 0, 60).is_none());
        assert!(grid_from_points(&[], 60, 0, 60).is_none());
        // Unaligned bounds still span the aligned slots from the first slot
        // after `from` through the last slot not after `until`.
        let window = align_window(61, 281, 60, None, 86_400).unwrap();
        let unaligned = grid_from_points(&[], window.from, window.until, window.step).unwrap();
        assert_eq!(unaligned.start, 120);
        assert_eq!(unaligned.values.len(), 3); // 120, 180, 240
        // A single collapsed step (the oracle includes the next aligned slot).
        let window = align_window(250, 290, 60, None, 86_400).unwrap();
        let single = grid_from_points(&[], window.from, window.until, window.step).unwrap();
        assert_eq!(single.start, 300);
        assert_eq!(single.values, vec![None]);
        // A stored non-finite sample still creates the grid slot; render
        // serialization normalizes it to null (matching Graphite-web).
        let grid = grid_from_points(&[(-240, f64::NAN)], -300, 0, 60).unwrap();
        assert_eq!(grid.start, -240);
        assert!(grid.values[0].is_some_and(f64::is_nan));
    }

    #[test]
    fn leading_gap_is_emitted_as_leading_nulls() {
        let grid = grid_from_points(&[(-180, 5.0), (-120, 7.0)], -300, 0, 60).unwrap();
        assert_eq!(grid.start, -240);
        assert_eq!(grid.values, vec![None, Some(5.0), Some(7.0), None, None]);
    }

    #[test]
    fn matches_graphite_segment_wildcards() {
        assert!(glob_match("golden.gauge.*", "golden.gauge.cpu"));
        assert!(!glob_match("golden.*", "golden.gauge.cpu"));
        assert!(glob_match("golden.*.*", "golden.gauge.cpu"));
        assert!(!glob_match("golden.*", "other.gauge.cpu"));
        assert!(glob_match("golden.{counter,gauge}.*", "golden.gauge.cpu"));
        assert!(glob_match("golden.**", "golden.gauge.cpu"));
    }

    #[test]
    fn find_returns_branches_for_parent_queries_and_leaves_for_leaf_queries() {
        let metrics = vec![
            MetricMeta {
                name: "golden.counter.requests".into(),
                min_ts: 100,
                max_ts: 200,
            },
            MetricMeta {
                name: "golden.gauge.cpu".into(),
                min_ts: 100,
                max_ts: 200,
            },
        ];
        let branches = find_nodes(&metrics, "golden.*");
        assert_eq!(branches.len(), 2);
        assert!(branches.iter().all(|node| !node.is_leaf));
        let leaves = find_nodes(&metrics, "golden.gauge.*");
        assert_eq!(leaves.len(), 1);
        assert_eq!(leaves[0].path, "golden.gauge.cpu");
        assert!(leaves[0].is_leaf);
        assert_eq!(leaves[0].intervals, vec![[100, 260]]);
    }

    #[test]
    fn canonicalizes_tagged_metric_names() {
        let normalized = normalize_metric_name("gold.tagged.cpu;region=us;host=web2;host=web1")
            .expect("valid tagged name");
        assert_eq!(normalized.canonical, "gold.tagged.cpu;host=web1;region=us");
        assert_eq!(normalized.base, "gold.tagged.cpu");
        assert_eq!(
            normalized.tags.get("host").map(String::as_str),
            Some("web1")
        );
        assert_eq!(
            normalized.tags.get("region").map(String::as_str),
            Some("us")
        );
        let tags = normalized.output_tags();
        assert_eq!(
            tags.get("name").map(String::as_str),
            Some("gold.tagged.cpu")
        );
        assert_eq!(tags.get("host").map(String::as_str), Some("web1"));

        assert!(normalize_metric_name("gold.tagged.invalid;host=web1;broken").is_none());
        assert_eq!(
            normalize_metric_name("plain.metric").unwrap().canonical,
            "plain.metric"
        );
        assert!(normalize_metric_name(";host=web1").is_none());
    }

    #[test]
    fn catalog_merges_raw_names_and_skips_invalid_names() {
        let metadata = vec![
            MetricMeta {
                name: "gold.tagged.cpu;host=web2".into(),
                min_ts: 100,
                max_ts: 200,
            },
            MetricMeta {
                name: "gold.tagged.cpu;host=web1".into(),
                min_ts: 120,
                max_ts: 220,
            },
            MetricMeta {
                name: "gold.tagged.invalid;broken".into(),
                min_ts: 100,
                max_ts: 200,
            },
        ];
        let catalog = MetricCatalog::from_metadata(&metadata);
        assert_eq!(catalog.entries.len(), 2);
        assert!(catalog.entries.contains_key("gold.tagged.cpu;host=web1"));
        assert!(!catalog.entries.contains_key("gold.tagged.invalid;broken"));
        let matched = catalog.matching_tags(&[("name".into(), "gold.tagged.cpu".into())]);
        assert_eq!(matched.len(), 2);
    }

    #[test]
    fn consolidates_points_into_grid_buckets() {
        let values = consolidate_into_grid(
            &[(60, 2.0), (120, 4.0), (180, 6.0), (240, 8.0)],
            60,
            300,
            120,
        );
        assert_eq!(values, vec![Some(3.0), Some(7.0)]);
        let values = consolidate_into_grid(&[(60, 2.0), (180, 4.0)], 60, 300, 120);
        assert_eq!(values, vec![Some(2.0), Some(4.0)]);
    }
}
