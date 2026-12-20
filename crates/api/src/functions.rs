//! Graphite target expression parser and function evaluator.
//!
//! Supported starter functions:
//!
//! - `alias`, `aliasByNode`
//! - `scale`, `offset`
//! - `sumSeries` (`sum`), `averageSeries` (`average`, `avg`), `maxSeries` (`max`),
//!   `minSeries` (`min`), `diffSeries`
//! - `derivative`, `nonNegativeDerivative`
//! - `divideSeries`
//! - `movingAverage`
//! - `summarize`
//! - `keepLastValue`, `transformNull`
//! - `seriesByTag`
//!
//! Evaluated series follow Graphite-web grid semantics (`(from, until]`): the
//! aligned grid starts at the first step-aligned slot strictly after `from`
//! and emits `null` for missing and leading steps.

use crate::config::ApiProfile;
use crate::metrics::ApiMetrics;
use crate::query::MetricSource;
use crate::series::{
    CatalogEntry, MetricCatalog, Series, Window, consolidate_into_grid, grid_from_points,
    parse_duration, unique_path_expressions,
};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Metric(String),
    StringLit(String),
    Number(f64),
    Call { name: String, args: Vec<Expr> },
}

#[derive(Clone, Debug)]
pub enum Value {
    Series(Vec<Series>),
    Number(f64),
    String(String),
}

/// Per-render evaluator that caches the metric catalog across targets.
pub struct Evaluator<'a> {
    source: &'a dyn MetricSource,
    metrics: &'a ApiMetrics,
    profile: ApiProfile,
    catalog: Option<Arc<MetricCatalog>>,
}

impl<'a> Evaluator<'a> {
    pub fn new(source: &'a dyn MetricSource, metrics: &'a ApiMetrics) -> Self {
        Self::with_profile(source, metrics, ApiProfile::GraphiteWeb)
    }

    pub fn with_profile(
        source: &'a dyn MetricSource,
        metrics: &'a ApiMetrics,
        profile: ApiProfile,
    ) -> Self {
        Self {
            source,
            metrics,
            profile,
            catalog: None,
        }
    }

    fn catalog(&mut self) -> Result<&Arc<MetricCatalog>, String> {
        if self.catalog.is_none() {
            let started = Instant::now();
            self.catalog = Some(self.source.metric_catalog()?);
            crate::trace_timing("catalog_load", started.elapsed());
        }
        Ok(self.catalog.as_ref().expect("catalog loaded"))
    }

    /// Evaluate one Graphite `target` over `window`.
    pub fn evaluate(&mut self, target: &str, window: Window) -> Result<Vec<Series>, String> {
        let expr = parse_target(target)?;
        let catalog = Arc::clone(self.catalog()?);
        let mut context = EvalContext {
            source: self.source,
            metrics: self.metrics,
            profile: self.profile,
            catalog: catalog.as_ref(),
            from: window.from,
            until: window.until,
            step: window.step,
        };
        match context.eval_expr(&expr)? {
            Value::Series(series) => Ok(series),
            Value::Number(_) | Value::String(_) => {
                Err("target did not evaluate to a time series".into())
            }
        }
    }

    /// Canonical metric catalog for discovery endpoints.
    pub fn metric_catalog(&mut self) -> Result<&Arc<MetricCatalog>, String> {
        self.catalog()
    }
}

pub fn parse_target(input: &str) -> Result<Expr, String> {
    let mut parser = Parser {
        chars: input.chars().collect(),
        pos: 0,
    };
    let expression = parser.parse_expr()?;
    parser.skip_whitespace();
    if parser.pos != parser.chars.len() {
        return Err(format!(
            "unexpected trailing input near: {}",
            parser.remaining_preview()
        ));
    }
    Ok(expression)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn remaining_preview(&self) -> String {
        self.chars[self.pos..].iter().take(24).collect()
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.skip_whitespace();
        match self.peek() {
            None => Err("unexpected end of target".into()),
            Some('\'') | Some('"') => Ok(Expr::StringLit(self.parse_string()?)),
            Some(_) => {
                let token = self.read_token()?;
                self.skip_whitespace();
                if self.peek() == Some('(') {
                    if token.is_empty() {
                        return Err("missing function name".into());
                    }
                    if token.parse::<f64>().is_ok() {
                        return Err(format!("invalid function name: {token}"));
                    }
                    self.pos += 1;
                    let args = self.parse_args()?;
                    Ok(Expr::Call { name: token, args })
                } else if let Ok(number) = token.parse::<f64>() {
                    if !number.is_finite() {
                        return Err(format!("non-finite number in target: {token}"));
                    }
                    Ok(Expr::Number(number))
                } else {
                    Ok(Expr::Metric(token))
                }
            }
        }
    }

    fn parse_args(&mut self) -> Result<Vec<Expr>, String> {
        let mut args = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(')') {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            args.push(self.parse_expr()?);
            self.skip_whitespace();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some(')') => {
                    self.pos += 1;
                    break;
                }
                Some(other) => {
                    return Err(format!(
                        "expected ',' or ')' after function argument, found '{other}'"
                    ));
                }
                None => return Err("unterminated function argument list".into()),
            }
        }
        Ok(args)
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let quote = self
            .peek()
            .ok_or_else(|| "unterminated string literal".to_string())?;
        self.pos += 1;
        let mut value = String::new();
        while let Some(character) = self.peek() {
            self.pos += 1;
            if character == quote {
                return Ok(value);
            }
            if character == '\\' {
                let escaped = self
                    .peek()
                    .ok_or_else(|| "unterminated escape in string literal".to_string())?;
                self.pos += 1;
                value.push(match escaped {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '\\' => '\\',
                    '\'' => '\'',
                    '"' => '"',
                    other => other,
                });
            } else {
                value.push(character);
            }
        }
        Err("unterminated string literal".into())
    }

    fn read_token(&mut self) -> Result<String, String> {
        let start = self.pos;
        let mut brace_depth = 0_u32;
        let mut bracket_depth = 0_u32;
        while let Some(character) = self.peek() {
            match character {
                '{' => {
                    brace_depth += 1;
                    self.pos += 1;
                }
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    self.pos += 1;
                }
                '[' => {
                    bracket_depth += 1;
                    self.pos += 1;
                }
                ']' => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    self.pos += 1;
                }
                ',' | '(' | ')' if brace_depth == 0 && bracket_depth == 0 => break,
                _ if character.is_whitespace() && brace_depth == 0 && bracket_depth == 0 => break,
                _ => self.pos += 1,
            }
        }
        let token: String = self.chars[start..self.pos].iter().collect();
        if token.is_empty() {
            return Err(format!(
                "expected a metric or function name near: {}",
                self.remaining_preview()
            ));
        }
        Ok(token)
    }
}

struct EvalContext<'a> {
    source: &'a dyn MetricSource,
    metrics: &'a ApiMetrics,
    profile: ApiProfile,
    catalog: &'a MetricCatalog,
    /// Exclusive aligned lower bound.
    from: i64,
    /// Inclusive aligned upper bound.
    until: i64,
    step: u64,
}

