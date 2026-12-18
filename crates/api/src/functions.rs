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
//! Evaluated series follow Graphite-web grid semantics (`(from, until]`, with
//! the grid starting at the first stored sample strictly after `from`).

use crate::config::ApiProfile;
use crate::consolidate::ConsolidationFunc;
use crate::metrics::ApiMetrics;
use crate::query::MetricSource;
use crate::series::{
    CatalogEntry, MetricCatalog, MetricMeta, Series, Window, consolidate_into_grid,
    grid_from_points, parse_duration, unique_path_expressions,
};
use regex::Regex;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Metric(String),
    StringLit(String),
    Number(f64),
    Bool(bool),
    Call { name: String, args: Vec<Expr> },
}

#[derive(Clone, Debug)]
pub enum Value {
    Series(Vec<Series>),
    Number(f64),
    String(String),
    Bool(bool),
}

/// Per-render evaluator that caches the metric catalog across targets.
pub struct Evaluator<'a> {
    source: &'a dyn MetricSource,
    metrics: &'a ApiMetrics,
    profile: ApiProfile,
    catalog: Option<MetricCatalog>,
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

    fn catalog(&mut self) -> Result<&MetricCatalog, String> {
        if self.catalog.is_none() {
            let metadata: Vec<MetricMeta> = self.source.metric_meta()?;
            self.catalog = Some(MetricCatalog::from_metadata(&metadata));
        }
        Ok(self.catalog.as_ref().expect("catalog loaded"))
    }

    /// Evaluate one Graphite `target` over `window`.
    pub fn evaluate(&mut self, target: &str, window: Window) -> Result<Vec<Series>, String> {
        let expr = parse_target(target)?;
        let catalog = self.catalog()?.clone();
        let mut context = EvalContext {
            source: self.source,
            metrics: self.metrics,
            profile: self.profile,
            catalog: &catalog,
            from: window.from,
            until: window.until,
            step: window.step,
        };
        match context.eval_expr(&expr)? {
            Value::Series(series) => Ok(series),
            Value::Number(_) | Value::String(_) | Value::Bool(_) => {
                Err("target did not evaluate to a time series".into())
            }
        }
    }

    /// Canonical metric catalog for discovery endpoints.
    pub fn metric_catalog(&mut self) -> Result<&MetricCatalog, String> {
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
                } else if token.eq_ignore_ascii_case("true") {
                    Ok(Expr::Bool(true))
                } else if token.eq_ignore_ascii_case("false") {
                    Ok(Expr::Bool(false))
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
                match escaped {
                    'n' => value.push('\n'),
                    'r' => value.push('\r'),
                    't' => value.push('\t'),
                    '\\' => value.push('\\'),
                    '\'' => value.push('\''),
                    '"' => value.push('"'),
                    other => {
                        // Preserve unknown escapes (for example regex
                        // backreferences such as ``\1``) verbatim.
                        value.push('\\');
                        value.push(other);
                    }
                }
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
        let entries = self.catalog.matching(pattern);
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        self.load_series(&entries, pattern)
    }

    fn load_series(
        &self,
        entries: &[&CatalogEntry],
        path_expr: &str,
    ) -> Result<Vec<Series>, String> {
        let mut raw_names: Vec<String> = Vec::new();
        for entry in entries {
            for raw in &entry.raw_names {
                if !raw_names.contains(raw) {
                    raw_names.push(raw.clone());
                }
            }
        }
        if raw_names.is_empty() {
            return Ok(Vec::new());
        }
        // `fetch_points` selects `start <= timestamp < end`; the Graphite
        // window is `from < timestamp <= until`.
        let fetch_start = self.from.saturating_add(1);
        let fetch_end = self.until.saturating_add(1);
        let rows = self
            .source
            .fetch_points(&raw_names, fetch_start, fetch_end)?;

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
            let Some(points) = grouped.get(&entry.canonical) else {
                continue;
            };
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
        Ok(result)
    }

    fn eval_expr(&mut self, expr: &Expr) -> Result<Value, String> {
        match expr {
            Expr::Metric(pattern) => self.fetch_series(pattern).map(Value::Series),
            Expr::StringLit(value) => Ok(Value::String(value.clone())),
            Expr::Number(value) => Ok(Value::Number(*value)),
            Expr::Bool(value) => Ok(Value::Bool(*value)),
            Expr::Call { name, args } => self.eval_call(name, args),
        }
    }

    fn eval_call(&mut self, name: &str, args: &[Expr]) -> Result<Value, String> {
        let lower = name.to_ascii_lowercase();
        let Some(canonical) = canonical_function(&lower) else {
            self.metrics.inc_function("other");
            return Err(format!("unsupported Graphite function `{name}`"));
        };
        self.metrics.inc_function(canonical);

        match canonical {
            "alias" => self.eval_alias(args),
            "aliasByNode" => self.eval_alias_by_node(args),
            "aliasSub" => self.eval_alias_sub(args),
            "aliasByMetric" => self.eval_alias_by_metric(args),
            "substr" => self.eval_substr(args),
            "scale" => self.eval_scale_or_offset(args, "scale"),
            "scaleToSeconds" => self.eval_scale_to_seconds(args),
            "offset" => self.eval_scale_or_offset(args, "offset"),
            "offsetToZero" => self.eval_offset_to_zero(args),
            "pow" => self.eval_pow(args),
            "squareRoot" => self.eval_square_root(args),
            "invert" => self.eval_invert(args),
            "absolute" => self.eval_absolute(args),
            "logarithm" => self.eval_logarithm(args),
            "round" => self.eval_round(args),
            "perSecond" => self.eval_per_second(args),
            "integral" => self.eval_integral(args),
            "delay" => self.eval_delay(args),
            "interpolate" => self.eval_interpolate(args),
            "changed" => self.eval_changed(args),
            "isNonNull" => self.eval_is_non_null(args),
            "cumulative" => self.eval_cumulative(args),
            "consolidateBy" => self.eval_consolidate_by(args),
            "sumSeries" => self.eval_aggregate(args, AggregateKind::Sum, "sumSeries"),
            "averageSeries" => self.eval_aggregate(args, AggregateKind::Average, "averageSeries"),
            "maxSeries" => self.eval_aggregate(args, AggregateKind::Max, "maxSeries"),
            "minSeries" => self.eval_aggregate(args, AggregateKind::Min, "minSeries"),
            "diffSeries" => self.eval_diff_series(args),
            "multiplySeries" => self.eval_combine_ext(args, AggFunc::Multiply, "multiplySeries"),
            "stddevSeries" => self.eval_combine_ext(args, AggFunc::StdDev, "stddevSeries"),
            "rangeOfSeries" => self.eval_combine_ext(args, AggFunc::Range, "rangeOfSeries"),
            "countSeries" => self.eval_count_series(args),
            "percentileOfSeries" => self.eval_percentile_of_series(args),
            "powSeries" => self.eval_pow_series(args),
            "asPercent" => self.eval_as_percent(args),
            "divideSeries" => self.eval_divide_series(args),
            "divideSeriesLists" => self.eval_divide_series_lists(args),
            "aggregate" => self.eval_aggregate_generic(args),
            "aggregateWithWildcards" => self.eval_aggregate_with_wildcards(args, None),
            "sumSeriesWithWildcards" => self.eval_aggregate_with_wildcards(args, Some("sum")),
            "averageSeriesWithWildcards" => {
                self.eval_aggregate_with_wildcards(args, Some("average"))
            }
            "multiplySeriesWithWildcards" => {
                self.eval_aggregate_with_wildcards(args, Some("multiply"))
            }
            "derivative" => self.eval_derivative(args),
            "nonNegativeDerivative" => self.eval_non_negative_derivative(args),
            "movingAverage" => self.eval_moving_average(args),
            "movingSum" => self.eval_moving_window(args, WindowAgg::Sum, "movingSum"),
            "movingMin" => self.eval_moving_window(args, WindowAgg::Min, "movingMin"),
            "movingMax" => self.eval_moving_window(args, WindowAgg::Max, "movingMax"),
            "movingMedian" => self.eval_moving_window(args, WindowAgg::Median, "movingMedian"),
            "summarize" => self.eval_summarize(args),
            "keepLastValue" => self.eval_keep_last_value(args),
            "transformNull" => self.eval_transform_null(args),
            "seriesByTag" => self.eval_series_by_tag(args),
            "filterSeries" => self.eval_filter_series(args),
            "maximumAbove" => self.eval_filter_named(args, AggFunc::Max, ">"),
            "minimumAbove" => self.eval_filter_named(args, AggFunc::Min, ">"),
            "maximumBelow" => self.eval_filter_named(args, AggFunc::Max, "<="),
            "minimumBelow" => self.eval_filter_named(args, AggFunc::Min, "<="),
            "currentAbove" => self.eval_filter_named(args, AggFunc::Last, ">"),
            "currentBelow" => self.eval_filter_named(args, AggFunc::Last, "<="),
            "averageAbove" => self.eval_filter_named(args, AggFunc::Average, ">"),
            "averageBelow" => self.eval_filter_named(args, AggFunc::Average, "<="),
            "highest" => self.eval_highest_lowest(args, true, "average"),
            "lowest" => self.eval_highest_lowest(args, false, "average"),
            "highestCurrent" => self.eval_highest_lowest(args, true, "current"),
            "highestMax" => self.eval_highest_lowest(args, true, "max"),
            "highestAverage" => self.eval_highest_lowest(args, true, "average"),
            "lowestCurrent" => self.eval_highest_lowest(args, false, "current"),
            "lowestAverage" => self.eval_highest_lowest(args, false, "average"),
            "sortBy" => self.eval_sort_by(args),
            "sortByName" => self.eval_sort_by_name(args),
            "sortByTotal" => self.eval_sort_by_fixed(args, AggFunc::Sum, true),
            "sortByMaxima" => self.eval_sort_by_fixed(args, AggFunc::Max, true),
            "sortByMinima" => self.eval_sort_by_fixed(args, AggFunc::Min, false),
            "mostDeviant" => self.eval_most_deviant(args),
            "nPercentile" => self.eval_n_percentile(args),
            "removeAboveValue" => self.eval_remove_value(args, true),
            "removeBelowValue" => self.eval_remove_value(args, false),
            "removeAbovePercentile" => self.eval_remove_percentile(args, true),
            "removeBelowPercentile" => self.eval_remove_percentile(args, false),
            "exclude" => self.eval_exclude_or_grep(args, false),
            "grep" => self.eval_exclude_or_grep(args, true),
            "limit" => self.eval_limit(args),
            "fallbackSeries" => self.eval_fallback_series(args),
            "removeEmptySeries" => self.eval_remove_empty_series(args),
            "group" => self.eval_group(args),
            "groupByNode" => self.eval_group_by_node(args),
            "groupByNodes" => self.eval_group_by_nodes(args),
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
            item.name = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_scale_or_offset(&mut self, args: &[Expr], function: &str) -> Result<Value, String> {
        require_arity(function, args, 2, 2)?;
        let mut series = self.eval_series_arg(&args[0], function, 0)?;
        let factor = self.eval_number_arg(&args[1], function, 1)?;
        for item in &mut series {
            let new_name = format!("{}({},{})", function, item.name, format_number(factor));
            item.name = new_name.clone();
            item.path_expr = new_name;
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
        Ok(Value::Series(vec![Series::new(
            name.clone(),
            name,
            start,
            end,
            step,
            values,
            BTreeMap::new(),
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
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation)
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
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation)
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
                Ok(Series::new(
                    name.clone(),
                    name,
                    start,
                    end,
                    step,
                    values,
                    BTreeMap::new(),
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
            Value::Series(_) | Value::Bool(_) => {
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
        let (window_points, preview_seconds, window_label) = match window_spec {
            WindowSpec::Points(value) => {
                if !value.is_finite() || value <= 0.0 {
                    return Err("movingAverage window must be greater than zero".into());
                }
                let points = value.trunc() as usize;
                if points == 0 {
                    return Err("movingAverage window must be at least one point".into());
                }
                (points, points as i64 * step_i, format_number(value))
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
            // The output grid starts at the first in-window sample (strictly
            // after the requested `from`) and continues through `until`.
            let mut out_start: Option<i64> = None;
            for index in 0..item.values.len() {
                let timestamp = item.start + index as i64 * step_i;
                if timestamp > original_from && item.values[index].is_some() {
                    out_start = Some(timestamp);
                    break;
                }
            }
            let Some(out_start) = out_start else {
                continue;
            };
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
            output.push(
                Series::new(
                    name.clone(),
                    name,
                    out_start,
                    out_start + point_count as i64 * step_i,
                    step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation),
            );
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
            let mut buckets: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
            for (index, value) in item.values.iter().enumerate() {
                let Some(value) = value else {
                    continue;
                };
                let timestamp = item.start + index as i64 * item.step as i64;
                let bucket = timestamp.div_euclid(interval) * interval;
                buckets.entry(bucket).or_default().push(*value);
            }
            if buckets.is_empty() {
                continue;
            }
            let first = *buckets.keys().next().expect("non-empty buckets");
            let last = *buckets.keys().next_back().expect("non-empty buckets");
            let count = ((last - first) / interval) as usize + 1;
            let mut values = vec![None; count];
            for (bucket, numbers) in buckets {
                let index = ((bucket - first) / interval) as usize;
                let aggregated = match func.as_str() {
                    "sum" => numbers.iter().sum::<f64>(),
                    "avg" | "average" => numbers.iter().sum::<f64>() / numbers.len() as f64,
                    "min" => numbers.iter().copied().fold(f64::INFINITY, f64::min),
                    "max" => numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    "last" => *numbers.last().expect("non-empty numbers"),
                    _ => unreachable!("validated aggregation"),
                };
                values[index] = aggregated.is_finite().then_some(aggregated);
            }
            let name = format!(
                "summarize({}, \"{}\", \"{}\")",
                item.name, interval_raw, func_raw
            );
            output.push(
                Series::new(
                    name.clone(),
                    name,
                    first,
                    first + count as i64 * interval,
                    interval as u64,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation),
            );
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
                .with_consolidation(item.consolidation)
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
        let reference_series = if args.len() == 3 {
            Some(self.eval_series_arg(&args[2], "transformNull", 2)?)
        } else {
            None
        };
        let defaults: Option<Vec<Option<f64>>> = match &reference_series {
            Some(reference) if !reference.is_empty() => {
                let max_len = reference
                    .iter()
                    .map(|item| item.values.len())
                    .max()
                    .unwrap_or(0);
                let mut defaults = Vec::with_capacity(max_len);
                for index in 0..max_len {
                    let present = reference
                        .iter()
                        .any(|item| item.values.get(index).copied().flatten().is_some());
                    defaults.push(if present && default.is_finite() {
                        Some(default)
                    } else {
                        None
                    });
                }
                Some(defaults)
            }
            _ => None,
        };
        let results = series
            .into_iter()
            .map(|item| {
                let values: Vec<Option<f64>> = if let Some(defaults) = &defaults {
                    let len = item.values.len().max(defaults.len());
                    (0..len)
                        .map(|index| {
                            let value = item.values.get(index).copied().flatten();
                            let replacement = defaults.get(index).copied().flatten();
                            value.or(replacement)
                        })
                        .collect()
                } else {
                    item.values
                        .iter()
                        .map(|value| {
                            value.or(if default.is_finite() {
                                Some(default)
                            } else {
                                None
                            })
                        })
                        .collect()
                };
                let name = if reference_series
                    .as_ref()
                    .is_some_and(|reference| !reference.is_empty())
                {
                    format!(
                        "transformNull({},{},referenceSeries)",
                        item.name,
                        format_number(default)
                    )
                } else {
                    format!("transformNull({},{})", item.name, format_number(default))
                };
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation)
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
        self.load_series(&entries, &path_expr).map(Value::Series)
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

    fn eval_alias_sub(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("aliasSub", args, 3, 3)?;
        let mut series = self.eval_series_arg(&args[0], "aliasSub", 0)?;
        let search = self.eval_string_arg(&args[1], "aliasSub", 1)?;
        let replace = self.eval_string_arg(&args[2], "aliasSub", 2)?;
        let pattern = Regex::new(&search)
            .map_err(|error| format!("aliasSub invalid regular expression: {error}"))?;
        let replacement = python_replacement_to_rust(&replace);
        for item in &mut series {
            item.name = pattern
                .replace_all(&item.name, replacement.as_str())
                .into_owned();
        }
        Ok(Value::Series(series))
    }

    fn eval_alias_by_metric(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("aliasByMetric", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "aliasByMetric", 0)?;
        substr_series(&mut series, -1, 0);
        Ok(Value::Series(series))
    }

    fn eval_substr(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("substr", args, 2, 3)?;
        let mut series = self.eval_series_arg(&args[0], "substr", 0)?;
        let start = self.eval_integer_arg(&args[1], "substr", 1)?;
        let stop = if args.len() == 3 {
            self.eval_integer_arg(&args[2], "substr", 2)?
        } else {
            0
        };
        substr_series(&mut series, start, stop);
        Ok(Value::Series(series))
    }

    fn eval_scale_to_seconds(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("scaleToSeconds", args, 2, 2)?;
        let mut series = self.eval_series_arg(&args[0], "scaleToSeconds", 0)?;
        let seconds = self.eval_number_arg(&args[1], "scaleToSeconds", 1)?;
        let seconds_int = seconds as i64;
        for item in &mut series {
            let factor = seconds / item.step as f64;
            for value in &mut item.values {
                if let Some(current) = *value {
                    *value = round_to(current * factor, 6).filter(|v| v.is_finite());
                }
            }
            let new_name = format!("scaleToSeconds({},{})", item.name, seconds_int);
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_offset_to_zero(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("offsetToZero", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "offsetToZero", 0)?;
        for item in &mut series {
            let minimum =
                item.values
                    .iter()
                    .filter_map(|value| *value)
                    .fold(None::<f64>, |acc, value| {
                        Some(match acc {
                            Some(current) if current <= value => current,
                            Some(current) => current.min(value),
                            None => value,
                        })
                    });
            if let Some(minimum) = minimum {
                for value in &mut item.values {
                    if let Some(current) = *value {
                        let updated = current - minimum;
                        *value = if updated.is_finite() {
                            Some(updated)
                        } else {
                            None
                        };
                    }
                }
            }
            let new_name = format!("offsetToZero({})", item.name);
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_pow(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("pow", args, 2, 2)?;
        let mut series = self.eval_series_arg(&args[0], "pow", 0)?;
        let factor = self.eval_number_arg(&args[1], "pow", 1)?;
        for item in &mut series {
            for value in &mut item.values {
                if let Some(current) = *value {
                    *value = safe_pow(current, factor);
                }
            }
            let new_name = format!("pow({},{})", item.name, format_number(factor));
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_square_root(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("squareRoot", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "squareRoot", 0)?;
        for item in &mut series {
            for value in &mut item.values {
                if let Some(current) = *value {
                    *value = safe_pow(current, 0.5);
                }
            }
            let new_name = format!("squareRoot({})", item.name);
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_invert(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("invert", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "invert", 0)?;
        for item in &mut series {
            for value in &mut item.values {
                if let Some(current) = *value {
                    *value = safe_pow(current, -1.0);
                }
            }
            let new_name = format!("invert({})", item.name);
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_absolute(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("absolute", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "absolute", 0)?;
        for item in &mut series {
            for value in &mut item.values {
                if let Some(current) = *value {
                    *value = Some(current.abs());
                }
            }
            let new_name = format!("absolute({})", item.name);
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_logarithm(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("logarithm", args, 1, 2)?;
        let mut series = self.eval_series_arg(&args[0], "logarithm", 0)?;
        let base = if args.len() == 2 {
            self.eval_number_arg(&args[1], "logarithm", 1)?
        } else {
            10.0
        };
        if !base.is_finite() || base <= 0.0 || base == 1.0 {
            return Err("logarithm base must be greater than 0 and not 1".into());
        }
        for item in &mut series {
            for value in &mut item.values {
                if let Some(current) = *value {
                    *value = if current > 0.0 {
                        let result = current.ln() / base.ln();
                        result.is_finite().then_some(result)
                    } else {
                        None
                    };
                }
            }
            let new_name = format!("log({}, {})", item.name, format_number(base));
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_round(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("round", args, 1, 2)?;
        let mut series = self.eval_series_arg(&args[0], "round", 0)?;
        let precision = if args.len() == 2 {
            Some(self.eval_integer_arg(&args[1], "round", 1)?)
        } else {
            None
        };
        for item in &mut series {
            let digits = precision.unwrap_or(0);
            for value in &mut item.values {
                if let Some(current) = *value {
                    *value = round_decimals(current, digits).filter(|v| v.is_finite());
                }
            }
            let new_name = match precision {
                Some(digits) => format!("round({},{})", item.name, digits),
                None => format!("round({})", item.name),
            };
            item.name = new_name.clone();
            item.path_expr = new_name;
        }
        Ok(Value::Series(series))
    }

    fn eval_per_second(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("perSecond", args, 1, 3)?;
        let series = self.eval_series_arg(&args[0], "perSecond", 0)?;
        let max_value = if args.len() >= 2 {
            Some(self.eval_number_arg(&args[1], "perSecond", 1)?)
        } else {
            None
        };
        let min_value = if args.len() >= 3 {
            Some(self.eval_number_arg(&args[2], "perSecond", 2)?)
        } else {
            None
        };
        let results = series
            .into_iter()
            .map(|item| {
                let step = item.step as f64;
                let mut previous: Option<f64> = None;
                let mut values = Vec::with_capacity(item.values.len());
                for current in &item.values {
                    let (delta, next_prev) =
                        non_negative_delta(*current, previous, max_value, min_value);
                    previous = next_prev;
                    values.push(delta.and_then(|value| round_to(value / step, 6)));
                }
                let name = format!("perSecond({})", item.name);
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation)
            })
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_integral(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("integral", args, 1, 1)?;
        let series = self.eval_series_arg(&args[0], "integral", 0)?;
        let results = series
            .into_iter()
            .map(|item| {
                let mut current = 0.0_f64;
                let values = item
                    .values
                    .iter()
                    .map(|value| match *value {
                        None => None,
                        Some(value) => {
                            current += value;
                            current.is_finite().then_some(current)
                        }
                    })
                    .collect();
                let name = format!("integral({})", item.name);
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation)
            })
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_delay(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("delay", args, 2, 2)?;
        let series = self.eval_series_arg(&args[0], "delay", 0)?;
        let steps = self.eval_integer_arg(&args[1], "delay", 1)?;
        let results = series
            .into_iter()
            .map(|item| {
                let len = item.values.len();
                let values = if steps < 0 {
                    let count = (-steps) as usize;
                    let mut out = if count >= len {
                        Vec::new()
                    } else {
                        item.values[count..].to_vec()
                    };
                    let pad = count.min(len);
                    out.extend(std::iter::repeat_n(None, pad));
                    out
                } else if steps == 0 {
                    // Matches graphite-web's `series[:-0]` slicing result.
                    Vec::new()
                } else {
                    let pad = (steps as usize).min(len);
                    let keep = len.saturating_sub(steps as usize);
                    let mut out = vec![None; pad];
                    out.extend_from_slice(&item.values[..keep]);
                    out
                };
                let name = format!("delay({},{})", item.name, steps);
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation)
            })
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_interpolate(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("interpolate", args, 1, 2)?;
        let mut series = self.eval_series_arg(&args[0], "interpolate", 0)?;
        let limit = if args.len() == 2 {
            self.eval_number_arg(&args[1], "interpolate", 1)?
        } else {
            f64::INFINITY
        };
        for item in &mut series {
            let mut consecutive_nones = 0_usize;
            for index in 1..item.values.len() {
                let value = item.values[index];
                match value {
                    None => consecutive_nones += 1,
                    Some(_) => {
                        if consecutive_nones == 0 {
                            continue;
                        }
                        let previous_index = index.saturating_sub(consecutive_nones + 1);
                        let Some(previous) = item.values.get(previous_index).copied().flatten()
                        else {
                            consecutive_nones = 0;
                            continue;
                        };
                        if (consecutive_nones as f64) <= limit {
                            let current = value.expect("present");
                            let gap = consecutive_nones + 1;
                            for offset in 1..=consecutive_nones {
                                let target = previous_index + offset;
                                let interpolated =
                                    previous + (offset as f64) * (current - previous) / gap as f64;
                                if let Some(slot) = item.values.get_mut(target) {
                                    *slot = interpolated.is_finite().then_some(interpolated);
                                }
                            }
                        }
                        consecutive_nones = 0;
                    }
                }
            }
            let name = format!("interpolate({})", item.name);
            item.name = name.clone();
            item.path_expr = name;
        }
        Ok(Value::Series(series))
    }

    fn eval_changed(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("changed", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "changed", 0)?;
        for item in &mut series {
            let mut previous: Option<f64> = None;
            for value in &mut item.values {
                let current = *value;
                let out = if previous.is_none() {
                    previous = current;
                    0.0
                } else if let Some(current) = current
                    && previous != Some(current)
                {
                    previous = Some(current);
                    1.0
                } else {
                    0.0
                };
                *value = Some(out);
            }
            let name = format!("changed({})", item.name);
            item.name = name.clone();
            item.path_expr = name;
        }
        Ok(Value::Series(series))
    }

    fn eval_is_non_null(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("isNonNull", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "isNonNull", 0)?;
        for item in &mut series {
            for value in &mut item.values {
                *value = Some(if value.is_some() { 1.0 } else { 0.0 });
            }
            let name = format!("isNonNull({})", item.name);
            item.name = name.clone();
            item.path_expr = name;
        }
        Ok(Value::Series(series))
    }

    fn eval_consolidate_by(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("consolidateBy", args, 2, 2)?;
        let mut series = self.eval_series_arg(&args[0], "consolidateBy", 0)?;
        let raw = self.eval_string_arg(&args[1], "consolidateBy", 1)?;
        let func = ConsolidationFunc::parse(&raw).ok_or_else(|| {
            format!("invalid consolidation function `{raw}`; supported: sum, average, avg, avg_zero, min, max, first, last")
        })?;
        for item in &mut series {
            item.consolidation = func;
            let name = format!("consolidateBy({},\"{}\")", item.name, raw);
            item.name = name.clone();
            item.path_expr = name;
        }
        Ok(Value::Series(series))
    }

    fn eval_cumulative(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("cumulative", args, 1, 1)?;
        let mut series = self.eval_series_arg(&args[0], "cumulative", 0)?;
        for item in &mut series {
            item.consolidation = ConsolidationFunc::Sum;
            let name = format!("consolidateBy({},\"sum\")", item.name);
            item.name = name.clone();
            item.path_expr = name;
        }
        Ok(Value::Series(series))
    }

    fn eval_moving_window(
        &mut self,
        args: &[Expr],
        kind: WindowAgg,
        canonical: &str,
    ) -> Result<Value, String> {
        require_arity(canonical, args, 2, 3)?;
        let window_spec = match self.eval_expr(&args[1])? {
            Value::Number(value) => WindowSpec::Points(value),
            Value::String(value) => WindowSpec::Duration(value),
            Value::Series(_) | Value::Bool(_) => {
                return Err(format!(
                    "{canonical} window argument must be a number or duration string"
                ));
            }
        };
        let x_files_factor = if args.len() == 3 {
            let value = self.eval_number_arg(&args[2], canonical, 2)?;
            if !(0.0..=1.0).contains(&value) {
                return Err(format!("{canonical} xFilesFactor must be between 0 and 1"));
            }
            value
        } else {
            0.0
        };
        let step = self.step;
        let step_i = step as i64;
        let (window_points, preview_seconds, window_label) = match window_spec {
            WindowSpec::Points(value) => {
                if !value.is_finite() || value <= 0.0 {
                    return Err(format!("{canonical} window must be greater than zero"));
                }
                let points = value.trunc() as usize;
                if points == 0 {
                    return Err(format!("{canonical} window must be at least one point"));
                }
                (points, points as i64 * step_i, format_number(value))
            }
            WindowSpec::Duration(value) => {
                let seconds = parse_duration(&value)
                    .ok_or_else(|| format!("invalid {canonical} duration: {value}"))?;
                if seconds <= 0 {
                    return Err(format!("{canonical} duration must be greater than zero"));
                }
                let points = (seconds / step_i).max(1) as usize;
                (
                    points,
                    points as i64 * step_i,
                    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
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
                _ => {
                    return Err(format!(
                        "{canonical} first argument must evaluate to a series"
                    ));
                }
            }
        };
        let mut output = Vec::with_capacity(preview_series.len());
        for item in preview_series {
            let mut out_start: Option<i64> = None;
            for index in 0..item.values.len() {
                let timestamp = item.start + index as i64 * step_i;
                if timestamp > original_from && item.values[index].is_some() {
                    out_start = Some(timestamp);
                    break;
                }
            }
            let Some(out_start) = out_start else {
                continue;
            };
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
                let passes = !non_null.is_empty()
                    && (non_null.len() as f64 / window_points as f64) >= x_files_factor;
                let value = if passes {
                    window_aggregate(kind, &non_null).filter(|v| v.is_finite())
                } else {
                    None
                };
                values.push(value);
            }
            let name = format!("{canonical}({},{})", item.name, window_label);
            output.push(
                Series::new(
                    name.clone(),
                    name,
                    out_start,
                    out_start + point_count as i64 * step_i,
                    step,
                    values,
                    item.tags,
                )
                .with_consolidation(item.consolidation),
            );
        }
        Ok(Value::Series(output))
    }

    fn eval_integer_arg(
        &mut self,
        expr: &Expr,
        function: &str,
        index: usize,
    ) -> Result<i64, String> {
        let value = self.eval_number_arg(expr, function, index)?;
        if value.fract() != 0.0 || !value.is_finite() {
            return Err(format!(
                "{function} argument {} must be an integer",
                index + 1
            ));
        }
        Ok(value as i64)
    }

    fn eval_name_arg(&self, expr: &Expr, function: &str, index: usize) -> Result<String, String> {
        match expr {
            Expr::StringLit(value) | Expr::Metric(value) => Ok(value.clone()),
            _ => Err(format!(
                "{function} argument {} must be a name string",
                index + 1
            )),
        }
    }

    fn eval_bool_arg(&mut self, expr: &Expr, function: &str, index: usize) -> Result<bool, String> {
        match expr {
            Expr::Bool(value) => Ok(*value),
            Expr::Number(value) if *value == 0.0 => Ok(false),
            Expr::Number(value) if *value == 1.0 => Ok(true),
            Expr::StringLit(value) | Expr::Metric(value) => {
                match value.to_ascii_lowercase().as_str() {
                    "true" | "1" => Ok(true),
                    "false" | "0" => Ok(false),
                    _ => Err(format!(
                        "{function} argument {} must be a boolean",
                        index + 1
                    )),
                }
            }
            _ => Err(format!(
                "{function} argument {} must be a boolean",
                index + 1
            )),
        }
    }

    fn eval_combine_ext(
        &mut self,
        args: &[Expr],
        agg: AggFunc,
        canonical: &str,
    ) -> Result<Value, String> {
        if args.is_empty() {
            return Err(format!("{canonical} requires at least one series argument"));
        }
        let mut all_series = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            all_series.extend(self.eval_series_arg(arg, canonical, index)?);
        }
        if all_series.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        if canonical == "multiplySeries" && args.len() == 1 && all_series.len() == 1 {
            return Ok(Value::Series(all_series));
        }
        combine_aggregate_series(&all_series, agg, canonical).map(Value::Series)
    }

    fn eval_count_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        if args.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let mut all_series = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            all_series.extend(self.eval_series_arg(arg, "countSeries", index)?);
        }
        if all_series.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let (start, end, step) = common_grid(&all_series, "countSeries")?;
        let max_len = all_series
            .iter()
            .map(|series| resample_values(series, start, end, step).len())
            .max()
            .unwrap_or(0);
        let values = vec![Some(all_series.len() as f64); max_len];
        let references: Vec<&Series> = all_series.iter().collect();
        let name = format!(
            "countSeries({})",
            unique_path_expressions(&references).join(",")
        );
        Ok(Value::Series(vec![Series::new(
            name.clone(),
            name,
            start,
            end,
            step,
            values,
            BTreeMap::new(),
        )]))
    }

    fn eval_percentile_of_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("percentileOfSeries", args, 2, 3)?;
        let series_list = self.eval_series_arg(&args[0], "percentileOfSeries", 0)?;
        let n = self.eval_number_arg(&args[1], "percentileOfSeries", 1)?;
        if !n.is_finite() || n <= 0.0 {
            return Err("The requested percent is required to be greater than 0".into());
        }
        let interpolate = if args.len() == 3 {
            self.eval_bool_arg(&args[2], "percentileOfSeries", 2)?
        } else {
            false
        };
        if series_list.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let name = format!(
            "percentileOfSeries({},{})",
            series_list[0].path_expr,
            format_number(n)
        );
        let (start, end, step) = common_grid(&series_list, "percentileOfSeries")?;
        let resampled: Vec<Vec<Option<f64>>> = series_list
            .iter()
            .map(|series| resample_values(series, start, end, step))
            .collect();
        let max_len = resampled.iter().map(Vec::len).max().unwrap_or(0);
        let mut values = Vec::with_capacity(max_len);
        for index in 0..max_len {
            let row: Vec<Option<f64>> = resampled
                .iter()
                .map(|series| series.get(index).copied().flatten())
                .collect();
            values.push(get_percentile(&row, n, interpolate));
        }
        Ok(Value::Series(vec![Series::new(
            name.clone(),
            name,
            start,
            end,
            step,
            values,
            BTreeMap::new(),
        )]))
    }

    fn eval_pow_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        if args.is_empty() {
            return Err("powSeries requires at least one series argument".into());
        }
        let mut all_series = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            all_series.extend(self.eval_series_arg(arg, "powSeries", index)?);
        }
        if all_series.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let (start, end, step) = common_grid(&all_series, "powSeries")?;
        let resampled: Vec<Vec<Option<f64>>> = all_series
            .iter()
            .map(|series| resample_values(series, start, end, step))
            .collect();
        let max_len = resampled.iter().map(Vec::len).max().unwrap_or(0);
        let mut values = Vec::with_capacity(max_len);
        for index in 0..max_len {
            let mut accumulator: Option<f64> = None;
            for (series_index, series_values) in resampled.iter().enumerate() {
                let element = series_values.get(index).copied().flatten();
                if series_index == 0 {
                    accumulator = element;
                } else {
                    accumulator = match (accumulator, element) {
                        (Some(base), Some(exponent)) => safe_pow(base, exponent),
                        _ => None,
                    };
                }
            }
            values.push(accumulator);
        }
        let name = format!(
            "powSeries({})",
            all_series
                .iter()
                .map(|series| series.name.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
        Ok(Value::Series(vec![Series::new(
            name.clone(),
            name,
            start,
            end,
            step,
            values,
            BTreeMap::new(),
        )]))
    }

    fn eval_as_percent(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("asPercent", args, 1, 2)?;
        let series_list = self.eval_series_arg(&args[0], "asPercent", 0)?;
        if series_list.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let total_value = if args.len() == 2 {
            Some(self.eval_expr(&args[1])?)
        } else {
            None
        };
        let mut results: Vec<Series> = Vec::new();
        match total_value {
            None => {
                let max_len = series_list
                    .iter()
                    .map(|series| series.values.len())
                    .max()
                    .unwrap_or(0);
                let mut total_values = Vec::with_capacity(max_len);
                for index in 0..max_len {
                    let row: Vec<Option<f64>> = series_list
                        .iter()
                        .map(|series| series.values.get(index).copied().flatten())
                        .collect();
                    total_values.push(sum_values(&row));
                }
                let references: Vec<&Series> = series_list.iter().collect();
                let total_text = format!(
                    "sumSeries({})",
                    unique_path_expressions(&references).join(",")
                );
                for series in &series_list {
                    let len = series.values.len().max(total_values.len());
                    let mut values = Vec::with_capacity(len);
                    for index in 0..len {
                        let value = series.values.get(index).copied().flatten();
                        let total = total_values.get(index).copied().flatten();
                        values.push(percent_value(value, total));
                    }
                    let name = format!("asPercent({},{})", series.name, total_text);
                    results.push(Series::new(
                        name.clone(),
                        name,
                        series.start,
                        series.end,
                        series.step,
                        values,
                        BTreeMap::new(),
                    ));
                }
            }
            Some(Value::Number(total)) => {
                let total_values = vec![Some(total); series_list[0].values.len()];
                let total_text = format_number(total);
                for series in &series_list {
                    let len = series.values.len().max(total_values.len());
                    let mut values = Vec::with_capacity(len);
                    for index in 0..len {
                        let value = series.values.get(index).copied().flatten();
                        let total = total_values.get(index).copied().flatten();
                        values.push(percent_value(value, total));
                    }
                    let name = format!("asPercent({},{})", series.name, total_text);
                    results.push(Series::new(
                        name.clone(),
                        name,
                        series.start,
                        series.end,
                        series.step,
                        values,
                        BTreeMap::new(),
                    ));
                }
            }
            Some(Value::Series(total_series)) => {
                if total_series.len() == 1 {
                    let total_series = &total_series[0];
                    let total_values = &total_series.values;
                    let total_text = total_series.name.clone();
                    for series in &series_list {
                        let len = series.values.len().max(total_values.len());
                        let mut values = Vec::with_capacity(len);
                        for index in 0..len {
                            let value = series.values.get(index).copied().flatten();
                            let total = total_values.get(index).copied().flatten();
                            values.push(percent_value(value, total));
                        }
                        let name = format!("asPercent({},{})", series.name, total_text);
                        results.push(Series::new(
                            name.clone(),
                            name,
                            series.start,
                            series.end,
                            series.step,
                            values,
                            BTreeMap::new(),
                        ));
                    }
                } else if total_series.len() == series_list.len() {
                    let mut left = series_list.clone();
                    let mut right = total_series;
                    left.sort_by(|a, b| a.name.cmp(&b.name));
                    right.sort_by(|a, b| a.name.cmp(&b.name));
                    for (series1, series2) in left.iter().zip(right.iter()) {
                        let (start, end, step) =
                            common_grid(&[series1.clone(), series2.clone()], "asPercent")?;
                        let left_values = resample_values(series1, start, end, step);
                        let right_values = resample_values(series2, start, end, step);
                        let values = left_values
                            .into_iter()
                            .zip(right_values)
                            .map(|(value, total)| percent_value(value, total))
                            .collect();
                        let name = format!("asPercent({},{})", series1.name, series2.name);
                        results.push(Series::new(
                            name.clone(),
                            name,
                            start,
                            end,
                            step,
                            values,
                            BTreeMap::new(),
                        ));
                    }
                } else {
                    return Err(
                        "asPercent second argument must be missing, a single digit, reference exactly 1 series or reference the same number of series as the first argument".into(),
                    );
                }
            }
            Some(_) => {
                return Err(
                    "asPercent second argument must be a number, a series list, or omitted".into(),
                );
            }
        }
        Ok(Value::Series(results))
    }

    fn eval_divide_series_lists(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("divideSeriesLists", args, 2, 2)?;
        let dividends = self.eval_series_arg(&args[0], "divideSeriesLists", 0)?;
        let divisors = self.eval_series_arg(&args[1], "divideSeriesLists", 1)?;
        if dividends.len() != divisors.len() {
            return Err(
                "dividendSeriesList and divisorSeriesList argument must have equal length".into(),
            );
        }
        let mut results = Vec::with_capacity(dividends.len());
        for (dividend, divisor) in dividends.iter().zip(divisors.iter()) {
            let (start, end, step) =
                common_grid(&[dividend.clone(), divisor.clone()], "divideSeriesLists")?;
            let left = resample_values(dividend, start, end, step);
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
            results.push(Series::new(
                name.clone(),
                name,
                start,
                end,
                step,
                values,
                BTreeMap::new(),
            ));
        }
        Ok(Value::Series(results))
    }

    fn eval_aggregate_generic(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("aggregate", args, 2, 3)?;
        let series_list = self.eval_series_arg(&args[0], "aggregate", 0)?;
        let raw_func = self.eval_name_arg(&args[1], "aggregate", 1)?;
        let agg = parse_agg_func_name(&raw_func)
            .ok_or_else(|| format!("Unsupported aggregation function: {raw_func}"))?;
        let xff = if args.len() == 3 {
            Some(self.eval_number_arg(&args[2], "aggregate", 2)?)
        } else {
            None
        };
        if series_list.is_empty() {
            return Ok(Value::Series(Vec::new()));
        }
        let stripped = raw_func.strip_suffix("Series").unwrap_or(&raw_func);
        let references: Vec<&Series> = series_list.iter().collect();
        let name = format!(
            "{}Series({})",
            stripped,
            unique_path_expressions(&references).join(",")
        );
        let result = aggregate_series_with_xff(&series_list, agg, &name, xff)?;
        Ok(Value::Series(vec![result]))
    }

    fn eval_aggregate_with_wildcards(
        &mut self,
        args: &[Expr],
        fixed_func: Option<&str>,
    ) -> Result<Value, String> {
        let (func_index, positions_start) = match fixed_func {
            Some(_) => (None, 1),
            None => (Some(1), 2),
        };
        let minimum = positions_start;
        if args.len() < minimum {
            return Err(
                "aggregateWithWildcards requires a series list, function, and positions".into(),
            );
        }
        let series_list = self.eval_series_arg(&args[0], "aggregateWithWildcards", 0)?;
        let func_raw = match fixed_func {
            Some(name) => name.to_string(),
            None => self.eval_name_arg(
                &args[func_index.expect("func index")],
                "aggregateWithWildcards",
                1,
            )?,
        };
        let agg = parse_agg_func_name(&func_raw)
            .ok_or_else(|| format!("Unsupported aggregation function: {func_raw}"))?;
        let mut positions = Vec::new();
        for (offset, arg) in args[positions_start..].iter().enumerate() {
            positions.push(self.eval_integer_arg(
                arg,
                "aggregateWithWildcards",
                positions_start + offset,
            )?);
        }
        let mut groups: BTreeMap<String, Vec<Series>> = BTreeMap::new();
        let mut keys: Vec<String> = Vec::new();
        for series in series_list {
            let parts: Vec<&str> = series.name.split('.').collect();
            let key = parts
                .iter()
                .enumerate()
                .filter(|(index, _)| !positions.contains(&(*index as i64)))
                .map(|(_, part)| *part)
                .collect::<Vec<_>>()
                .join(".");
            if !groups.contains_key(&key) {
                keys.push(key.clone());
            }
            groups.entry(key).or_default().push(series);
        }
        let mut results = Vec::with_capacity(keys.len());
        for key in keys {
            let group = groups.get(&key).expect("group exists");
            let mut aggregated = combine_aggregate_series(group, agg, &key)?;
            if let Some(first) = aggregated.first_mut() {
                first.name = key.clone();
            }
            results.extend(aggregated);
        }
        Ok(Value::Series(results))
    }

    fn eval_filter_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("filterSeries", args, 4, 4)?;
        let series_list = self.eval_series_arg(&args[0], "filterSeries", 0)?;
        let func_raw = self.eval_name_arg(&args[1], "filterSeries", 1)?;
        let agg = parse_agg_func_name(&func_raw)
            .ok_or_else(|| format!("Unsupported aggregation function: {func_raw}"))?;
        let operator = self.eval_name_arg(&args[2], "filterSeries", 2)?;
        if !matches!(operator.as_str(), "=" | "!=" | ">" | ">=" | "<" | "<=") {
            return Err(format!("Unsupported operator: {operator}"));
        }
        let threshold = self.eval_number_arg(&args[3], "filterSeries", 3)?;
        let results = series_list
            .into_iter()
            .filter(|series| filter_operator(&operator, agg.apply(&series.values), threshold))
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_filter_named(
        &mut self,
        args: &[Expr],
        agg: AggFunc,
        operator: &str,
    ) -> Result<Value, String> {
        require_arity("filter", args, 2, 2)?;
        let series_list = self.eval_series_arg(&args[0], "filter", 0)?;
        let threshold = self.eval_number_arg(&args[1], "filter", 1)?;
        let results = series_list
            .into_iter()
            .filter(|series| filter_operator(operator, agg.apply(&series.values), threshold))
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_highest_lowest(
        &mut self,
        args: &[Expr],
        highest: bool,
        default_func: &str,
    ) -> Result<Value, String> {
        require_arity("highest", args, 2, 3)?;
        let series_list = self.eval_series_arg(&args[0], "highest", 0)?;
        let n = self.eval_integer_arg(&args[1], "highest", 1)?;
        let func_raw = if args.len() == 3 {
            self.eval_name_arg(&args[2], "highest", 2)?
        } else {
            default_func.to_string()
        };
        let agg = parse_agg_func_name(&func_raw)
            .ok_or_else(|| format!("Unsupported aggregation function: {func_raw}"))?;
        let mut keyed: Vec<(usize, f64)> = series_list
            .iter()
            .enumerate()
            .map(|(index, series)| {
                (
                    index,
                    agg.apply(&series.values).unwrap_or(f64::NEG_INFINITY),
                )
            })
            .collect();
        if highest {
            keyed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        } else {
            keyed.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        }
        let count = python_prefix_count(series_list.len(), n);
        let results = keyed
            .into_iter()
            .take(count)
            .map(|(index, _)| series_list[index].clone())
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_sort_by(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("sortBy", args, 1, 3)?;
        let mut series_list = self.eval_series_arg(&args[0], "sortBy", 0)?;
        let func_raw = if args.len() >= 2 {
            self.eval_name_arg(&args[1], "sortBy", 1)?
        } else {
            "average".to_string()
        };
        let agg = parse_agg_func_name(&func_raw)
            .ok_or_else(|| format!("Unsupported aggregation function: {func_raw}"))?;
        let reverse = if args.len() == 3 {
            self.eval_bool_arg(&args[2], "sortBy", 2)?
        } else {
            false
        };
        series_list.sort_by(|a, b| {
            let left = agg.apply(&a.values).unwrap_or(f64::NEG_INFINITY);
            let right = agg.apply(&b.values).unwrap_or(f64::NEG_INFINITY);
            let order = left
                .partial_cmp(&right)
                .unwrap_or(std::cmp::Ordering::Equal);
            if reverse { order.reverse() } else { order }
        });
        Ok(Value::Series(series_list))
    }

    fn eval_sort_by_name(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("sortByName", args, 1, 3)?;
        let mut series_list = self.eval_series_arg(&args[0], "sortByName", 0)?;
        let natural = if args.len() >= 2 {
            self.eval_bool_arg(&args[1], "sortByName", 1)?
        } else {
            false
        };
        let reverse = if args.len() == 3 {
            self.eval_bool_arg(&args[2], "sortByName", 2)?
        } else {
            false
        };
        series_list.sort_by(|a, b| {
            let left = if natural {
                natural_sort_key(&a.name)
            } else {
                a.name.clone()
            };
            let right = if natural {
                natural_sort_key(&b.name)
            } else {
                b.name.clone()
            };
            let order = left.cmp(&right);
            if reverse { order.reverse() } else { order }
        });
        Ok(Value::Series(series_list))
    }

    fn eval_sort_by_fixed(
        &mut self,
        args: &[Expr],
        agg: AggFunc,
        reverse: bool,
    ) -> Result<Value, String> {
        require_arity("sortBy", args, 1, 1)?;
        let mut series_list = self.eval_series_arg(&args[0], "sortBy", 0)?;
        if agg == AggFunc::Min && !reverse {
            // sortByMinima keeps only series with a positive maximum.
            series_list.retain(|series| AggFunc::Max.apply(&series.values).unwrap_or(0.0) > 0.0);
        }
        series_list.sort_by(|a, b| {
            let left = agg.apply(&a.values).unwrap_or(f64::NEG_INFINITY);
            let right = agg.apply(&b.values).unwrap_or(f64::NEG_INFINITY);
            let order = left
                .partial_cmp(&right)
                .unwrap_or(std::cmp::Ordering::Equal);
            if reverse { order.reverse() } else { order }
        });
        Ok(Value::Series(series_list))
    }

    fn eval_most_deviant(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("mostDeviant", args, 2, 2)?;
        let series_list = self.eval_series_arg(&args[0], "mostDeviant", 0)?;
        let n = self.eval_integer_arg(&args[1], "mostDeviant", 1)?;
        let mut deviants: Vec<(usize, f64)> = Vec::new();
        for (index, series) in series_list.iter().enumerate() {
            let usable: Vec<f64> = series.values.iter().filter_map(|value| *value).collect();
            if usable.is_empty() {
                continue;
            }
            let mean = usable.iter().sum::<f64>() / usable.len() as f64;
            let square_sum: f64 = usable.iter().map(|value| (value - mean).powi(2)).sum();
            let sigma = square_sum / usable.len() as f64;
            if sigma.is_finite() {
                deviants.push((index, sigma));
            }
        }
        deviants.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let count = python_prefix_count(series_list.len(), n);
        let results = deviants
            .into_iter()
            .take(count)
            .map(|(index, _)| series_list[index].clone())
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_n_percentile(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("nPercentile", args, 2, 2)?;
        let series_list = self.eval_series_arg(&args[0], "nPercentile", 0)?;
        let n = self.eval_number_arg(&args[1], "nPercentile", 1)?;
        if n == 0.0 || !n.is_finite() {
            return Err("The requested percent is required to be greater than 0".into());
        }
        let mut results = Vec::new();
        for item in series_list {
            let usable: Vec<f64> = item.values.iter().filter_map(|value| *value).collect();
            if usable.is_empty() {
                continue;
            }
            let Some(percentile) = get_percentile(&item.values, n, false) else {
                continue;
            };
            let point_count = ((item.end - item.start) as u64)
                .checked_div(item.step)
                .map(|count| count as usize)
                .unwrap_or(0);
            let name = format!("nPercentile({}, {})", item.name, format_number(n));
            results.push(
                Series::new(
                    name.clone(),
                    name,
                    item.start,
                    item.end,
                    item.step,
                    vec![Some(percentile); point_count],
                    item.tags,
                )
                .with_consolidation(item.consolidation),
            );
        }
        Ok(Value::Series(results))
    }

    fn eval_remove_value(&mut self, args: &[Expr], above: bool) -> Result<Value, String> {
        require_arity("removeValue", args, 2, 2)?;
        let mut series_list = self.eval_series_arg(&args[0], "removeValue", 0)?;
        let n = self.eval_number_arg(&args[1], "removeValue", 1)?;
        for item in &mut series_list {
            for value in &mut item.values {
                match *value {
                    None => {}
                    Some(current) if above && current > n => *value = None,
                    Some(current) if !above && current < n => *value = None,
                    _ => {}
                }
            }
            let label = if above {
                "removeAboveValue"
            } else {
                "removeBelowValue"
            };
            let name = format!("{label}({}, {})", item.name, format_number(n));
            item.name = name.clone();
            item.path_expr = name;
        }
        Ok(Value::Series(series_list))
    }

    fn eval_remove_percentile(&mut self, args: &[Expr], above: bool) -> Result<Value, String> {
        require_arity("removePercentile", args, 2, 2)?;
        let mut series_list = self.eval_series_arg(&args[0], "removePercentile", 0)?;
        let n = self.eval_number_arg(&args[1], "removePercentile", 1)?;
        for item in &mut series_list {
            let label = if above {
                "removeAbovePercentile"
            } else {
                "removeBelowPercentile"
            };
            let name = format!("{label}({}, {})", item.name, format_number(n));
            item.name = name.clone();
            item.path_expr = name;
            let usable: Vec<f64> = item.values.iter().filter_map(|value| *value).collect();
            if usable.is_empty() {
                continue;
            }
            let Some(percentile) = get_percentile(&item.values, n, false) else {
                continue;
            };
            for value in &mut item.values {
                match *value {
                    None => {}
                    Some(current) if above && current > percentile => *value = None,
                    Some(current) if !above && current < percentile => *value = None,
                    _ => {}
                }
            }
        }
        Ok(Value::Series(series_list))
    }

    fn eval_exclude_or_grep(&mut self, args: &[Expr], keep_match: bool) -> Result<Value, String> {
        require_arity("exclude", args, 2, 2)?;
        let series_list = self.eval_series_arg(&args[0], "exclude", 0)?;
        let pattern = self.eval_string_arg(&args[1], "exclude", 1)?;
        let regex = Regex::new(&pattern)
            .map_err(|error| format!("invalid regular expression `{pattern}`: {error}"))?;
        let results = series_list
            .into_iter()
            .filter(|series| regex.is_match(&series.name) == keep_match)
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_limit(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("limit", args, 2, 2)?;
        let series_list = self.eval_series_arg(&args[0], "limit", 0)?;
        let n = self.eval_integer_arg(&args[1], "limit", 1)?;
        let len = series_list.len();
        let selected: Vec<Series> = if n >= 0 {
            series_list.into_iter().take(n as usize).collect()
        } else {
            let keep = (len as i64 + n).max(0) as usize;
            series_list.into_iter().take(keep).collect()
        };
        Ok(Value::Series(selected))
    }

    fn eval_fallback_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("fallbackSeries", args, 2, 2)?;
        let primary = self.eval_series_arg(&args[0], "fallbackSeries", 0)?;
        let fallback = self.eval_series_arg(&args[1], "fallbackSeries", 1)?;
        if !primary.is_empty() {
            Ok(Value::Series(primary))
        } else {
            Ok(Value::Series(fallback))
        }
    }

    fn eval_remove_empty_series(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("removeEmptySeries", args, 1, 2)?;
        let series_list = self.eval_series_arg(&args[0], "removeEmptySeries", 0)?;
        let xff = if args.len() == 2 {
            self.eval_number_arg(&args[1], "removeEmptySeries", 1)?
        } else {
            0.0
        };
        let results = series_list
            .into_iter()
            .filter(|series| xff_values(&series.values, xff))
            .collect();
        Ok(Value::Series(results))
    }

    fn eval_group(&mut self, args: &[Expr]) -> Result<Value, String> {
        let mut results = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            results.extend(self.eval_series_arg(arg, "group", index)?);
        }
        Ok(Value::Series(results))
    }

    fn eval_group_by_node(&mut self, args: &[Expr]) -> Result<Value, String> {
        require_arity("groupByNode", args, 2, 3)?;
        let series_list = self.eval_series_arg(&args[0], "groupByNode", 0)?;
        let node = parse_node_arg(&args[1], "groupByNode")?;
        let callback = if args.len() == 3 {
            self.eval_name_arg(&args[2], "groupByNode", 2)?
        } else {
            "average".to_string()
        };
        group_by_series(series_list, &[node], &callback).map(Value::Series)
    }

    fn eval_group_by_nodes(&mut self, args: &[Expr]) -> Result<Value, String> {
        if args.len() < 2 {
            return Err("groupByNodes requires a series list and callback".into());
        }
        let series_list = self.eval_series_arg(&args[0], "groupByNodes", 0)?;
        let callback = self.eval_name_arg(&args[1], "groupByNodes", 1)?;
        let mut nodes = Vec::new();
        for arg in &args[2..] {
            nodes.push(parse_node_arg(arg, "groupByNodes")?);
        }
        group_by_series(series_list, &nodes, &callback).map(Value::Series)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AggFunc {
    Sum,
    Average,
    AvgZero,
    Min,
    Max,
    Median,
    Diff,
    StdDev,
    Count,
    Range,
    Multiply,
    Last,
}

impl AggFunc {
    fn apply(self, values: &[Option<f64>]) -> Option<f64> {
        let usable: Vec<f64> = values.iter().filter_map(|value| *value).collect();
        if matches!(self, Self::Last) {
            return usable.last().copied().filter(|value| value.is_finite());
        }
        let result = match self {
            Self::Sum => {
                if usable.is_empty() {
                    return None;
                }
                usable.iter().sum()
            }
            Self::Average => {
                if usable.is_empty() {
                    return None;
                }
                usable.iter().sum::<f64>() / usable.len() as f64
            }
            Self::AvgZero => {
                if values.is_empty() {
                    return None;
                }
                values.iter().map(|value| value.unwrap_or(0.0)).sum::<f64>() / values.len() as f64
            }
            Self::Min => {
                if usable.is_empty() {
                    return None;
                }
                usable.iter().copied().fold(f64::INFINITY, f64::min)
            }
            Self::Max => {
                if usable.is_empty() {
                    return None;
                }
                usable.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            }
            Self::Median => {
                if usable.is_empty() {
                    return None;
                }
                let mut sorted = usable;
                sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mid = sorted.len() / 2;
                if sorted.len().is_multiple_of(2) {
                    (sorted[mid - 1] + sorted[mid]) / 2.0
                } else {
                    sorted[mid]
                }
            }
            Self::Diff => {
                if usable.is_empty() {
                    return None;
                }
                usable[0] - usable[1..].iter().sum::<f64>()
            }
            Self::StdDev => {
                if usable.is_empty() {
                    return None;
                }
                let mean = usable.iter().sum::<f64>() / usable.len() as f64;
                let sum: f64 = usable.iter().map(|value| (value - mean).powi(2)).sum();
                (sum / usable.len() as f64).sqrt()
            }
            Self::Count => usable.len() as f64,
            Self::Range => {
                if usable.is_empty() {
                    return None;
                }
                let max = usable.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let min = usable.iter().copied().fold(f64::INFINITY, f64::min);
                max - min
            }
            Self::Multiply => {
                if values.is_empty() || values.iter().any(|value| value.is_none()) {
                    return None;
                }
                let mut product = 1.0_f64;
                for value in values {
                    product *= value.expect("checked present");
                }
                product
            }
            Self::Last => unreachable!("handled above"),
        };
        result.is_finite().then_some(result)
    }
}

fn parse_agg_func_name(raw: &str) -> Option<AggFunc> {
    let lower = raw.to_ascii_lowercase();
    let name = lower.strip_suffix("series").unwrap_or(&lower);
    match name {
        "sum" | "total" => Some(AggFunc::Sum),
        "average" | "avg" => Some(AggFunc::Average),
        "avg_zero" => Some(AggFunc::AvgZero),
        "min" => Some(AggFunc::Min),
        "max" => Some(AggFunc::Max),
        "median" => Some(AggFunc::Median),
        "diff" => Some(AggFunc::Diff),
        "stddev" => Some(AggFunc::StdDev),
        "count" => Some(AggFunc::Count),
        "range" | "rangeof" => Some(AggFunc::Range),
        "multiply" => Some(AggFunc::Multiply),
        "last" | "current" => Some(AggFunc::Last),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowAgg {
    Sum,
    Min,
    Max,
    Median,
}

fn window_aggregate(kind: WindowAgg, non_null: &[f64]) -> Option<f64> {
    if non_null.is_empty() {
        return None;
    }
    let value = match kind {
        WindowAgg::Sum => non_null.iter().sum(),
        WindowAgg::Min => non_null.iter().copied().fold(f64::INFINITY, f64::min),
        WindowAgg::Max => non_null.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        WindowAgg::Median => {
            let mut sorted = non_null.to_vec();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mid = sorted.len() / 2;
            if sorted.len().is_multiple_of(2) {
                (sorted[mid - 1] + sorted[mid]) / 2.0
            } else {
                sorted[mid]
            }
        }
    };
    value.is_finite().then_some(value)
}

fn safe_pow(base: f64, exponent: f64) -> Option<f64> {
    if !base.is_finite() || !exponent.is_finite() {
        return None;
    }
    let result = base.powf(exponent);
    result.is_finite().then_some(result)
}

fn safe_div(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    let a = a?;
    let b = b?;
    if b == 0.0 {
        return None;
    }
    let result = a / b;
    result.is_finite().then_some(result)
}

fn percent_value(value: Option<f64>, total: Option<f64>) -> Option<f64> {
    let quotient = safe_div(value, total)?;
    let result = quotient * 100.0;
    result.is_finite().then_some(result)
}

fn sum_values(values: &[Option<f64>]) -> Option<f64> {
    let mut sum = 0.0_f64;
    let mut any = false;
    for value in values.iter().flatten() {
        sum += *value;
        any = true;
    }
    (any && sum.is_finite()).then_some(sum)
}

fn non_negative_delta(
    value: Option<f64>,
    previous: Option<f64>,
    max_value: Option<f64>,
    min_value: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    if let Some(max) = max_value
        && value.is_some_and(|v| v > max)
    {
        return (None, None);
    }
    if let Some(min) = min_value
        && value.is_some_and(|v| v < min)
    {
        return (None, None);
    }
    let (Some(previous), Some(current)) = (previous, value) else {
        return (None, value);
    };
    if current >= previous {
        return (Some(current - previous), value);
    }
    if let Some(max) = max_value {
        return (
            Some(max + 1.0 + current - previous - min_value.unwrap_or(0.0)),
            value,
        );
    }
    if let Some(min) = min_value {
        return (Some(current - min), value);
    }
    (None, value)
}

fn round_to(value: f64, digits: i32) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let result = if digits >= 0 {
        let factor = 10_f64.powi(digits);
        (value * factor).round_ties_even() / factor
    } else {
        let factor = 10_f64.powi(-digits);
        (value / factor).round_ties_even() * factor
    };
    result.is_finite().then_some(result)
}

fn round_decimals(value: f64, digits: i64) -> Option<f64> {
    let digits = digits.clamp(-(f64::MANTISSA_DIGITS as i64), f64::MANTISSA_DIGITS as i64);
    round_to(value, digits as i32)
}

fn python_replacement_to_rust(replace: &str) -> String {
    let chars: Vec<char> = replace.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character == '\\' && index + 1 < chars.len() {
            let next = chars[index + 1];
            if next.is_ascii_digit() {
                let mut end = index + 1;
                while end < chars.len() && chars[end].is_ascii_digit() {
                    end += 1;
                }
                let digits: String = chars[index + 1..end].iter().collect();
                out.push_str("${");
                out.push_str(&digits);
                out.push('}');
                index = end;
                continue;
            }
            if next == 'g'
                && index + 2 < chars.len()
                && chars[index + 2] == '<'
                && let Some(relative) = chars[index + 3..].iter().position(|c| *c == '>')
            {
                let end = index + 3 + relative;
                let name: String = chars[index + 3..end].iter().collect();
                out.push_str("${");
                out.push_str(&name);
                out.push('}');
                index = end + 1;
                continue;
            }
            match next {
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            index += 2;
            continue;
        }
        if character == '$' {
            out.push_str("$$");
        } else {
            out.push(character);
        }
        index += 1;
    }
    out
}

fn substr_series(series: &mut [Series], start: i64, stop: i64) {
    for item in series {
        let original = item.name.clone();
        let left = original.rfind('(').map(|index| index + 1).unwrap_or(0);
        let right = original.find(')').unwrap_or(original.len());
        let slice = if left <= right && right <= original.len() {
            &original[left..right]
        } else {
            ""
        };
        let pieces: Vec<&str> = slice.split('.').collect();
        let len = pieces.len() as i64;
        let resolve = |value: i64| -> usize {
            let resolved = if value < 0 { len + value } else { value };
            resolved.clamp(0, len) as usize
        };
        let selected: Vec<&str> = if stop == 0 {
            let begin = resolve(start);
            pieces[begin..].to_vec()
        } else {
            let begin = resolve(start);
            let end = resolve(stop);
            if begin >= end {
                Vec::new()
            } else {
                pieces[begin..end].to_vec()
            }
        };
        let mut new_name = selected.join(".");
        if let Some(comma) = new_name.find(',') {
            new_name.truncate(comma);
        }
        item.name = new_name;
    }
}

fn get_percentile(points: &[Option<f64>], n: f64, interpolate: bool) -> Option<f64> {
    let mut sorted: Vec<f64> = points.iter().filter_map(|value| *value).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let fractional_rank = (n / 100.0) * (sorted.len() as f64 + 1.0);
    let mut rank = fractional_rank.trunc() as i64;
    let rank_fraction = fractional_rank - rank as f64;
    if !interpolate {
        rank += rank_fraction.ceil() as i64;
    }
    let percentile = if rank == 0 {
        sorted[0]
    } else if rank - 1 == sorted.len() as i64 {
        sorted[sorted.len() - 1]
    } else {
        let index = (rank - 1).clamp(0, sorted.len() as i64 - 1) as usize;
        sorted[index]
    };
    let mut result = percentile;
    if interpolate && rank != sorted.len() as i64 {
        let next_index = rank.clamp(0, sorted.len() as i64 - 1) as usize;
        let next = sorted[next_index];
        result = percentile + rank_fraction * (next - percentile);
    }
    result.is_finite().then_some(result)
}

fn filter_operator(operator: &str, value: Option<f64>, threshold: f64) -> bool {
    match operator {
        "=" => value.is_some_and(|val| val == threshold),
        "!=" => value.is_none_or(|val| val != threshold),
        ">" => value.is_some_and(|val| val > threshold),
        ">=" => value.is_some_and(|val| val >= threshold),
        "<" => value.is_none_or(|val| val < threshold),
        "<=" => value.is_none_or(|val| val <= threshold),
        _ => false,
    }
}

fn python_prefix_count(len: usize, n: i64) -> usize {
    if n >= 0 {
        (n as usize).min(len)
    } else {
        (len as i64 + n).max(0) as usize
    }
}

fn natural_sort_key(name: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = name.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_ascii_digit() {
            let start = index;
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            let digits: String = chars[start..index].iter().collect();
            match digits.parse::<u128>() {
                Ok(number) => out.push_str(&format!("{number:010}")),
                Err(_) => out.push_str(&digits),
            }
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

fn aggregate_grid(
    all_series: &[Series],
    agg: AggFunc,
    name: &str,
    xff: Option<f64>,
    function: &str,
) -> Result<Series, String> {
    let (start, end, step) = common_grid(all_series, function)?;
    let resampled: Vec<Vec<Option<f64>>> = all_series
        .iter()
        .map(|series| resample_values(series, start, end, step))
        .collect();
    let max_len = resampled.iter().map(Vec::len).max().unwrap_or(0);
    let mut values = Vec::with_capacity(max_len);
    for index in 0..max_len {
        let row: Vec<Option<f64>> = resampled
            .iter()
            .map(|series| series.get(index).copied().flatten())
            .collect();
        let non_null = row.iter().filter(|value| value.is_some()).count();
        let passes = non_null > 0
            && match xff {
                Some(factor) => non_null as f64 / row.len() as f64 >= factor,
                None => true,
            };
        values.push(if passes { agg.apply(&row) } else { None });
    }
    Ok(Series::new(
        name.to_string(),
        name.to_string(),
        start,
        end,
        step,
        values,
        BTreeMap::new(),
    ))
}

fn combine_aggregate_series(
    all_series: &[Series],
    agg: AggFunc,
    canonical_name: &str,
) -> Result<Vec<Series>, String> {
    if all_series.is_empty() {
        return Ok(Vec::new());
    }
    let references: Vec<&Series> = all_series.iter().collect();
    let name = format!(
        "{}({})",
        canonical_name,
        unique_path_expressions(&references).join(",")
    );
    aggregate_grid(all_series, agg, &name, None, canonical_name).map(|series| vec![series])
}

fn aggregate_series_with_xff(
    all_series: &[Series],
    agg: AggFunc,
    name: &str,
    xff: Option<f64>,
) -> Result<Series, String> {
    aggregate_grid(all_series, agg, name, xff, "aggregate")
}

fn xff_values(values: &[Option<f64>], xff: f64) -> bool {
    if values.is_empty() {
        return false;
    }
    let non_null = values.iter().filter(|value| value.is_some()).count();
    if non_null == 0 {
        return false;
    }
    non_null as f64 / values.len() as f64 >= xff
}

#[derive(Clone, Debug)]
enum NodeSpec {
    Index(i64),
    Tag(String),
}

fn parse_node_arg(expr: &Expr, function: &str) -> Result<NodeSpec, String> {
    match expr {
        Expr::Number(value) => {
            if !value.is_finite() || value.fract() != 0.0 {
                return Err(format!("{function} node index must be an integer"));
            }
            Ok(NodeSpec::Index(*value as i64))
        }
        Expr::StringLit(value) | Expr::Metric(value) => Ok(NodeSpec::Tag(value.clone())),
        _ => Err(format!(
            "{function} nodes must be integer positions or tag names"
        )),
    }
}

fn first_path_expression(name: &str) -> String {
    let trimmed = name.trim();
    let Some(open) = trimmed.find('(') else {
        return trimmed.to_string();
    };
    if !trimmed.ends_with(')') {
        return trimmed.to_string();
    }
    let inside = &trimmed[open + 1..trimmed.len() - 1];
    let mut depth = 0_i32;
    let mut end = inside.len();
    for (index, character) in inside.char_indices() {
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    let argument = inside[..end].trim();
    if argument.is_empty() {
        return String::new();
    }
    if argument.starts_with('\'') || argument.starts_with('"') {
        return argument.trim_matches('\'').trim_matches('"').to_string();
    }
    if argument.contains('(') {
        return first_path_expression(argument);
    }
    argument.split(';').next().unwrap_or(argument).to_string()
}

fn node_or_tag(series: &Series, node: &NodeSpec) -> String {
    match node {
        NodeSpec::Index(index) => {
            let path = if series.name.ends_with(')') {
                first_path_expression(&series.name)
            } else {
                series.name.clone()
            };
            let base = path.split(';').next().unwrap_or(&path);
            let parts: Vec<&str> = base.split('.').collect();
            let resolved = if *index < 0 {
                parts.len() as i64 + *index
            } else {
                *index
            };
            if resolved >= 0 && (resolved as usize) < parts.len() {
                parts[resolved as usize].to_string()
            } else {
                series
                    .tags
                    .get(&index.to_string())
                    .cloned()
                    .unwrap_or_default()
            }
        }
        NodeSpec::Tag(name) => {
            if let Some(value) = series.tags.get(name) {
                value.clone()
            } else if name == "name" {
                series
                    .name
                    .split(';')
                    .next()
                    .unwrap_or(&series.name)
                    .to_string()
            } else {
                String::new()
            }
        }
    }
}

fn group_by_series(
    series_list: Vec<Series>,
    nodes: &[NodeSpec],
    callback: &str,
) -> Result<Vec<Series>, String> {
    let agg = parse_agg_func_name(callback)
        .ok_or_else(|| format!("Unsupported groupByNodes callback: {callback}"))?;
    let mut groups: BTreeMap<String, Vec<Series>> = BTreeMap::new();
    let mut keys: Vec<String> = Vec::new();
    for series in series_list {
        let key = nodes
            .iter()
            .map(|node| node_or_tag(&series, node))
            .collect::<Vec<_>>()
            .join(".");
        if !groups.contains_key(&key) {
            keys.push(key.clone());
        }
        groups.entry(key).or_default().push(series);
    }
    let mut results = Vec::new();
    for key in keys {
        let group = groups.remove(&key).unwrap_or_default();
        let mut aggregated = combine_aggregate_series(&group, agg, callback)?;
        if let Some(first) = aggregated.first_mut() {
            first.name = key;
        }
        results.extend(aggregated);
    }
    Ok(results)
}

fn expr_preview(expr: &Expr) -> String {
    match expr {
        Expr::Metric(value) | Expr::StringLit(value) => value.clone(),
        Expr::Number(value) => format_number(*value),
        Expr::Bool(value) => value.to_string(),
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
    Ok(vec![Series::new(
        name.clone(),
        name,
        start,
        end,
        step,
        values,
        BTreeMap::new(),
    )])
}

fn canonical_function(lower: &str) -> Option<&'static str> {
    match lower {
        "alias" => Some("alias"),
        "aliasbynode" => Some("aliasByNode"),
        "aliassub" => Some("aliasSub"),
        "aliasbymetric" => Some("aliasByMetric"),
        "substr" => Some("substr"),
        "scale" => Some("scale"),
        "scaletoseconds" => Some("scaleToSeconds"),
        "offset" => Some("offset"),
        "offsettozero" => Some("offsetToZero"),
        "pow" => Some("pow"),
        "squareroot" => Some("squareRoot"),
        "invert" => Some("invert"),
        "absolute" => Some("absolute"),
        "log" | "logarithm" => Some("logarithm"),
        "round" => Some("round"),
        "persecond" => Some("perSecond"),
        "integral" => Some("integral"),
        "delay" => Some("delay"),
        "interpolate" => Some("interpolate"),
        "changed" => Some("changed"),
        "isnonnull" => Some("isNonNull"),
        "cumulative" => Some("cumulative"),
        "consolidateby" => Some("consolidateBy"),
        "sumseries" | "sum" => Some("sumSeries"),
        "averageseries" | "average" | "avg" => Some("averageSeries"),
        "maxseries" | "max" => Some("maxSeries"),
        "minseries" | "min" => Some("minSeries"),
        "diffseries" | "diff" => Some("diffSeries"),
        "multiplyseries" => Some("multiplySeries"),
        "stddevseries" => Some("stddevSeries"),
        "rangeofseries" => Some("rangeOfSeries"),
        "countseries" => Some("countSeries"),
        "percentileofseries" => Some("percentileOfSeries"),
        "powseries" => Some("powSeries"),
        "aspercent" | "pct" => Some("asPercent"),
        "divideseries" => Some("divideSeries"),
        "divideserieslists" => Some("divideSeriesLists"),
        "aggregate" => Some("aggregate"),
        "aggregatewithwildcards" => Some("aggregateWithWildcards"),
        "sumserieswithwildcards" => Some("sumSeriesWithWildcards"),
        "averageserieswithwildcards" => Some("averageSeriesWithWildcards"),
        "multiplyserieswithwildcards" => Some("multiplySeriesWithWildcards"),
        "derivative" => Some("derivative"),
        "nonnegativederivative" => Some("nonNegativeDerivative"),
        "movingaverage" => Some("movingAverage"),
        "movingsum" => Some("movingSum"),
        "movingmin" => Some("movingMin"),
        "movingmax" => Some("movingMax"),
        "movingmedian" => Some("movingMedian"),
        "summarize" => Some("summarize"),
        "keeplastvalue" => Some("keepLastValue"),
        "transformnull" => Some("transformNull"),
        "seriesbytag" => Some("seriesByTag"),
        "filterseries" => Some("filterSeries"),
        "maximumabove" => Some("maximumAbove"),
        "minimumabove" => Some("minimumAbove"),
        "maximumbelow" => Some("maximumBelow"),
        "minimumbelow" => Some("minimumBelow"),
        "currentabove" => Some("currentAbove"),
        "currentbelow" => Some("currentBelow"),
        "averageabove" => Some("averageAbove"),
        "averagebelow" => Some("averageBelow"),
        "highest" => Some("highest"),
        "lowest" => Some("lowest"),
        "highestcurrent" => Some("highestCurrent"),
        "highestmax" => Some("highestMax"),
        "highestaverage" => Some("highestAverage"),
        "lowestcurrent" => Some("lowestCurrent"),
        "lowestaverage" => Some("lowestAverage"),
        "sortby" => Some("sortBy"),
        "sortbyname" => Some("sortByName"),
        "sortbytotal" => Some("sortByTotal"),
        "sortbymaxima" => Some("sortByMaxima"),
        "sortbyminima" => Some("sortByMinima"),
        "mostdeviant" => Some("mostDeviant"),
        "npercentile" => Some("nPercentile"),
        "removeabovevalue" => Some("removeAboveValue"),
        "removebelowvalue" => Some("removeBelowValue"),
        "removeabovepercentile" => Some("removeAbovePercentile"),
        "removebelowpercentile" => Some("removeBelowPercentile"),
        "exclude" => Some("exclude"),
        "grep" => Some("grep"),
        "limit" => Some("limit"),
        "fallbackseries" => Some("fallbackSeries"),
        "removeemptyseries" => Some("removeEmptySeries"),
        "group" => Some("group"),
        "groupbynode" => Some("groupByNode"),
        "groupbynodes" => Some("groupByNodes"),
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
