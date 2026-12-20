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
        if !has_wildcard(pattern) {
            return self
                .entries
                .get(pattern)
                .map(|entry| vec![entry])
                .unwrap_or_default();
        }
        let compiled = CompiledGlob::new(pattern);
        self.entries
            .values()
            .filter(|entry| compiled.is_match(&entry.canonical))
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

/// Match a dotted Graphite pattern for render target resolution.
///
/// `*` matches within one dot segment, `**` matches zero or more segments, and
/// `{a,b}` expands alternatives. Segment matching follows Python `fnmatch`
/// (the primitive used by graphite-web/graphite-api discovery).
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

/// Match one dot-free path segment against a pattern segment using Python
/// `fnmatch` semantics plus graphite-api's `{a,b}` brace expansion.
pub fn segment_matches(pattern: &str, text: &str) -> bool {
    for expanded in expand_braces(pattern) {
        if fnmatch_segment(&expanded, text) {
            return true;
        }
    }
    false
}

/// Port of graphite-api's `expand_braces`: recursively expand the rightmost
/// brace group; a brace group without a comma has its outer braces removed.
fn expand_braces(pattern: &str) -> Vec<String> {
    fn find_unescaped_close(text: &str) -> Option<usize> {
        let mut previous = None;
        for (index, character) in text.char_indices() {
            if character == '}' && previous != Some('\\') {
                return Some(index);
            }
            previous = Some(character);
        }
        None
    }

    fn expand(pattern: &str, depth: usize) -> Vec<String> {
        if depth > 32 {
            return vec![pattern.to_string()];
        }
        // `.*(\{.*?[^\\]?\})` greedy prefix selects the rightmost `{` that has
        // a closing `}` after it.
        let mut selected: Option<(usize, usize)> = None;
        for (open, character) in pattern.char_indices() {
            if character != '{' {
                continue;
            }
            if let Some(relative_close) = find_unescaped_close(&pattern[open + 1..]) {
                selected = Some((open, open + 1 + relative_close));
            }
        }
        let Some((open, close)) = selected else {
            return vec![pattern.replace("\\}", "}")];
        };
        let body = &pattern[open + 1..close];
        let prefix = &pattern[..open];
        let suffix = &pattern[close + 1..];
        let mut results = Vec::new();
        if body.contains(',') {
            let trimmed = body.trim_matches(|c| c == '{' || c == '}');
            for alternative in trimmed.split(',') {
                let combined = format!("{prefix}{alternative}{suffix}");
                for expanded in expand(&combined, depth + 1) {
                    if !results.contains(&expanded) {
                        results.push(expanded);
                    }
                }
            }
        } else {
            let combined = format!("{prefix}{body}{suffix}");
            for expanded in expand(&combined, depth + 1) {
                if !results.contains(&expanded) {
                    results.push(expanded);
                }
            }
        }
        results
    }

    expand(pattern, 0)
}