impl EvalContext<'_> {
    fn fetch_series(&self, pattern: &str) -> Result<Vec<Series>, String> {
        let started = Instant::now();
        let entries = self.catalog.matching(pattern);
        crate::trace_timing("glob_match", started.elapsed());
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        self.load_series(&entries, pattern, Some(pattern))
    }

    fn load_series(
        &self,
        entries: &[&CatalogEntry],
        path_expr: &str,
        pattern: Option<&str>,
    ) -> Result<Vec<Series>, String> {
        let started = Instant::now();
        let mut seen: HashSet<&str> = HashSet::with_capacity(entries.len());
        let mut raw_names: Vec<String> = Vec::with_capacity(entries.len());
        for entry in entries {
            for raw in &entry.raw_names {
                if seen.insert(raw.as_str()) {
                    raw_names.push(raw.clone());
                }
            }
        }
        crate::trace_timing("series_expand", started.elapsed());
        if raw_names.is_empty() {
            return Ok(Vec::new());
        }
        // `fetch_points` selects `start <= timestamp < end`; the Graphite
        // window is `from < timestamp <= until`.
        let fetch_start = self.from.saturating_add(1);
        let fetch_end = self.until.saturating_add(1);
        let fetch_started = Instant::now();
        let rows = match pattern {
            Some(pattern) => {
                self.source
                    .fetch_points_for_pattern(pattern, &raw_names, fetch_start, fetch_end)?
            }
            None => self
                .source
                .fetch_points(&raw_names, fetch_start, fetch_end)?,
        };
        crate::trace_timing("clickhouse_read", fetch_started.elapsed());

        let assemble_started = Instant::now();
        let mut grouped: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
        for row in rows {
            let Some(normalized) = crate::series::normalize_metric_name(&row.metric) else {
                continue;
            };
            grouped
                .entry(normalized.canonical)
                .or_default()
                .push((row.timestamp, row.value));
        }
        for points in grouped.values_mut() {
            points.sort_by_key(|(timestamp, _)| *timestamp);
        }

        let mut result = Vec::new();
        for entry in entries {
            // An existing series renders the full aligned grid even when the
            // window contains no stored samples (oracle empty-data behavior).
            let points: &[(i64, f64)] = grouped
                .get(&entry.canonical)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let Some(grid) = grid_from_points(points, self.from, self.until, self.step) else {
                continue;
            };
            result.push(Series::new(
                entry.canonical.clone(),
                path_expr.to_string(),
                grid.start,
                grid.end,
                grid.step,
                grid.values,
                entry.normalized.output_tags(),
            ));
        }
        crate::trace_timing("assemble", assemble_started.elapsed());
        Ok(result)
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Value, String> {
        match expr {
            Expr::Metric(pattern) => self.fetch_series(pattern).map(Value::Series),
            Expr::StringLit(value) => Ok(Value::String(value.clone())),
            Expr::Number(value) => Ok(Value::Number(*value)),
            Expr::Call { name, args } => self.eval_call(name, args),
        }
    }

    fn eval_call(&mut self, name: &str, args: &[Expr]) -> Result<Value, String> {
        let Some(canonical) = canonical_function(name) else {
            self.metrics.inc_function("other");
            return Err(format!("unsupported Graphite function `{name}`"));
        };
        self.metrics.inc_function(canonical);

        match canonical {
            "alias" => self.eval_alias(args),
            "aliasByNode" => self.eval_alias_by_node(args),
            "scale" => self.eval_scale_or_offset(args, "scale"),
            "offset" => self.eval_scale_or_offset(args, "offset"),
            "sumSeries" => self.eval_aggregate(args, AggregateKind::Sum, "sumSeries"),
            "averageSeries" => self.eval_aggregate(args, AggregateKind::Average, "averageSeries"),
            "maxSeries" => self.eval_aggregate(args, AggregateKind::Max, "maxSeries"),
            "minSeries" => self.eval_aggregate(args, AggregateKind::Min, "minSeries"),
            "diffSeries" => self.eval_diff_series(args),
            "derivative" => self.eval_derivative(args),
            "nonNegativeDerivative" => self.eval_non_negative_derivative(args),
            "divideSeries" => self.eval_divide_series(args),
            "movingAverage" => self.eval_moving_average(args),
            "summarize" => self.eval_summarize(args),
            "keepLastValue" => self.eval_keep_last_value(args),
            "transformNull" => self.eval_transform_null(args),
            "seriesByTag" => self.eval_series_by_tag(args),
            _ => Err(format!("unsupported Graphite function `{name}`")),
        }
    }

    fn eval_alias(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("alias", args, 2, 2)?;
        let mut series = self.eval_series_arg(&args[0], "alias", 0)?;
        let new_name = self.eval_string_arg(&args[1], "alias", 1)?;
        for item in &mut series {
            item.name = new_name.clone();
        }
        Ok(Value::Series(series))
    }

    fn eval_alias_by_node(&mut self, args: &[Expr]) -> Result<Value, String> {
        if args.len() < 2 {
            return Err("aliasByNode expects at least 2 arguments".into());
        }
        let mut series = self.eval_series_arg(&args[0], "aliasByNode", 0)?;
        let mut nodes = Vec::with_capacity(args.len() - 1);
        for (index, arg) in args.iter().enumerate().skip(1) {
            let value = self.eval_number_arg(arg, "aliasByNode", index)?;
            if value.fract() != 0.0 {
                return Err("aliasByNode node index must be an integer".into());
            }
            nodes.push(value as i64);
        }
        for item in &mut series {
            let parts: Vec<&str> = item.name.split('.').collect();
            let mut selected = Vec::with_capacity(nodes.len());
            for node in &nodes {
                let resolved = if *node < 0 {
                    parts.len() as i64 + *node
                } else {
                    *node
                };
                if resolved < 0 || resolved as usize >= parts.len() {
                    return Err(format!(
                        "aliasByNode node index {node} out of range for `{}`",
                        item.name
                    ));
                }
                selected.push(parts[resolved as usize]);
            }
            let new_name = selected.join(".");
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_scale_or_offset(&mut self, args: &[Expr], function: &str) -> Result<Value, String> {
        require_arity(function, args, 2, 2)?;
        let mut series = self.eval_series_arg(&args[0], function, 0)?;
        let factor = self.eval_number_arg(&args[1], function, 1)?;
        for item in &mut series {
            let new_name = format!("{}({},{})", function, item.name, format_g(factor));
            item.name = new_name.clone();
            item.path_expr = new_name;
            item.tags.insert(function.to_string(), py_float(factor));
            for value in &mut item.values {
                if let Some(current) = *value {
                    let updated = if function == "scale" {
                        current * factor
                    } else {
                        current + factor
                    };
                    *value = updated.is_finite().then_some(updated);
                }
            }
        }
        Ok(Value::Series(series))
    }

    fn eval_aggregate(
        &mut self,
        args: &[Expr],
        kind: AggregateKind,
        canonical_name: &str,
    ) -> Result<Value, String> {
        if args.is_empty() {
            return Err(format!(
                "{canonical_name} requires at least one series argument"
            ));
        }
        let mut all_series = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            all_series.extend(self.eval_series_arg(arg, canonical_name, index)?);
        }
        Ok(Value::Series(aggregate_series(
            &all_series,
            kind,
            canonical_name,
        )?))
    }

    fn eval_diff_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        if args.len() < 2 {
            return Err("diffSeries expects at least 2 arguments".into());
        }
        let mut all_series = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            all_series.extend(self.eval_series_arg(arg, "diffSeries", index)?);
        }
        if all_series.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let (start, end, step) = common_grid(&all_series, "diffSeries")?;
        let max_len = all_series
            .iter()
            .map(Series::point_count)
            .max()
            .unwrap_or(0);
        let resampled: Vec<Vec<Option<f64>>> = all_series
            .iter()
            .map(|item| resample_values(item, start, end, step))
            .collect();
        let mut values = Vec::with_capacity(max_len);
        for index in 0..max_len {
            let mut accumulator: Option<f64> = None;
            for series_values in &resampled {
                let current = series_values.get(index).copied().flatten();
                accumulator = match (accumulator, current) {
                    (None, Some(value)) => Some(value),
                    (Some(base), Some(value)) => Some(base - value),
                    (Some(base), None) => Some(base),
                    (None, None) => None,
                };
            }
            values.push(accumulator.filter(|value| value.is_finite()));
        }
        let references: Vec<&Series> = all_series.iter().collect();
        let name = format!(
            "diffSeries({})",
            unique_path_expressions(&references).join(",")
        );
        let mut tags = BTreeMap::new();
        tags.insert("name".to_string(), name.clone());
        tags.insert("aggregatedBy".to_string(), "diff".to_string());
        Ok(Value::Series(vec![Series::new(
            name.clone(),
            name,
            start,
            end,
            step,
            values,
            tags,
        )]))
    }

    fn eval_derivative(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("derivative", args, 1, 1)?;
        let series = self.eval_series_arg(&args[0], "derivative", 0)?;
        let results = series
            .into_iter()
            .map(|item| {
                let mut previous: Option<f64> = None;
                let values = item
                    .values
                    .iter()
                    .map(|value| match (previous, *value) {
                        (Some(prev), Some(current)) => {
                            previous = Some(current);
                            let delta = current - prev;
                            delta.is_finite().then_some(delta)
                        }
                        (_, current) => {
                            previous = current;
                            None
                        }
                    })
                    .collect();
                let name = format!("derivative({})", item.name);
                let mut tags = item.tags;
                tags.insert("derivative".to_string(), "1".to_string());
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    tags,
                )
            })
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_non_negative_derivative(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("nonNegativeDerivative", args, 1, 3)?;
        let series = self.eval_series_arg(&args[0], "nonNegativeDerivative", 0)?;
        let max_value = if args.len() >= 2 {
            Some(self.eval_number_arg(&args[1], "nonNegativeDerivative", 1)?)
        } else {
            None
        };
        let min_value = if args.len() >= 3 {
            Some(self.eval_number_arg(&args[2], "nonNegativeDerivative", 2)?)
        } else {
            None
        };
        let results = series
            .into_iter()
            .map(|item| {
                let mut previous: Option<f64> = None;
                let values = item
                    .values
                    .iter()
                    .map(|value| {
                        let current = *value;
                        if let Some(maximum) = max_value
                            && current.is_some_and(|val| val > maximum)
                        {
                            previous = None;
                            return None;
                        }
                        if let Some(minimum) = min_value
                            && current.is_some_and(|val| val < minimum)
                        {
                            previous = None;
                            return None;
                        }
                        let delta = match (previous, current) {
                            (Some(prev), Some(val)) if val >= prev => Some(val - prev),
                            (Some(prev), Some(val)) => {
                                if let Some(maximum) = max_value {
                                    Some(maximum + 1.0 + val - prev - min_value.unwrap_or(0.0))
                                } else {
                                    min_value.map(|minimum| val - minimum)
                                }
                            }
                            _ => None,
                        };
                        previous = current;
                        delta.filter(|value| value.is_finite())
                    })
                    .collect();
                let name = format!("nonNegativeDerivative({})", item.name);
                let mut tags = item.tags;
                tags.insert("nonNegativeDerivative".to_string(), "1".to_string());
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    tags,
                )
            })
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_divide_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("divideSeries", args, 2, 2)?;
        let dividends = self.eval_series_arg(&args[0], "divideSeries", 0)?;
        let divisors = self.eval_series_arg(&args[1], "divideSeries", 1)?;
        if divisors.is_empty() {
            return Ok(Value::Series(
                dividends
                    .into_iter()
                    .map(|mut item| {
                        let name = format!("divideSeries({},MISSING)", item.name);
                        item.name = name.clone();
                        item.path_expr = name;
                        item.values = vec![None; item.values.len()];
                        item
                    })
                    .collect(),
            ));
        }
        if divisors.len() > 1 {
            return Err(format!(
                "divideSeries second argument must reference exactly 1 series (got {})",
                divisors.len()
            ));
        }
        let divisor = &divisors[0];
        let results = dividends
            .into_iter()
            .map(|dividend| {
                let (start, end, step) =
                    common_grid(&[dividend.clone(), divisor.clone()], "divideSeries")?;
                let left = resample_values(&dividend, start, end, step);
                let right = resample_values(divisor, start, end, step);
                let values = left
                    .into_iter()
                    .zip(right)
                    .map(|(numerator, denominator)| match (numerator, denominator) {
                        (Some(a), Some(b)) if b != 0.0 => {
                            let result = a / b;
                            result.is_finite().then_some(result)
                        }
                        _ => None,
                    })
                    .collect();
                let name = format!("divideSeries({},{})", dividend.name, divisor.name);
                let mut tags = BTreeMap::new();
                tags.insert("name".to_string(), name.clone());
                Ok(Series::new(
                    name.clone(),
                    name,
                    start,
                    end,
                    step,
                    values,
                    tags,
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Value::Series(results))
    }

    fn eval_moving_average(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("movingAverage", args, 2, 3)?;
        let window_spec = match self.eval_expr(&args[1])? {
            Value::Number(value) => WindowSpec::Points(value),
            Value::String(value) => WindowSpec::Duration(value),
            Value::Series(_) => {
                return Err(
                    "movingAverage window argument must be a number or duration string".into(),
                );
            }
        };
        let x_files_factor = if args.len() == 3 {
            let value = self.eval_number_arg(&args[2], "movingAverage", 2)?;
            if !(0.0..=1.0).contains(&value) {
                return Err("movingAverage xFilesFactor must be between 0 and 1".into());
            }
            value
        } else {
            0.0
        };

        let step = self.step;
        let step_i = step as i64;
        let (window_points, preview_seconds, window_label, tag_label) = match window_spec {
            WindowSpec::Points(value) => {
                if !value.is_finite() || value <= 0.0 {
                    return Err("movingAverage window must be greater than zero".into());
                }
                let points = value.trunc() as usize;
                if points == 0 {
                    return Err("movingAverage window must be at least one point".into());
                }
                let label = format_number(value);
                (points, points as i64 * step_i, label.clone(), label)
            }
            WindowSpec::Duration(value) => {
                let seconds = parse_duration(&value)
                    .ok_or_else(|| format!("invalid movingAverage duration: {value}"))?;
                if seconds <= 0 {
                    return Err("movingAverage duration must be greater than zero".into());
                }
                let points = (seconds / step_i).max(1) as usize;
                (
                    points,
                    points as i64 * step_i,
                    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
                    value.clone(),
                )
            }
        };

        let original_from = self.from;
        let original_until = self.until;
        let extended_from = original_from - preview_seconds;
        let preview_series = {
            let mut extended = EvalContext {
                source: self.source,
                metrics: self.metrics,
                profile: self.profile,
                catalog: self.catalog,
                from: extended_from,
                until: original_until,
                step,
            };
            match extended.eval_expr(&args[0])? {
                Value::Series(series) => series,
                _ => return Err("movingAverage first argument must evaluate to a series".into()),
            }
        };
        if preview_series.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }

        let mut output = Vec::with_capacity(preview_series.len());
        for item in preview_series {
            // The output grid starts at the first aligned slot strictly after
            // the requested `from` (leading nulls are emitted) and continues
            // through `until`.
            let out_start = original_from + step_i;
            if out_start > original_until {
                continue;
            }
            let point_count = ((original_until - out_start) as u64 / step) as usize + 1;
            let mut values = Vec::with_capacity(point_count);
            for index in 0..point_count {
                let timestamp = out_start + index as i64 * step_i;
                let window_start = timestamp - (window_points as i64 - 1) * step_i;
                let mut non_null = Vec::new();
                for slot in 0..window_points {
                    let slot_ts = window_start + slot as i64 * step_i;
                    if let Some(value) = item.value_at(slot_ts) {
                        non_null.push(value);
                    }
                }
                if non_null.is_empty()
                    || (non_null.len() as f64 / window_points as f64) < x_files_factor
                {
                    values.push(None);
                } else {
                    let average = non_null.iter().sum::<f64>() / non_null.len() as f64;
                    values.push(average.is_finite().then_some(average));
                }
            }
            if self.profile == ApiProfile::GraphiteApi {
                // Legacy brutasse/graphite-api 1.1.3 lags the trailing window
                // by one step with a leading null (contract DROP-FN-06).
                let mut lagged = Vec::with_capacity(values.len());
                lagged.push(None);
                if values.len() > 1 {
                    lagged.extend_from_slice(&values[..values.len() - 1]);
                }
                values = lagged;
            }
            let name = format!("movingAverage({},{})", item.name, window_label);
            let mut tags = item.tags;
            tags.insert("movingAverage".to_string(), tag_label.clone());
            output.push(Series::new(
                name.clone(),
                name,
                out_start,
                out_start + point_count as i64 * step_i,
                step,
                values,
                tags,
            ));
        }
        Ok(Value::Series(output))
    }

    fn eval_summarize(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("summarize", args, 2, 3)?;
        let series = self.eval_series_arg(&args[0], "summarize", 0)?;
        let interval_raw = self.eval_string_arg(&args[1], "summarize", 1)?;
        let interval = parse_duration(&interval_raw)
            .ok_or_else(|| format!("invalid summarize interval: {interval_raw}"))?;
        if interval <= 0 {
            return Err("summarize interval must be greater than zero".into());
        }
        let func_raw = if args.len() == 3 {
            self.eval_string_arg(&args[2], "summarize", 2)?
        } else {
            "sum".to_string()
        };
        let func = func_raw.to_ascii_lowercase();
        if !matches!(
            func.as_str(),
            "sum" | "avg" | "average" | "min" | "max" | "last"
        ) {
            return Err(format!(
                "unsupported summarize aggregation `{func_raw}`; supported: sum, avg, min, max, last"
            ));
        }
        let mut output = Vec::with_capacity(series.len());
        for item in series {
            // Graphite-web/graphite-api summarize spans the aligned grid:
            // buckets run from the interval-aligned start containing the first
            // grid slot through the interval-aligned end of the series end,
            // emitting null placeholders for empty and trailing buckets.
            let first = item.start - item.start.rem_euclid(interval);
            let end = item.end - item.end.rem_euclid(interval) + interval;
            let count = ((end - first) / interval) as usize;
            let mut buckets: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
            for (index, value) in item.values.iter().enumerate() {
                let Some(value) = value else {
                    continue;
                };
                let timestamp = item.start + index as i64 * item.step as i64;
                let bucket = timestamp.div_euclid(interval) * interval;
                if bucket >= first && bucket < end {
                    buckets.entry(bucket).or_default().push(*value);
                }
            }
            let mut values = Vec::with_capacity(count);
            for index in 0..count {
                let bucket = first + index as i64 * interval;
                let aggregated = match buckets.get(&bucket) {
                    Some(numbers) if !numbers.is_empty() => match func.as_str() {
                        "sum" => Some(numbers.iter().sum::<f64>()),
                        "avg" | "average" => {
                            Some(numbers.iter().sum::<f64>() / numbers.len() as f64)
                        }
                        "min" => Some(numbers.iter().copied().fold(f64::INFINITY, f64::min)),
                        "max" => Some(numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
                        "last" => Some(*numbers.last().expect("non-empty numbers")),
                        _ => unreachable!("validated aggregation"),
                    },
                    _ => None,
                };
                values.push(aggregated.filter(|value| value.is_finite()));
            }
            let name = format!(
                "summarize({}, \"{}\", \"{}\")",
                item.name, interval_raw, func_raw
            );
            let mut tags = item.tags;
            tags.insert("summarize".to_string(), interval_raw.clone());
            tags.insert("summarizeFunction".to_string(), func_raw.clone());
            output.push(Series::new(
                name.clone(),
                name,
                first,
                end,
                interval as u64,
                values,
                tags,
            ));
        }
        Ok(Value::Series(output))
    }

    fn eval_keep_last_value(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("keepLastValue", args, 1, 2)?;
        let series = self.eval_series_arg(&args[0], "keepLastValue", 0)?;
        let limit = if args.len() == 2 {
            let value = self.eval_number_arg(&args[1], "keepLastValue", 1)?;
            if !value.is_finite() || value < 0.0 {
                return Err("keepLastValue limit must be a non-negative number".into());
            }
            Some(value as usize)
        } else {
            None
        };
        let results = series
            .into_iter()
            .map(|item| {
                let mut last: Option<f64> = None;
                let mut gap = 0_usize;
                let values = item
                    .values
                    .iter()
                    .map(|value| match (*value, last) {
                        (Some(current), _) => {
                            last = Some(current);
                            gap = 0;
                            Some(current)
                        }
                        (None, Some(previous)) => {
                            gap += 1;
                            if limit.is_none_or(|maximum| gap <= maximum) {
                                Some(previous)
                            } else {
                                None
                            }
                        }
                        (None, None) => None,
                    })
                    .collect();
                let name = format!("keepLastValue({})", item.name);
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    item.tags,
                )
            })
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_transform_null(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("transformNull", args, 1, 3)?;
        let series = self.eval_series_arg(&args[0], "transformNull", 0)?;
        let default = if args.len() >= 2 {
            self.eval_number_arg(&args[1], "transformNull", 1)?
        } else {
            0.0
        };
        let results = series
            .into_iter()
            .map(|item| {
                let values = item
                    .values
                    .iter()
                    .map(|value| {
                        value.or(if default.is_finite() {
                            Some(default)
                        } else {
                            None
                        })
                    })
                    .collect();
                let name = format!("transformNull({},{})", item.name, format_g(default));
                let mut tags = item.tags;
                let tag_value = if args.len() >= 2 {
                    py_float(default)
                } else {
                    "0".to_string()
                };
                tags.insert("transformNull".to_string(), tag_value);
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    tags,
                )
            })
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_series_by_tag(&mut self, args: &[Expr]) -> Result<Value, String> {
        if args.is_empty() {
            return Err("seriesByTag requires at least one tag expression".into());
        }
        let mut predicates = Vec::with_capacity(args.len());
        for (index, arg) in args.iter().enumerate() {
            let expression = self.eval_string_arg(arg, "seriesByTag", index)?;
            if expression.contains("!=") || expression.contains("=~") {
                return Err(format!(
                    "unsupported seriesByTag operator in `{expression}`; only equality is supported"
                ));
            }
            let Some((key, value)) = expression.split_once('=') else {
                return Err(format!(
                    "invalid seriesByTag expression `{expression}`; expected key=value"
                ));
            };
            if key.is_empty() || value.is_empty() {
                return Err(format!(
                    "invalid seriesByTag expression `{expression}`; expected key=value"
                ));
            }
            predicates.push((key.to_string(), value.to_string()));
        }
        let entries = self.catalog.matching_tags(&predicates);
        if entries.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let path_expr = format!(
            "seriesByTag({})",
            args.iter().map(expr_preview).collect::<Vec<_>>().join(",")
        );
        self.load_series(&entries, &path_expr, None)
            .map(Value::Series)
    }

    fn eval_series_arg(
        &mut self,
        expr: &Expr,
        function: &str,
        index: usize,
    ) -> Result<Vec<Series>, String> {
        match self.eval_expr(expr)? {
            Value::Series(series) => Ok(series),
            _ => Err(format!(
                "{function} argument {} must evaluate to a series",
                index + 1
            )),
        }
    }

    fn eval_number_arg(
        &mut self,
        expr: &Expr,
        function: &str,
        index: usize,
    ) -> Result<f64, String> {
        match self.eval_expr(expr)? {
            Value::Number(value) => Ok(value),
            _ => Err(format!(
                "{function} argument {} must be a number",
                index + 1
            )),
        }
    }

    fn eval_string_arg(
        &mut self,
        expr: &Expr,
        function: &str,
        index: usize,
    ) -> Result<String, String> {
        match self.eval_expr(expr)? {
            Value::String(value) => Ok(value),
            _ => Err(format!(
                "{function} argument {} must be a quoted string",
                index + 1
            )),
        }
    }
}

fn expr_preview(expr: &Expr) -> String {
    match expr {
        Expr::Metric(value) | Expr::StringLit(value) => value.clone(),
        Expr::Number(value) => format_number(*value),
        Expr::Call { name, .. } => format!("{name}(...)"),
    }
}

enum WindowSpec {
    Points(f64),
    Duration(String),
}

#[derive(Clone, Copy)]
enum AggregateKind {
    Sum,
    Average,
    Max,
    Min,
}

fn aggregate_series(
    all_series: &[Series],
    kind: AggregateKind,
    canonical_name: &str,
) -> Result<Vec<Series>, String> {
    if all_series.is_empty() {
        return Ok(Vec::new());
    }
    let (start, end, step) = common_grid(all_series, canonical_name)?;
    let resampled: Vec<Vec<Option<f64>>> = all_series
        .iter()
        .map(|item| resample_values(item, start, end, step))
        .collect();
    let max_len = resampled.iter().map(Vec::len).max().unwrap_or(0);
    let mut values = Vec::with_capacity(max_len);
    for index in 0..max_len {
        let mut numbers = Vec::new();
        for series_values in &resampled {
            if let Some(Some(value)) = series_values.get(index) {
                numbers.push(*value);
            }
        }
        if numbers.is_empty() {
            values.push(None);
            continue;
        }
        let aggregated = match kind {
            AggregateKind::Sum => numbers.iter().sum(),
            AggregateKind::Average => numbers.iter().sum::<f64>() / numbers.len() as f64,
            AggregateKind::Max => numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            AggregateKind::Min => numbers.iter().copied().fold(f64::INFINITY, f64::min),
        };
        values.push(aggregated.is_finite().then_some(aggregated));
    }
    let references: Vec<&Series> = all_series.iter().collect();
    let name = format!(
        "{}Series({})",
        canonical_name.trim_end_matches("Series"),
        unique_path_expressions(&references).join(",")
    );
    let mut tags = BTreeMap::new();
    tags.insert("name".to_string(), name.clone());
    tags.insert(
        "aggregatedBy".to_string(),
        match kind {
            AggregateKind::Sum => "sum",
            AggregateKind::Average => "average",
            AggregateKind::Max => "max",
            AggregateKind::Min => "min",
        }
        .to_string(),
    );
    Ok(vec![Series::new(
        name.clone(),
        name,
        start,
        end,
        step,
        values,
        tags,
    )])
}

fn canonical_function(name: &str) -> Option<&'static str> {
    // Graphite's function registry is case-sensitive; only the documented
    // lowercase aliases are accepted in addition to canonical names.
    match name {
        "alias" => Some("alias"),
        "aliasByNode" => Some("aliasByNode"),
        "scale" => Some("scale"),
        "offset" => Some("offset"),
        "sumSeries" | "sum" => Some("sumSeries"),
        "averageSeries" | "average" | "avg" => Some("averageSeries"),
        "maxSeries" | "max" => Some("maxSeries"),
        "minSeries" | "min" => Some("minSeries"),
        "diffSeries" | "diff" => Some("diffSeries"),
        "derivative" => Some("derivative"),
        "nonNegativeDerivative" => Some("nonNegativeDerivative"),
        "divideSeries" => Some("divideSeries"),
        "movingAverage" => Some("movingAverage"),
        "summarize" => Some("summarize"),
        "keepLastValue" => Some("keepLastValue"),
        "transformNull" => Some("transformNull"),
        "seriesByTag" => Some("seriesByTag"),
        _ => None,
    }
}

