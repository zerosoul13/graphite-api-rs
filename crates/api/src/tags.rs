//! Graphite tag autocomplete over the canonical ClickHouse metric catalog.
//!
//! Oracle: graphite-web 1.1.10 `graphite.tags.views` (`/tags/autoComplete/tags`
//! and `/tags/autoComplete/values`) plus `BaseTagDB.auto_complete_tags` /
//! `auto_complete_values`. Every valid canonical metric name contributes the
//! implicit `name` tag (its base name) and its `;k=v` tags; malformed raw names
//! are already hidden by [`MetricCatalog::from_metadata`].
//!
//! Semantics mirrored from the oracle:
//!
//! - `expr` and `expr[]` are both accepted; when any `expr` is present,
//!   `expr[]` is ignored.
//! - Tag expressions support `=`, `!=`, `=~`, and `!=~`. Regex specs are
//!   anchored at the start (`^(spec)` unless the spec already starts with `^`).
//!   Missing tags have the empty value `""`.
//! - At least one tag spec must not match the empty string.
//! - Autocomplete results are unique, lexicographically sorted, and limited
//!   (default `100`; `limit=0` returns all tags/values when no expressions are
//!   present, matching graphite-web's `if limit:` guards).
//! - Tags used on the left side of an expression are excluded from tag
//!   suggestions.

use crate::series::{CatalogEntry, MetricCatalog};
use regex::Regex;
use std::collections::BTreeSet;

/// `TAGDB_AUTOCOMPLETE_LIMIT` default in graphite-web 1.1.10 settings.
pub const DEFAULT_AUTOCOMPLETE_LIMIT: i64 = 100;

/// Error returned for requests the oracle answers with HTTP 400.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagError {
    pub message: String,
}

impl TagError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TagOperator {
    Equal,
    NotEqual,
    Match,
    NotMatch,
}

#[derive(Debug, Clone)]
struct TagExpression {
    key: String,
    operator: TagOperator,
    spec: String,
    regex: Option<Regex>,
}

impl TagExpression {
    /// Whether this spec matches a series that does not have the tag (value "").
    fn matches_empty(&self) -> bool {
        match self.operator {
            TagOperator::Equal => self.spec.is_empty(),
            TagOperator::NotEqual => !self.spec.is_empty(),
            TagOperator::Match => self.regex.as_ref().is_some_and(|regex| regex.is_match("")),
            TagOperator::NotMatch => self.regex.as_ref().is_some_and(|regex| !regex.is_match("")),
        }
    }

    fn matches(&self, entry: &CatalogEntry) -> bool {
        let value = tag_value(entry, &self.key).unwrap_or("");
        match self.operator {
            TagOperator::Equal => value == self.spec,
            TagOperator::NotEqual => value != self.spec,
            TagOperator::Match => self
                .regex
                .as_ref()
                .is_some_and(|regex| regex.is_match(value)),
            TagOperator::NotMatch => self
                .regex
                .as_ref()
                .is_some_and(|regex| !regex.is_match(value)),
        }
    }
}

/// `graphite.tags.base.BaseTagDB.parse_tagspec`:
/// `^([^;!=]+)(!?=~?)([^;]*)$`.
fn parse_tag_expression(raw: &str) -> Result<TagExpression, TagError> {
    let invalid = || TagError::new(format!("Invalid tagspec {raw}"));
    let split = raw
        .char_indices()
        .find(|(_, character)| matches!(character, ';' | '!' | '='))
        .map(|(index, _)| index)
        .ok_or_else(invalid)?;
    if split == 0 {
        return Err(invalid());
    }
    let key = &raw[..split];
    let rest = &raw[split..];
    let (operator, spec) = if let Some(spec) = rest.strip_prefix("!=~") {
        (TagOperator::NotMatch, spec)
    } else if let Some(spec) = rest.strip_prefix("=~") {
        (TagOperator::Match, spec)
    } else if let Some(spec) = rest.strip_prefix("!=") {
        (TagOperator::NotEqual, spec)
    } else if let Some(spec) = rest.strip_prefix('=') {
        (TagOperator::Equal, spec)
    } else {
        return Err(invalid());
    };
    if spec.contains(';') {
        return Err(invalid());
    }
    let regex = match operator {
        TagOperator::Match | TagOperator::NotMatch => {
            let anchored = if spec.starts_with('^') {
                spec.to_string()
            } else {
                format!("^({spec})")
            };
            Some(Regex::new(&anchored).map_err(|error| {
                TagError::new(format!("Invalid regex in tagspec `{raw}`: {error}"))
            })?)
        }
        TagOperator::Equal | TagOperator::NotEqual => None,
    };
    Ok(TagExpression {
        key: key.to_string(),
        operator,
        spec: spec.to_string(),
        regex,
    })
}