enum FastSegment<'a> {
    Literal(&'a str),
    Stars(Vec<&'a str>),
}

/// Allocation-light compiled matcher for the common `*`/literal glob shape.
/// Complex fnmatch syntax (`?`, `[...]`, `{...}`, `**`, backslash) falls back
/// to [`glob_match`] so semantics stay identical.
enum CompiledGlob<'a> {
    Fast(Vec<FastSegment<'a>>),
    Slow(&'a str),
}

impl<'a> CompiledGlob<'a> {
    fn new(pattern: &'a str) -> Self {
        if pattern
            .chars()
            .any(|c| matches!(c, '?' | '[' | '{' | '}' | '\\'))
        {
            return Self::Slow(pattern);
        }
        let mut segments = Vec::new();
        for segment in pattern.split('.') {
            if segment == "**" {
                return Self::Slow(pattern);
            }
            if segment.contains('*') {
                segments.push(FastSegment::Stars(segment.split('*').collect()));
            } else {
                segments.push(FastSegment::Literal(segment));
            }
        }
        Self::Fast(segments)
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Slow(pattern) => glob_match(pattern, text),
            Self::Fast(segments) => {
                let mut text_segments = text.split('.');
                for segment in segments {
                    let Some(candidate) = text_segments.next() else {
                        return false;
                    };
                    let matched = match segment {
                        FastSegment::Literal(literal) => *literal == candidate,
                        FastSegment::Stars(pieces) => match_stars(pieces, candidate),
                    };
                    if !matched {
                        return false;
                    }
                }
                text_segments.next().is_none()
            }
        }
    }
}

fn match_stars(pieces: &[&str], text: &str) -> bool {
    let Some((first, rest_pieces)) = pieces.split_first() else {
        return true;
    };
    if !text.starts_with(first) {
        return false;
    }
    let mut rest = &text[first.len()..];
    let Some((last, middle)) = rest_pieces.split_last() else {
        return true;
    };
    for piece in middle {
        let Some(position) = rest.find(piece) else {
            return false;
        };
        rest = &rest[position + piece.len()..];
    }
    if last.is_empty() {
        true
    } else {
        rest.len() >= last.len() && rest.ends_with(last)
    }
}

/// Translate a Graphite glob into a ClickHouse/RE2 regex that is a superset of
/// [`glob_match`]: every canonical name matching the glob must match the regex,
/// but the regex may accept additional names (post-filtered by `glob_match` in
/// Rust). Returns `None` when the pattern is too complex to translate safely.
pub fn glob_regex_superset(pattern: &str) -> Option<String> {
    if pattern.len() > 4096 || pattern.matches('{').count() > 8 {
        return None;
    }
    let alternatives = expand_braces(pattern);
    if alternatives.is_empty() || alternatives.len() > 64 {
        return None;
    }
    let mut regexes = Vec::with_capacity(alternatives.len());
    for alternative in &alternatives {
        if alternative.len() > 4096 {
            return None;
        }
        let segments: Vec<&str> = alternative.split('.').collect();
        let body = translate_segments_regex(&segments);
        if body.len() > 8192 {
            return None;
        }
        regexes.push(body);
    }
    if regexes.len() == 1 {
        Some(format!("^{}$", regexes[0]))
    } else {
        Some(format!("^(?:{})$", regexes.join("|")))
    }
}

fn translate_segments_regex(segments: &[&str]) -> String {
    let Some((segment, rest)) = segments.split_first() else {
        return String::new();
    };
    if *segment == "**" {
        if rest.is_empty() {
            return "(?:[^.]+(?:\\.[^.]+)*)?".to_string();
        }
        return format!("(?:[^.]+\\.)*(?:{})", translate_segments_regex(rest));
    }
    let segment_regex = translate_segment_regex(segment);
    let Some((next, after_next)) = rest.split_first() else {
        return segment_regex;
    };
    if *next == "**" {
        if after_next.is_empty() {
            return format!("{segment_regex}(?:\\.[^.]+)*");
        }
        return format!(
            "{segment_regex}\\.(?:[^.]+\\.)*(?:{})",
            translate_segments_regex(after_next)
        );
    }
    format!("{segment_regex}\\.{}", translate_segments_regex(rest))
}

fn translate_segment_regex(segment: &str) -> String {
    let characters: Vec<char> = segment.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < characters.len() {
        match characters[index] {
            '*' => {
                out.push_str("[^.]*");
                while index < characters.len() && characters[index] == '*' {
                    index += 1;
                }
            }
            '?' => {
                out.push_str("[^.]");
                index += 1;
            }
            '[' => {
                let mut scan = index + 1;
                if scan < characters.len() && characters[scan] == '!' {
                    scan += 1;
                }
                if scan < characters.len() && characters[scan] == ']' {
                    scan += 1;
                }
                while scan < characters.len() && characters[scan] != ']' {
                    scan += 1;
                }
                if scan >= characters.len() {
                    out.push_str("\\[");
                    index += 1;
                } else {
                    out.push_str("[^.]");
                    index = scan + 1;
                }
            }
            character => {
                if matches!(
                    character,
                    '\\' | '.'
                        | '+'
                        | '*'
                        | '?'
                        | '('
                        | ')'
                        | '|'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '^'
                        | '$'
                ) {
                    out.push('\\');
                }
                out.push(character);
                index += 1;
            }
        }
    }
    out
}

#[derive(Clone, Debug)]
enum GlobToken {
    Star,
    Any,
    Literal(char),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
        literals: Vec<char>,
        match_any: bool,
        never: bool,
    },
}