fn require_arity(
    function: &str,
    args: &[Expr],
    minimum: usize,
    maximum: usize,
) -> Result<(), String> {
    if args.len() < minimum || args.len() > maximum {
        if minimum == maximum {
            Err(format!(
                "{function} expects {minimum} argument(s), got {}",
                args.len()
            ))
        } else {
            Err(format!(
                "{function} expects {minimum} to {maximum} arguments, got {}",
                args.len()
            ))
        }
    } else {
        Ok(())
    }
}

fn common_grid(series: &[Series], function: &str) -> Result<(i64, i64, u64), String> {
    let first = series
        .first()
        .ok_or_else(|| format!("{function} received no series"))?;
    let step = first.step;
    if series.iter().any(|item| item.step != step) {
        return Err(format!(
            "{function} received series with different step sizes"
        ));
    }
    let start = series
        .iter()
        .map(|item| item.start)
        .min()
        .unwrap_or(first.start);
    let end = series
        .iter()
        .map(|item| item.end)
        .max()
        .unwrap_or(first.end);
    Ok((start, end, step))
}

fn resample_values(series: &Series, start: i64, end: i64, step: u64) -> Vec<Option<f64>> {
    if series.start == start
        && series.end == end
        && series.step == step
        && series.values.len() == ((end - start) as u64 / step) as usize
    {
        return series.values.clone();
    }
    let mut points: Vec<(i64, f64)> = Vec::new();
    for (index, value) in series.values.iter().enumerate() {
        if let Some(value) = value {
            points.push((series.start + index as i64 * series.step as i64, *value));
        }
    }
    consolidate_into_grid(&points, start, end, step)
}