fn parse_limit(raw: Option<&str>) -> Result<i64, TagError> {
    match raw {
        None => Ok(DEFAULT_AUTOCOMPLETE_LIMIT),
        Some(raw) => parse_python_int(raw).ok_or_else(|| {
            TagError::new(format!(
                "invalid literal for int() with base 10: {}",
                python_str_repr(raw)
            ))
        }),
    }
}

/// Python `int()` subset used by Graphite: surrounding whitespace, an optional
/// sign, and digit-separating underscores.
fn parse_python_int(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (sign, rest) = match trimmed.as_bytes()[0] {
        b'+' => ("", &trimmed[1..]),
        b'-' => ("-", &trimmed[1..]),
        _ => ("", trimmed),
    };
    if rest.is_empty() {
        return None;
    }
    let mut digits = String::new();
    let mut previous_underscore = false;
    for character in rest.chars() {
        if character == '_' {
            if digits.is_empty() || previous_underscore {
                return None;
            }
            previous_underscore = true;
            continue;
        }
        if !character.is_ascii_digit() {
            return None;
        }
        digits.push(character);
        previous_underscore = false;
    }
    if digits.is_empty() || previous_underscore {
        return None;
    }
    format!("{sign}{digits}").parse::<i64>().ok()
}

fn python_str_repr(value: &str) -> String {
    if value.contains('\'') && !value.contains('"') {
        format!("\"{value}\"")
    } else {
        format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// Value of `key` on a canonical series; `name` is the implicit base-name tag.
fn tag_value<'a>(entry: &'a CatalogEntry, key: &str) -> Option<&'a str> {
    if key == "name" {
        Some(entry.normalized.base.as_str())
    } else {
        entry.normalized.tags.get(key).map(String::as_str)
    }
}

fn parse_expressions(exprs: &[String]) -> Result<Vec<TagExpression>, TagError> {
    exprs
        .iter()
        .map(|expr| parse_tag_expression(expr))
        .collect()
}

fn require_non_empty_specs(expressions: &[TagExpression]) -> Result<(), TagError> {
    if expressions.iter().all(TagExpression::matches_empty) {
        return Err(TagError::new(
            "At least one tagspec must not match the empty string",
        ));
    }
    Ok(())
}

fn matching_entries<'a>(
    catalog: &'a MetricCatalog,
    expressions: &[TagExpression],
) -> Vec<&'a CatalogEntry> {
    catalog
        .entries
        .values()
        .filter(|entry| expressions.iter().all(|expr| expr.matches(entry)))
        .collect()
}

fn all_tag_names(catalog: &MetricCatalog) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    for entry in catalog.entries.values() {
        names.insert("name");
        for key in entry.normalized.tags.keys() {
            names.insert(key.as_str());
        }
    }
    names
}

fn all_tag_values<'a>(catalog: &'a MetricCatalog, tag: &str) -> BTreeSet<&'a str> {
    let mut values = BTreeSet::new();
    for entry in catalog.entries.values() {
        if let Some(value) = tag_value(entry, tag) {
            values.insert(value);
        }
    }
    values
}

fn apply_store_limit(mut values: Vec<String>, limit: i64) -> Vec<String> {
    if limit == 0 {
        // graphite-web's Store applies `results[:int(limit)]` whenever the
        // limit parameter string is truthy, including `"0"`.
        values.clear();
    } else if limit < 0 {
        let drop = usize::try_from(limit.unsigned_abs()).unwrap_or(usize::MAX);
        if drop >= values.len() {
            values.clear();
        } else {
            values.truncate(values.len() - drop);
        }
    } else {
        let take = usize::try_from(limit).unwrap_or(usize::MAX);
        values.truncate(take);
    }
    values
}

/// `GET`/`POST /tags/autoComplete/tags`.
pub fn auto_complete_tags(
    catalog: &MetricCatalog,
    exprs: &[String],
    tag_prefix: &str,
    limit: Option<&str>,
) -> Result<Vec<String>, TagError> {
    let limit = parse_limit(limit)?;
    if exprs.is_empty() {
        let names: Vec<String> = all_tag_names(catalog)
            .into_iter()
            .filter(|tag| tag.starts_with(tag_prefix))
            .map(str::to_string)
            .collect();
        return Ok(apply_store_limit(names, limit));
    }
    let expressions = parse_expressions(exprs)?;
    require_non_empty_specs(&expressions)?;
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let searched: BTreeSet<&str> = expressions.iter().map(|expr| expr.key.as_str()).collect();
    let mut suggested: BTreeSet<String> = BTreeSet::new();
    for entry in matching_entries(catalog, &expressions) {
        suggested.insert("name".to_string());
        for key in entry.normalized.tags.keys() {
            suggested.insert(key.clone());
        }
    }
    let mut result: Vec<String> = suggested
        .into_iter()
        .filter(|tag| !searched.contains(tag.as_str()))
        .filter(|tag| tag.starts_with(tag_prefix))
        .collect();
    let take = usize::try_from(limit).unwrap_or(usize::MAX);
    result.truncate(take);
    Ok(result)
}