fn parse_class(stuff: &[char]) -> GlobToken {
    if stuff.is_empty() {
        return GlobToken::Class {
            negated: false,
            ranges: Vec::new(),
            literals: Vec::new(),
            match_any: false,
            never: true,
        };
    }
    if stuff.len() == 1 && stuff[0] == '!' {
        return GlobToken::Class {
            negated: false,
            ranges: Vec::new(),
            literals: Vec::new(),
            match_any: true,
            never: false,
        };
    }
    let negated = stuff[0] == '!';
    let body = if negated { &stuff[1..] } else { stuff };
    let mut ranges = Vec::new();
    let mut literals = Vec::new();
    let mut index = 0;
    while index < body.len() {
        if index + 2 < body.len() && body[index + 1] == '-' {
            let start = body[index];
            let end = body[index + 2];
            if start <= end {
                ranges.push((start, end));
            }
            index += 3;
        } else {
            literals.push(body[index]);
            index += 1;
        }
    }
    GlobToken::Class {
        negated,
        ranges,
        literals,
        match_any: false,
        never: false,
    }
}

fn parse_fnmatch_tokens(pattern: &str) -> Vec<GlobToken> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '*' => {
                if !matches!(tokens.last(), Some(GlobToken::Star)) {
                    tokens.push(GlobToken::Star);
                }
                index += 1;
            }
            '?' => {
                tokens.push(GlobToken::Any);
                index += 1;
            }
            '[' => {
                let open = index;
                let mut scan = index + 1;
                if scan < chars.len() && chars[scan] == '!' {
                    scan += 1;
                }
                if scan < chars.len() && chars[scan] == ']' {
                    scan += 1;
                }
                while scan < chars.len() && chars[scan] != ']' {
                    scan += 1;
                }
                if scan >= chars.len() {
                    tokens.push(GlobToken::Literal('['));
                    index += 1;
                } else {
                    tokens.push(parse_class(&chars[open + 1..scan]));
                    index = scan + 1;
                }
            }
            character => {
                tokens.push(GlobToken::Literal(character));
                index += 1;
            }
        }
    }
    tokens
}

fn class_matches(
    negated: bool,
    ranges: &[(char, char)],
    literals: &[char],
    match_any: bool,
    never: bool,
    character: char,
) -> bool {
    if never {
        return false;
    }
    if match_any {
        return true;
    }
    let mut matched = literals.contains(&character)
        || ranges
            .iter()
            .any(|(start, end)| *start <= character && character <= *end);
    if negated {
        matched = !matched;
    }
    matched
}

/// Match a single path segment with Python 3 `fnmatch` semantics.
pub fn fnmatch_segment(pattern: &str, text: &str) -> bool {
    let tokens = parse_fnmatch_tokens(pattern);
    let text: Vec<char> = text.chars().collect();
    let n = tokens.len();
    let m = text.len();
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[n][m] = true;
    for token_index in (0..n).rev() {
        match &tokens[token_index] {
            GlobToken::Star => {
                for text_index in (0..=m).rev() {
                    dp[token_index][text_index] = dp[token_index + 1][text_index]
                        || (text_index < m && dp[token_index][text_index + 1]);
                }
            }
            GlobToken::Any => {
                for text_index in 0..m {
                    dp[token_index][text_index] = dp[token_index + 1][text_index + 1];
                }
            }
            GlobToken::Literal(expected) => {
                for text_index in 0..m {
                    if text[text_index] == *expected {
                        dp[token_index][text_index] = dp[token_index + 1][text_index + 1];
                    }
                }
            }
            GlobToken::Class {
                negated,
                ranges,
                literals,
                match_any,
                never,
            } => {
                for text_index in 0..m {
                    if class_matches(
                        *negated,
                        ranges,
                        literals,
                        *match_any,
                        *never,
                        text[text_index],
                    ) {
                        dp[token_index][text_index] = dp[token_index + 1][text_index + 1];
                    }
                }
            }
        }
    }
    dp[0][0]
}