/// Format a number like Python's `%g` (six significant digits, used by
/// Graphite's `scale`, `offset`, and `transformNull` series names).
pub fn format_g(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf"
        } else {
            "inf"
        }
        .into();
    }
    if value == 0.0 {
        return if value.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let scientific = format!("{:.5e}", value);
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("scientific format always has an exponent");
    let exponent: i32 = exponent.parse().expect("scientific exponent is an integer");
    if (-4..6).contains(&exponent) {
        let decimals = (5 - exponent).max(0) as usize;
        let fixed = format!("{value:.decimals$}");
        if fixed.contains('.') {
            fixed
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_string()
        } else {
            fixed
        }
    } else {
        let mantissa = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.')
        } else {
            mantissa
        };
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs())
    }
}

/// Format like Python's `str(float)`, used by Graphite-web tag values for
/// functions that record their numeric argument (`scale`, `offset`,
/// `transformNull`).
fn py_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".into();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf"
        } else {
            "inf"
        }
        .into();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .into();
    }
    let abs = value.abs();
    if !(1e-4..1e16).contains(&abs) {
        let scientific = format!("{value:e}");
        if let Some((mantissa, exponent)) = scientific.split_once('e')
            && let Ok(exponent) = exponent.parse::<i32>()
        {
            return format!(
                "{mantissa}e{}{:02}",
                if exponent < 0 { '-' } else { '+' },
                exponent.unsigned_abs()
            );
        }
        return scientific;
    }
    let fixed = format!("{value}");
    if fixed.contains('.') {
        fixed
    } else {
        format!("{fixed}.0")
    }
}