/// `GET`/`POST /tags/autoComplete/values`.
pub fn auto_complete_values(
    catalog: &MetricCatalog,
    exprs: &[String],
    tag: &str,
    value_prefix: &str,
    limit: Option<&str>,
) -> Result<Vec<String>, TagError> {
    if tag.is_empty() {
        return Err(TagError::new("no tag specified"));
    }
    let limit = parse_limit(limit)?;
    if exprs.is_empty() {
        let values: Vec<String> = all_tag_values(catalog, tag)
            .into_iter()
            .filter(|value| value.starts_with(value_prefix))
            .map(str::to_string)
            .collect();
        return Ok(apply_store_limit(values, limit));
    }
    // BaseTagDB.auto_complete_values appends `<tag>!=` to the expressions so
    // only series that actually carry a non-empty value for the tag match.
    let mut all_exprs: Vec<String> = exprs.to_vec();
    let presence_expr = format!("{tag}!=");
    all_exprs.push(presence_expr);
    let expressions = parse_expressions(&all_exprs)?;
    require_non_empty_specs(&expressions)?;
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let mut values: BTreeSet<String> = BTreeSet::new();
    for entry in matching_entries(catalog, &expressions) {
        if let Some(value) = tag_value(entry, tag)
            && value.starts_with(value_prefix)
        {
            values.insert(value.to_string());
        }
    }
    let mut result: Vec<String> = values.into_iter().collect();
    let take = usize::try_from(limit).unwrap_or(usize::MAX);
    result.truncate(take);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::series::MetricMeta;

    fn catalog() -> MetricCatalog {
        MetricCatalog::from_metadata(&[
            MetricMeta {
                name: "golden.gauge.cpu".into(),
                min_ts: 0,
                max_ts: 60,
            },
            MetricMeta {
                name: "golden.gauge.memory".into(),
                min_ts: 0,
                max_ts: 60,
            },
            MetricMeta {
                name: "gold.tagged.cpu;region=us;host=web1".into(),
                min_ts: 0,
                max_ts: 60,
            },
            MetricMeta {
                name: "gold.tagged.cpu;region=us;host=web2".into(),
                min_ts: 0,
                max_ts: 60,
            },
            MetricMeta {
                name: "gold.tagged.mem;region=eu;host=web3".into(),
                min_ts: 0,
                max_ts: 60,
            },
            MetricMeta {
                name: "gold.tagged.invalid;host=web1;broken".into(),
                min_ts: 0,
                max_ts: 60,
            },
        ])
    }

    #[test]
    fn parses_all_tag_operators_and_anchors_regexes() {
        let eq = parse_tag_expression("name=gold.tagged.cpu").unwrap();
        assert_eq!(eq.key, "name");
        assert_eq!(eq.operator, TagOperator::Equal);
        assert_eq!(eq.spec, "gold.tagged.cpu");

        let neq = parse_tag_expression("host!=web1").unwrap();
        assert_eq!(neq.operator, TagOperator::NotEqual);

        let mat = parse_tag_expression("host=~web[12]").unwrap();
        assert_eq!(mat.operator, TagOperator::Match);
        assert!(mat.regex.as_ref().unwrap().is_match("web1"));
        assert!(!mat.regex.as_ref().unwrap().is_match("xweb1"));

        let nmat = parse_tag_expression("host!=~web[12]").unwrap();
        assert_eq!(nmat.operator, TagOperator::NotMatch);
        assert!(nmat.regex.as_ref().unwrap().is_match("web1"));
        assert!(!nmat.regex.as_ref().unwrap().is_match("xweb1"));

        let already_anchored = parse_tag_expression("host=~^web").unwrap();
        assert!(already_anchored.regex.as_ref().unwrap().is_match("web1"));

        for invalid in [
            "broken",
            "=value",
            "host",
            "host=value;extra",
            "ho!st=value",
        ] {
            assert!(
                parse_tag_expression(invalid).is_err(),
                "expected invalid tagspec: {invalid}"
            );
        }
    }

    #[test]
    fn autocompletes_tags_and_values_without_expressions() {
        let catalog = catalog();
        assert_eq!(
            auto_complete_tags(&catalog, &[], "", Some("5000")).unwrap(),
            vec!["host", "name", "region"]
        );
        assert_eq!(
            auto_complete_tags(&catalog, &[], "ho", None).unwrap(),
            vec!["host"]
        );
        assert_eq!(
            auto_complete_tags(&catalog, &[], "missing", None).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            auto_complete_tags(&catalog, &[], "", Some("1")).unwrap(),
            vec!["host"]
        );
        assert_eq!(
            auto_complete_tags(&catalog, &[], "", Some("0")).unwrap(),
            Vec::<String>::new()
        );

        assert_eq!(
            auto_complete_values(&catalog, &[], "region", "", Some("5000")).unwrap(),
            vec!["eu", "us"]
        );
        assert_eq!(
            auto_complete_values(&catalog, &[], "host", "web1", None).unwrap(),
            vec!["web1"]
        );
        assert_eq!(
            auto_complete_values(&catalog, &[], "name", "golden.gauge", None).unwrap(),
            vec!["golden.gauge.cpu", "golden.gauge.memory"]
        );
        assert_eq!(
            auto_complete_values(&catalog, &[], "missing", "", None).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            auto_complete_values(&catalog, &[], "region", "", Some("1")).unwrap(),
            vec!["eu"]
        );
        assert_eq!(
            auto_complete_values(&catalog, &[], "region", "", Some("0")).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn autocompletes_tags_and_values_with_expressions() {
        let catalog = catalog();
        assert_eq!(
            auto_complete_tags(&catalog, &["name=gold.tagged.cpu".to_string()], "", None).unwrap(),
            vec!["host", "region"]
        );
        // The tag used on the left side is excluded from suggestions.
        assert_eq!(
            auto_complete_tags(&catalog, &["host=web1".to_string()], "", None).unwrap(),
            vec!["name", "region"]
        );
        assert_eq!(
            auto_complete_tags(
                &catalog,
                &["name=gold.tagged.cpu".to_string(), "region=us".to_string()],
                "",
                None
            )
            .unwrap(),
            vec!["host"]
        );
        assert_eq!(
            auto_complete_tags(&catalog, &["name=gold.tagged.cpu".to_string()], "hos", None)
                .unwrap(),
            vec!["host"]
        );
        assert_eq!(
            auto_complete_tags(&catalog, &["name=missing".to_string()], "", None).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            auto_complete_tags(&catalog, &["host=~web[12]".to_string()], "", None).unwrap(),
            vec!["name", "region"]
        );
        assert_eq!(
            auto_complete_tags(
                &catalog,
                &["name=gold.tagged.cpu".to_string(), "host!=web1".to_string()],
                "",
                None
            )
            .unwrap(),
            vec!["region"]
        );
        // `host!=web1` matches series without the tag (value ""), so on its
        // own it matches the empty string and Graphite-web rejects it.
        assert_eq!(
            auto_complete_tags(&catalog, &["host!=web1".to_string()], "", None),
            Err(TagError::new(
                "At least one tagspec must not match the empty string"
            ))
        );
        // `!=~` whose regex does not match "" matches series without the tag,
        // so Graphite-web rejects expressions made only of such specs.
        assert_eq!(
            auto_complete_tags(&catalog, &["host!=~web[12]".to_string()], "", None),
            Err(TagError::new(
                "At least one tagspec must not match the empty string"
            ))
        );

        assert_eq!(
            auto_complete_values(
                &catalog,
                &["name=gold.tagged.cpu".to_string()],
                "host",
                "",
                None
            )
            .unwrap(),
            vec!["web1", "web2"]
        );
        assert_eq!(
            auto_complete_values(
                &catalog,
                &["name=gold.tagged.cpu".to_string()],
                "host",
                "web1",
                None
            )
            .unwrap(),
            vec!["web1"]
        );
        assert_eq!(
            auto_complete_values(&catalog, &["host=web1".to_string()], "region", "", None).unwrap(),
            vec!["us"]
        );
        assert_eq!(
            auto_complete_values(
                &catalog,
                &["name=gold.tagged.cpu".to_string()],
                "nonexistent",
                "",
                None
            )
            .unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn reports_oracle_error_messages() {
        let catalog = catalog();
        assert_eq!(
            auto_complete_values(&catalog, &[], "", "", None),
            Err(TagError::new("no tag specified"))
        );
        assert_eq!(
            auto_complete_tags(&catalog, &["broken".to_string()], "", None),
            Err(TagError::new("Invalid tagspec broken"))
        );
        assert_eq!(
            auto_complete_tags(&catalog, &["name=~.*".to_string()], "", None),
            Err(TagError::new(
                "At least one tagspec must not match the empty string"
            ))
        );
        assert_eq!(
            auto_complete_tags(&catalog, &[], "", Some("abc")),
            Err(TagError::new(
                "invalid literal for int() with base 10: 'abc'"
            ))
        );
        // The implicit `<tag>!=` predicate means values autocomplete does not
        // reject expressions that all match the empty string.
        assert_eq!(
            auto_complete_values(&catalog, &["name=~.*".to_string()], "host", "", None).unwrap(),
            vec!["web1", "web2", "web3"]
        );
    }
}