#[derive(Default)]
struct CatalogTree {
    path: String,
    has_leaf: bool,
    intervals: Vec<[i64; 2]>,
    children: BTreeMap<String, CatalogTree>,
}

impl CatalogTree {
    fn is_directory(&self) -> bool {
        !self.children.is_empty() || self.path.is_empty()
    }
}

#[derive(Clone)]
struct RawMatch {
    path: String,
    is_leaf: bool,
    intervals: Vec<[i64; 2]>,
}

fn collect_descendants(node: &CatalogTree, out: &mut Vec<RawMatch>) {
    for child in node.children.values() {
        if child.is_directory() {
            out.push(RawMatch {
                path: child.path.clone(),
                is_leaf: false,
                intervals: Vec::new(),
            });
        }
        if child.has_leaf {
            out.push(RawMatch {
                path: child.path.clone(),
                is_leaf: true,
                intervals: child.intervals.clone(),
            });
        }
        collect_descendants(child, out);
    }
}

fn collect_directories<'a>(node: &'a CatalogTree, out: &mut Vec<&'a CatalogTree>) {
    out.push(node);
    for child in node.children.values() {
        if !child.children.is_empty() {
            collect_directories(child, out);
        }
    }
}

fn walk_children(node: &CatalogTree, patterns: &[&str], out: &mut Vec<RawMatch>) {
    let Some((segment, rest)) = patterns.split_first() else {
        return;
    };
    if segment.is_empty() {
        // `os.path.join(dir, "")` is the directory itself: an empty pattern
        // component resolves to the current directory. For the final segment
        // the oracle yields that directory as a branch with a trailing dot
        // (or "" at the root); non-terminal empty segments are transparent.
        if rest.is_empty() {
            let path = if node.path.is_empty() {
                String::new()
            } else {
                format!("{}.", node.path)
            };
            out.push(RawMatch {
                path,
                is_leaf: false,
                intervals: Vec::new(),
            });
        } else {
            walk_children(node, rest, out);
        }
        return;
    }
    if *segment == "**" {
        if rest.is_empty() {
            collect_descendants(node, out);
        } else {
            let mut directories = Vec::new();
            collect_directories(node, &mut directories);
            for directory in directories {
                walk_children(directory, rest, out);
            }
        }
        return;
    }
    let wildcard = has_wildcard(segment);
    let candidates: Vec<&CatalogTree> = if wildcard {
        node.children.values().collect()
    } else {
        node.children.get(*segment).into_iter().collect()
    };
    if rest.is_empty() {
        for child in candidates {
            if !segment_matches(segment, child.path.rsplit('.').next().unwrap_or("")) {
                continue;
            }
            if child.is_directory() {
                out.push(RawMatch {
                    path: child.path.clone(),
                    is_leaf: false,
                    intervals: Vec::new(),
                });
            }
            if child.has_leaf {
                out.push(RawMatch {
                    path: child.path.clone(),
                    is_leaf: true,
                    intervals: child.intervals.clone(),
                });
            }
        }
    } else {
        for child in candidates {
            let name = child.path.rsplit('.').next().unwrap_or("");
            if child.is_directory() && segment_matches(segment, name) {
                walk_children(child, rest, out);
            }
        }
    }
}

/// Indices of pattern fields where graphite-api treats a glob metacharacter as
/// escaped (`\*`, `\?`, `\[`, `\{`). The finder strips backslashes for
/// matching, then rewrites the matched path field to the cleaned literal.
fn escaped_pattern_fields(query: &str) -> Vec<usize> {
    query
        .split('.')
        .enumerate()
        .filter_map(|(index, part)| {
            let escaped = "*?[{".chars().any(|symbol| {
                part.find(symbol)
                    .map(|position| position > 0 && part.as_bytes()[position - 1] == b'\\')
                    .unwrap_or(false)
            });
            escaped.then_some(index)
        })
        .collect()
}