pub fn format_number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    let raw = format!("{}", value);
    if raw.contains('.') && !raw.contains('e') && !raw.contains('E') {
        raw.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::PointRow;
    use crate::series::MetricMeta;
    use serde_json::Value as JsonValue;

    const BASE: i64 = 1_700_000_040;

    struct FixtureSource {
        metrics: Vec<MetricMeta>,
        points: Vec<PointRow>,
    }

    impl FixtureSource {
        fn from_points(points: Vec<(&str, i64, f64)>) -> Self {
            let mut by_metric: BTreeMap<String, Vec<PointRow>> = BTreeMap::new();
            for (metric, timestamp, value) in points {
                by_metric
                    .entry(metric.to_string())
                    .or_default()
                    .push(PointRow {
                        metric: metric.to_string(),
                        timestamp,
                        value,
                    });
            }
            let mut metrics = Vec::new();
            let mut all_points = Vec::new();
            for (name, rows) in by_metric {
                let min_ts = rows.iter().map(|row| row.timestamp).min().unwrap_or(0);
                let max_ts = rows.iter().map(|row| row.timestamp).max().unwrap_or(0);
                all_points.extend(rows);
                metrics.push(MetricMeta {
                    name,
                    min_ts,
                    max_ts,
                });
            }
            Self {
                metrics,
                points: all_points,
            }
        }

        fn from_golden_signals() -> Self {
            let signals: JsonValue =
                serde_json::from_str(include_str!("../../../fixtures/golden/signals.json"))
                    .expect("valid signals fixture");
            let step = signals["step_seconds"].as_i64().expect("step_seconds");
            let points_count = signals["points"].as_i64().expect("points");
            let mut rows = Vec::new();
            for metric in signals["metrics"].as_array().expect("metrics") {
                let name = metric["name"].as_str().expect("metric name");
                let values = metric["values"].as_array().expect("metric values");
                assert_eq!(values.len(), points_count as usize);
                for (index, value) in values.iter().enumerate() {
                    rows.push((
                        name,
                        BASE + index as i64 * step,
                        value.as_f64().expect("numeric fixture value"),
                    ));
                }
            }
            Self::from_points(rows)
        }
    }

    impl MetricSource for FixtureSource {
        fn metric_meta(&self) -> Result<Vec<MetricMeta>, String> {
            Ok(self.metrics.clone())
        }

        fn fetch_points(
            &self,
            names: &[String],
            start: i64,
            end: i64,
        ) -> Result<Vec<PointRow>, String> {
            Ok(self
                .points
                .iter()
                .filter(|point| {
                    names.contains(&point.metric)
                        && point.timestamp >= start
                        && point.timestamp < end
                })
                .cloned()
                .collect())
        }
    }

    fn evaluate_fixture(
        source: &FixtureSource,
        target: &str,
        window: Window,
    ) -> Result<Vec<Series>, String> {
        let metrics = ApiMetrics::new();
        let mut evaluator = Evaluator::new(source, &metrics);
        evaluator.evaluate(target, window)
    }

    #[test]
    fn formats_graphite_g_names() {
        let cases = [
            (0.0, "0"),
            (-0.0, "-0"),
            (2.0, "2"),
            (2.5, "2.5"),
            (-1.0, "-1"),
            (1_000_000.0, "1e+06"),
            (0.000_001, "1e-06"),
            (123_456_789.0, "1.23457e+08"),
            (100_000.0, "100000"),
            (999_999.0, "999999"),
            (1_000_000.5, "1e+06"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.234_567_89, "1.23457"),
            (-2.5, "-2.5"),
        ];
        for (value, expected) in cases {
            assert_eq!(format_g(value), expected, "{value}");
        }
    }

    #[test]
    fn parses_nested_calls_braces_and_escapes() {
        let target = "alias(sumSeries(golden.{counter,gauge}.*),'a\\'b')";
        let parsed = parse_target(target).expect("target parses");
        match parsed {
            Expr::Call { name, args } => {
                assert_eq!(name, "alias");
                assert_eq!(args.len(), 2);
                assert_eq!(args[1], Expr::StringLit("a'b".into()));
                match &args[0] {
                    Expr::Call { name, args } => {
                        assert_eq!(name, "sumSeries");
                        assert_eq!(args[0], Expr::Metric("golden.{counter,gauge}.*".into()));
                    }
                    other => panic!("unexpected second argument: {other:?}"),
                }
            }
            other => panic!("unexpected expression: {other:?}"),
        }
    }

    #[test]
    fn evaluates_the_golden_function_fixture() {
        let source = FixtureSource::from_golden_signals();
        let functions: JsonValue =
            serde_json::from_str(include_str!("../../../fixtures/golden/functions.json"))
                .expect("valid functions fixture");
        // The fixture stores 20 samples aligned at BASE..BASE+19*60. With
        // Graphite-web's `(from, until]` grid, querying from BASE-60 through
        // BASE+19*60 renders exactly those 20 timestamps.
        let window = Window {
            from: BASE - 60,
            until: BASE + 19 * 60,
            step: 60,
        };
        let cases = functions["functions"].as_array().expect("functions array");
        assert!(!cases.is_empty());
        for case in cases {
            let function_name = case["name"].as_str().expect("function name");
            let target = case["target"].as_str().expect("target");
            let expected_name = case["expected_name"].as_str().expect("expected name");
            let expected_values = case["expected_values"].as_array().expect("expected values");
            let series = evaluate_fixture(&source, target, window)
                .unwrap_or_else(|error| panic!("{function_name} ({target}) failed: {error}"));
            assert_eq!(series.len(), 1, "{function_name} series count");
            assert_eq!(series[0].name, expected_name, "{function_name} name");
            assert_eq!(series[0].start, BASE, "{function_name} start");
            assert_eq!(
                series[0].values.len(),
                expected_values.len(),
                "{function_name} length"
            );
            for (index, (actual, expected)) in series[0]
                .values
                .iter()
                .zip(expected_values.iter())
                .enumerate()
            {
                if expected.is_null() {
                    assert!(
                        actual.is_none(),
                        "{function_name} point {index}: expected null, got {actual:?}"
                    );
                } else {
                    let expected_number = expected.as_f64().expect("numeric expected value");
                    let actual_number = actual.unwrap_or_else(|| {
                        panic!("{function_name} point {index}: unexpected null")
                    });
                    assert!(
                        (actual_number - expected_number).abs() < 1e-9,
                        "{function_name} point {index}: expected {expected_number}, got {actual_number}"
                    );
                }
            }
        }
    }

    fn contract_source() -> FixtureSource {
        FixtureSource::from_points(vec![
            ("gold.function.a", BASE - 240, 11.0),
            ("gold.function.a", BASE - 180, 12.0),
            ("gold.function.a", BASE - 120, 13.0),
            ("gold.function.a", BASE - 60, 14.0),
            ("gold.function.b", BASE - 180, 21.0),
            ("gold.function.b", BASE - 120, 22.0),
            ("gold.function.b", BASE - 60, 23.0),
            ("gold.function.b", BASE, 24.0),
            ("gold.function.gauge", BASE - 180, 10.0),
            ("gold.function.gauge", BASE - 120, 20.0),
            ("gold.function.gauge", BASE - 60, 30.0),
            ("gold.function.gauge", BASE, 40.0),
            ("gold.function.gaps", BASE - 240, 10.0),
            ("gold.function.gaps", BASE - 120, 20.0),
            ("gold.function.gaps", BASE, 30.0),
            ("gold.function.counter", BASE - 240, 100.0),
            ("gold.function.counter", BASE - 180, 110.0),
            ("gold.function.counter", BASE - 120, 105.0),
            ("gold.function.counter", BASE - 60, 120.0),
            ("gold.function.counter", BASE, 130.0),
            ("gold.summarize.counter", BASE - 240, 100.0),
            ("gold.summarize.counter", BASE - 180, 110.0),
            ("gold.summarize.counter", BASE - 120, 105.0),
            ("gold.summarize.counter", BASE - 60, 120.0),
            ("gold.summarize.counter", BASE, 130.0),
            ("gold.moving.counter", BASE - 240, 100.0),
            ("gold.moving.counter", BASE - 180, 110.0),
            ("gold.moving.counter", BASE - 120, 105.0),
            ("gold.moving.counter", BASE - 60, 120.0),
            ("gold.moving.counter", BASE, 130.0),
            (
                "gold.tagged.cpu;region=us;host=web2;host=web1",
                BASE - 120,
                10.0,
            ),
            (
                "gold.tagged.cpu;region=us;host=web2;host=web1",
                BASE - 60,
                12.0,
            ),
            ("gold.tagged.cpu;region=us;host=web2", BASE - 120, 20.0),
            ("gold.tagged.cpu;region=us;host=web2", BASE - 60, 22.0),
            ("gold.tagged.invalid;host=web1;broken", BASE - 120, 99.0),
            ("gold.tagged.invalid;host=web1;broken", BASE - 60, 99.0),
        ])
    }

    fn assert_series(
        source: &FixtureSource,
        target: &str,
        window: Window,
        expected_name: &str,
        expected_start: i64,
        expected_step: u64,
        expected_values: &[Option<f64>],
    ) -> Series {
        let series = evaluate_fixture(source, target, window)
            .unwrap_or_else(|error| panic!("{target} failed: {error}"));
        assert_eq!(series.len(), 1, "{target} series count");
        let item = &series[0];
        assert_eq!(item.name, expected_name, "{target} name");
        assert_eq!(item.start, expected_start, "{target} start");
        assert_eq!(item.step, expected_step, "{target} step");
        assert_eq!(item.values.len(), expected_values.len(), "{target} length");
        for (index, (actual, expected)) in
            item.values.iter().zip(expected_values.iter()).enumerate()
        {
            match (actual, expected) {
                (None, None) => {}
                (Some(a), Some(e)) => assert!(
                    (a - e).abs() < 1e-9,
                    "{target} point {index}: expected {e}, got {a}"
                ),
                _ => panic!("{target} point {index}: expected {expected:?}, got {actual:?}"),
            }
        }
        series[0].clone()
    }

    fn contract_window(from: i64, until: i64) -> Window {
        Window {
            from,
            until,
            step: 60,
        }
    }

    #[test]
    fn evaluates_contract_combine_functions() {
        let source = contract_source();
        let window = contract_window(BASE - 240, BASE);
        let sum = assert_series(
            &source,
            "sumSeries(gold.function.a,gold.function.b)",
            window,
            "sumSeries(gold.function.a,gold.function.b)",
            BASE - 180,
            60,
            &[Some(33.0), Some(35.0), Some(37.0), Some(24.0)],
        );
        assert_eq!(sum.point_count(), 4);
        assert_series(
            &source,
            "averageSeries(gold.function.a,gold.function.b)",
            window,
            "averageSeries(gold.function.a,gold.function.b)",
            BASE - 180,
            60,
            &[Some(16.5), Some(17.5), Some(18.5), Some(24.0)],
        );
        assert_series(
            &source,
            "maxSeries(gold.function.a,gold.function.b)",
            window,
            "maxSeries(gold.function.a,gold.function.b)",
            BASE - 180,
            60,
            &[Some(21.0), Some(22.0), Some(23.0), Some(24.0)],
        );
        // Pinned Graphite oracle edge behavior: when the first operand is
        // absent and the second present, the present operand is returned.
        assert_series(
            &source,
            "diffSeries(gold.function.a,gold.function.b)",
            window,
            "diffSeries(gold.function.a,gold.function.b)",
            BASE - 180,
            60,
            &[Some(-9.0), Some(-9.0), Some(-9.0), Some(24.0)],
        );
    }

    #[test]
    fn evaluates_contract_transform_functions() {
        let source = contract_source();
        let window = contract_window(BASE - 240, BASE);
        assert_series(
            &source,
            "scale(gold.function.gauge,2)",
            window,
            "scale(gold.function.gauge,2)",
            BASE - 180,
            60,
            &[Some(20.0), Some(40.0), Some(60.0), Some(80.0)],
        );
        assert_series(
            &source,
            "offset(gold.function.gauge,5)",
            window,
            "offset(gold.function.gauge,5)",
            BASE - 180,
            60,
            &[Some(15.0), Some(25.0), Some(35.0), Some(45.0)],
        );
        assert_series(
            &source,
            "aliasByNode(gold.function.gauge,0)",
            window,
            "gold",
            BASE - 180,
            60,
            &[Some(10.0), Some(20.0), Some(30.0), Some(40.0)],
        );
        assert_series(
            &source,
            "aliasByNode(gold.function.gauge,1)",
            window,
            "function",
            BASE - 180,
            60,
            &[Some(10.0), Some(20.0), Some(30.0), Some(40.0)],
        );
    }

    #[test]
    fn evaluates_contract_gap_and_counter_functions() {
        let source = contract_source();
        let window = contract_window(BASE - 300, BASE);
        assert_series(
            &source,
            "keepLastValue(gold.function.gaps)",
            window,
            "keepLastValue(gold.function.gaps)",
            BASE - 240,
            60,
            &[Some(10.0), Some(10.0), Some(20.0), Some(20.0), Some(30.0)],
        );
        assert_series(
            &source,
            "transformNull(gold.function.gaps,-1)",
            window,
            "transformNull(gold.function.gaps,-1)",
            BASE - 240,
            60,
            &[Some(10.0), Some(-1.0), Some(20.0), Some(-1.0), Some(30.0)],
        );
        assert_series(
            &source,
            "nonNegativeDerivative(gold.function.counter)",
            window,
            "nonNegativeDerivative(gold.function.counter)",
            BASE - 240,
            60,
            &[None, Some(10.0), None, Some(15.0), Some(10.0)],
        );
    }

    #[test]
    fn evaluates_contract_summarize_and_moving_average() {
        let source = contract_source();
        let window = contract_window(BASE - 300, BASE);
        assert_series(
            &source,
            "summarize(gold.summarize.counter,\"2min\",\"sum\")",
            window,
            "summarize(gold.summarize.counter, \"2min\", \"sum\")",
            BASE - 240,
            120,
            &[Some(210.0), Some(225.0), Some(130.0)],
        );
        assert_series(
            &source,
            "movingAverage(gold.moving.counter,2)",
            window,
            "movingAverage(gold.moving.counter,2)",
            BASE - 240,
            60,
            &[
                Some(100.0),
                Some(105.0),
                Some(107.5),
                Some(112.5),
                Some(125.0),
            ],
        );
    }

    #[test]
    fn legacy_graphite_api_profile_lags_moving_average_one_step() {
        let source = contract_source();
        let window = contract_window(BASE - 300, BASE);
        let metrics = ApiMetrics::new();
        let mut evaluator = Evaluator::with_profile(&source, &metrics, ApiProfile::GraphiteApi);
        let series = evaluator
            .evaluate("movingAverage(gold.moving.counter,2)", window)
            .expect("legacy movingAverage");
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].name, "movingAverage(gold.moving.counter,2)");
        assert_eq!(series[0].start, BASE - 240);
        assert_eq!(series[0].step, 60);
        assert_eq!(
            series[0].values,
            vec![None, Some(100.0), Some(105.0), Some(107.5), Some(112.5)]
        );
    }

    #[test]
    fn moving_average_respects_x_files_factor() {
        let source = FixtureSource::from_golden_signals();
        let window = Window {
            from: BASE - 60,
            until: BASE + 19 * 60,
            step: 60,
        };
        let series = evaluate_fixture(&source, "movingAverage(golden.gauge.cpu,3,1)", window)
            .expect("movingAverage with xff=1");
        assert_eq!(series[0].start, BASE);
        assert_eq!(series[0].values[0], None);
        assert_eq!(series[0].values[1], None);
        assert_eq!(series[0].values[2], Some(22.0));
        assert_eq!(series[0].values[3], Some(24.0));
    }

    #[test]
    fn evaluates_contract_series_by_tag_and_canonical_names() {
        let source = contract_source();
        let window = contract_window(BASE - 180, BASE - 60);

        let matched = evaluate_fixture(
            &source,
            "seriesByTag('name=gold.tagged.cpu','host=web1')",
            window,
        )
        .expect("seriesByTag host=web1");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].name, "gold.tagged.cpu;host=web1;region=us");
        assert_eq!(matched[0].start, BASE - 120);
        assert_eq!(matched[0].values, vec![Some(10.0), Some(12.0)]);
        assert_eq!(
            matched[0].tags.get("name").map(String::as_str),
            Some("gold.tagged.cpu")
        );
        assert_eq!(
            matched[0].tags.get("host").map(String::as_str),
            Some("web1")
        );
        assert_eq!(
            matched[0].tags.get("region").map(String::as_str),
            Some("us")
        );

        let all = evaluate_fixture(&source, "seriesByTag('name=gold.tagged.cpu')", window)
            .expect("seriesByTag name only");
        assert_eq!(all.len(), 2);
        let host_web2 = all
            .iter()
            .find(|item| item.name == "gold.tagged.cpu;host=web2;region=us")
            .expect("host=web2 series");
        assert_eq!(host_web2.values, vec![Some(20.0), Some(22.0)]);

        let direct = evaluate_fixture(&source, "gold.tagged.cpu;host=web1;region=us", window)
            .expect("direct canonical tagged query");
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].name, "gold.tagged.cpu;host=web1;region=us");
        assert_eq!(direct[0].values, vec![Some(10.0), Some(12.0)]);

        let invalid = evaluate_fixture(&source, "seriesByTag('name=gold.tagged.invalid')", window)
            .expect("seriesByTag invalid");
        assert!(invalid.is_empty());
    }

    #[test]
    fn aligns_grid_with_leading_nulls_and_empty_windows() {
        let source = FixtureSource::from_points(vec![
            ("adv.full", BASE + 60, 1.0),
            ("adv.full", BASE + 120, 2.0),
            ("adv.full", BASE + 180, 3.0),
            ("adv.full", BASE + 240, 4.0),
            ("adv.gap", BASE + 180, 5.0),
            ("adv.gap", BASE + 240, 7.0),
        ]);
        let window = contract_window(BASE, BASE + 300);
        assert_series(
            &source,
            "adv.gap",
            window,
            "adv.gap",
            BASE + 60,
            60,
            &[None, None, Some(5.0), Some(7.0), None],
        );
        assert_series(
            &source,
            "keepLastValue(adv.gap)",
            window,
            "keepLastValue(adv.gap)",
            BASE + 60,
            60,
            &[None, None, Some(5.0), Some(7.0), Some(7.0)],
        );
        assert_series(
            &source,
            "transformNull(adv.gap,-1)",
            window,
            "transformNull(adv.gap,-1)",
            BASE + 60,
            60,
            &[Some(-1.0), Some(-1.0), Some(5.0), Some(7.0), Some(-1.0)],
        );

        // An existing series over a window with no stored samples renders the
        // aligned grid of nulls (here the oracle's single collapsed slot).
        let empty_window = contract_window(BASE + 240, BASE + 300);
        assert_series(
            &source,
            "adv.full",
            empty_window,
            "adv.full",
            BASE + 300,
            60,
            &[None],
        );
        assert_series(
            &source,
            "transformNull(adv.full,-1)",
            empty_window,
            "transformNull(adv.full,-1)",
            BASE + 300,
            60,
            &[Some(-1.0)],
        );
        assert_series(
            &source,
            "keepLastValue(adv.full)",
            empty_window,
            "keepLastValue(adv.full)",
            BASE + 300,
            60,
            &[None],
        );
        assert_series(
            &source,
            "summarize(adv.full,\"2min\",\"sum\")",
            empty_window,
            "summarize(adv.full, \"2min\", \"sum\")",
            BASE + 240,
            120,
            &[None, None],
        );
    }

    #[test]
    fn summarize_spans_the_aligned_grid_including_empty_buckets() {
        let source = FixtureSource::from_points(vec![
            ("adv.full", BASE + 60, 1.0),
            ("adv.full", BASE + 120, 2.0),
            ("adv.full", BASE + 180, 3.0),
            ("adv.full", BASE + 240, 4.0),
            ("adv.gap", BASE + 180, 5.0),
            ("adv.gap", BASE + 240, 7.0),
        ]);
        let window = contract_window(BASE, BASE + 300);
        assert_series(
            &source,
            "summarize(adv.full,\"2min\",\"sum\")",
            window,
            "summarize(adv.full, \"2min\", \"sum\")",
            BASE,
            120,
            &[Some(1.0), Some(5.0), Some(4.0), None],
        );
        assert_series(
            &source,
            "summarize(adv.gap,\"2min\",\"sum\")",
            window,
            "summarize(adv.gap, \"2min\", \"sum\")",
            BASE,
            120,
            &[None, Some(5.0), Some(7.0), None],
        );
        assert_series(
            &source,
            "summarize(adv.full,\"1min\",\"sum\")",
            window,
            "summarize(adv.full, \"1min\", \"sum\")",
            BASE + 60,
            60,
            &[Some(1.0), Some(2.0), Some(3.0), Some(4.0), None, None],
        );
    }

    #[test]
    fn moving_average_emits_leading_grid_nulls() {
        let source = FixtureSource::from_points(vec![
            ("adv.gap", BASE + 180, 5.0),
            ("adv.gap", BASE + 240, 7.0),
        ]);
        let window = contract_window(BASE, BASE + 300);
        assert_series(
            &source,
            "movingAverage(adv.gap,2)",
            window,
            "movingAverage(adv.gap,2)",
            BASE + 60,
            60,
            &[None, None, Some(5.0), Some(6.0), Some(7.0)],
        );
    }

    #[test]
    fn rejects_unsupported_functions_and_bad_arguments() {
        let source = contract_source();
        let window = contract_window(BASE - 300, BASE);
        let error = evaluate_fixture(&source, "madeUpFunction(gold.function.gauge)", window)
            .expect_err("unsupported function must fail");
        assert!(error.contains("unsupported Graphite function"));
        let error = evaluate_fixture(&source, "scale(gold.function.gauge)", window)
            .expect_err("wrong arity must fail");
        assert!(error.contains("expects 2 argument"));
    }
}