fn merge_intervals(mut intervals: Vec<[i64; 2]>) -> Vec<[i64; 2]> {
    intervals.sort();
    let mut merged: Vec<[i64; 2]> = Vec::new();
    for interval in intervals {
        match merged.last_mut() {
            Some(last) if interval[0] <= last[1] => {
                if interval[1] > last[1] {
                    last[1] = interval[1];
                }
            }
            _ => merged.push(interval),
        }
    }
    merged
}

/// Build discovery nodes for `/metrics/find` and `/metrics/expand`.
///
/// Replicates graphite-api's Whisper finder glob/stdlib `fnmatch` semantics
/// over the ClickHouse metric catalog: `*`, `?`, `[seq]`, `{a,b}`, and `**`
/// are resolved per dot-separated path segment. The metadata passed here should
/// already be canonical (see [`MetricCatalog::canonical_meta`]) so malformed
/// tagged records are hidden.
///
/// Returned nodes follow graphite-api's `Store.find` order (path-sorted, with a
/// branch emitted before a leaf that share the same path). Handlers that need
/// graphite-api's UI order sort by node name.
pub fn find_nodes(metrics: &[MetricMeta], query: &str) -> Vec<FindNode> {
    let mut root = CatalogTree {
        path: String::new(),
        ..CatalogTree::default()
    };
    for metric in metrics {
        let intervals = if metric.max_ts >= metric.min_ts {
            vec![[metric.min_ts, metric.max_ts + 60]]
        } else {
            Vec::new()
        };
        let mut node = &mut root;
        let mut path = String::new();
        for (index, segment) in metric.name.split('.').enumerate() {
            if index > 0 {
                path.push('.');
            }
            path.push_str(segment);
            node = node
                .children
                .entry(segment.to_string())
                .or_insert_with(|| CatalogTree {
                    path: path.clone(),
                    ..CatalogTree::default()
                });
        }
        node.has_leaf = true;
        node.intervals.extend(intervals);
    }

    let clean_pattern = query.replace('\\', "");
    let pattern_segments: Vec<&str> = clean_pattern.split('.').collect();
    let escaped_fields = escaped_pattern_fields(query);
    let mut raw = Vec::new();
    walk_children(&root, &pattern_segments, &mut raw);

    for item in &mut raw {
        if escaped_fields.is_empty() {
            continue;
        }
        let mut parts: Vec<String> = item.path.split('.').map(str::to_string).collect();
        for field in &escaped_fields {
            if *field < parts.len() && *field < pattern_segments.len() {
                parts[*field] = pattern_segments[*field].to_string();
            }
        }
        item.path = parts.join(".");
    }

    let mut grouped: BTreeMap<String, Vec<RawMatch>> = BTreeMap::new();
    for item in raw {
        grouped.entry(item.path.clone()).or_default().push(item);
    }
    let mut result = Vec::new();
    for (path, matches) in grouped {
        if matches.iter().any(|item| !item.is_leaf) {
            result.push(FindNode {
                path: path.clone(),
                is_leaf: false,
                intervals: Vec::new(),
            });
        }
        let leaf_intervals: Vec<[i64; 2]> = matches
            .iter()
            .filter(|item| item.is_leaf)
            .flat_map(|item| item.intervals.iter().copied())
            .collect();
        if matches.iter().any(|item| item.is_leaf) {
            result.push(FindNode {
                path,
                is_leaf: true,
                intervals: merge_intervals(leaf_intervals),
            });
        }
    }
    result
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
    fn compiled_glob_fast_path_matches_reference_matcher() {
        let patterns = [
            "mayeloco.agent.*.metrics.1*",
            "golden.gauge.*",
            "golden.*.*",
            "a*b.c*d.e",
            "*.*.*",
            "literal.name.here",
            "foo**bar.baz",
        ];
        let texts = [
            "mayeloco.agent.a0000.metrics.1",
            "mayeloco.agent.a0000.metrics.100",
            "mayeloco.agent.a0000.metrics.2",
            "mayeloco.agent.a0000.metrics.1.extra",
            "golden.gauge.cpu",
            "golden.counter.requests",
            "ab.cd.e",
            "axxb.cyyd.e",
            "a.b.c",
            "literal.name.here",
            "foo.bar.baz",
            "fooxxbar.baz",
            "",
        ];
        for pattern in patterns {
            let compiled = CompiledGlob::new(pattern);
            for text in texts {
                assert_eq!(
                    compiled.is_match(text),
                    glob_match(pattern, text),
                    "pattern={pattern} text={text}"
                );
            }
        }
    }

    #[test]
    fn glob_regex_superset_covers_every_glob_match() {
        let patterns = [
            "mayeloco.agent.*.metrics.1*",
            "golden.gauge.*",
            "golden.*.*",
            "golden.{counter,gauge}.*",
            "golden.**",
            "**.cpu",
            "golden.[a-z]*",
            "golden.gauge.c?u",
            "literal.name",
        ];
        let texts = [
            "mayeloco.agent.a0000.metrics.1",
            "mayeloco.agent.a0000.metrics.199",
            "mayeloco.agent.a0000.metrics.2",
            "golden.gauge.cpu",
            "golden.gauge.memory",
            "golden.counter.requests",
            "golden",
            "golden.gauge.cpu.extra",
            "golden.gauge.cau",
            "literal.name",
        ];
        for pattern in patterns {
            let regex = glob_regex_superset(pattern).expect(pattern);
            let compiled = regex::Regex::new(&regex).expect("valid regex");
            for text in texts {
                if glob_match(pattern, text) {
                    assert!(
                        compiled.is_match(text),
                        "pattern={pattern} regex={regex} missed text={text}"
                    );
                }
            }
        }
        let target = glob_regex_superset("mayeloco.agent.*.metrics.1*").unwrap();
        assert_eq!(target, "^mayeloco\\.agent\\.[^.]*\\.metrics\\.1[^.]*$");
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
    fn fnmatch_segment_matches_python_semantics() {
        assert!(fnmatch_segment("t?st", "test"));
        assert!(fnmatch_segment("test.[bf]*", "test.bar"));
        assert!(fnmatch_segment("test.[a-z]oo", "test.foo"));
        assert!(!fnmatch_segment("test.[a-e]oo", "test.foo"));
        assert!(!fnmatch_segment("test.[!b]*", "test.bar"));
        assert!(fnmatch_segment("test.[!b]*", "test.foo"));
        // Python fnmatch treats `^` as a literal class member, not negation.
        assert!(fnmatch_segment("[^b]", "b"));
        assert!(fnmatch_segment("[^b]", "^"));
        assert!(fnmatch_segment("test.[a-]", "test.a"));
        assert!(fnmatch_segment("test.[a-]", "test.-"));
        assert!(fnmatch_segment("[!]", "[!]"));
        assert!(fnmatch_segment("[]a]", "]"));
        // A backslash is an ordinary literal character in Python fnmatch.
        assert!(fnmatch_segment("a\\b", "a\\b"));
        assert!(!fnmatch_segment("a\\b", "ab"));
        assert!(fnmatch_segment("test.[", "test.["));
    }

    #[test]
    fn find_nodes_handles_braces_globstar_and_escaped_patterns() {
        let metrics = vec![
            MetricMeta {
                name: "golden.gauge.cpu".into(),
                min_ts: 100,
                max_ts: 160,
            },
            MetricMeta {
                name: "golden.counter.requests".into(),
                min_ts: 100,
                max_ts: 160,
            },
            MetricMeta {
                name: "esc.foo*bar".into(),
                min_ts: 100,
                max_ts: 160,
            },
            MetricMeta {
                name: "esc.fooXbar".into(),
                min_ts: 100,
                max_ts: 160,
            },
        ];
        let braces = find_nodes(&metrics, "golden.{gauge,counter}.*");
        let paths: Vec<&str> = braces.iter().map(|node| node.path.as_str()).collect();
        assert_eq!(paths, vec!["golden.counter.requests", "golden.gauge.cpu"]);
        let terminal_globstar = find_nodes(&metrics, "golden.**");
        assert_eq!(terminal_globstar.len(), 4);
        assert_eq!(terminal_globstar[0].path, "golden.counter");
        assert!(!terminal_globstar[0].is_leaf);
        let middle_globstar = find_nodes(&metrics, "golden.*.**");
        let paths: Vec<&str> = middle_globstar
            .iter()
            .map(|node| node.path.as_str())
            .collect();
        assert_eq!(paths, vec!["golden.counter.requests", "golden.gauge.cpu"]);
        let leading_globstar = find_nodes(&metrics, "**.cpu");
        assert_eq!(leading_globstar.len(), 1);
        assert_eq!(leading_globstar[0].path, "golden.gauge.cpu");
        assert!(leading_globstar[0].is_leaf);

        // Escaped `\*` is stripped for matching, then the matched field is
        // rewritten to the literal pattern field (graphite-api quirk), so the
        // two matching leaves collapse to `esc.foo*bar`.
        let escaped = find_nodes(&metrics, "esc.foo\\*bar");
        assert_eq!(escaped.len(), 1);
        assert_eq!(escaped[0].path, "esc.foo*bar");
        assert!(escaped[0].is_leaf);
        let unescaped = find_nodes(&metrics, "esc.foo*bar");
        let paths: Vec<&str> = unescaped.iter().map(|node| node.path.as_str()).collect();
        assert_eq!(paths, vec!["esc.foo*bar", "esc.fooXbar"]);
    }

    #[test]
    fn find_nodes_reports_branch_and_leaf_at_the_same_path() {
        let metrics = vec![
            MetricMeta {
                name: "dup".into(),
                min_ts: 100,
                max_ts: 100,
            },
            MetricMeta {
                name: "dup.child".into(),
                min_ts: 100,
                max_ts: 160,
            },
        ];
        let exact = find_nodes(&metrics, "dup");
        assert_eq!(exact.len(), 2);
        assert_eq!(exact[0].path, "dup");
        assert!(!exact[0].is_leaf);
        assert_eq!(exact[1].path, "dup");
        assert!(exact[1].is_leaf);
        assert_eq!(exact[1].intervals, vec![[100, 160]]);
        let children = find_nodes(&metrics, "dup.*");
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].path, "dup.child");
        let empty = find_nodes(&metrics, "");
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].path, "");
        assert!(!empty[0].is_leaf);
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
    fn catalog_aggregates_duplicate_metadata_rows_without_final() {
        // Dropping FINAL from the metadata query is safe because min/max
        // timestamps are invariant under ReplacingMergeTree duplicate collapse
        // (duplicates share the ORDER BY key `(metric, timestamp)`). Duplicate
        // rows for one raw metric or canonicalized tagged name must still merge
        // to the same bounds.
        let metadata = vec![
            MetricMeta {
                name: "dup.metric".into(),
                min_ts: 100,
                max_ts: 200,
            },
            MetricMeta {
                name: "dup.metric".into(),
                min_ts: 60,
                max_ts: 300,
            },
            MetricMeta {
                name: "dup.tagged;b=2;a=1".into(),
                min_ts: 100,
                max_ts: 200,
            },
            MetricMeta {
                name: "dup.tagged;a=1;b=2".into(),
                min_ts: 40,
                max_ts: 260,
            },
        ];
        let catalog = MetricCatalog::from_metadata(&metadata);
        assert_eq!(catalog.entries.len(), 2);
        let dup = catalog.entries.get("dup.metric").unwrap();
        assert_eq!((dup.min_ts, dup.max_ts), (60, 300));
        let tagged = catalog.entries.get("dup.tagged;a=1;b=2").unwrap();
        assert_eq!((tagged.min_ts, tagged.max_ts), (40, 260));
        let canonical = catalog.canonical_meta();
        assert_eq!(canonical.len(), 2);
        let dup_meta = canonical
            .iter()
            .find(|meta| meta.name == "dup.metric")
            .unwrap();
        assert_eq!((dup_meta.min_ts, dup_meta.max_ts), (60, 300));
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
