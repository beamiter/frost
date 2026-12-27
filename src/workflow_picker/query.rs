//! Leading workflow filters. The remaining text is passed unchanged to the
//! shared fuzzy picker, including whitespace in a plain search.

use super::Workflow;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Query<'a> {
    pub(super) text: &'a str,
    tags: Vec<(&'a str, bool)>,
    parameters: BTreeMap<&'a str, ParameterFilter>,
    args: Option<bool>,
    required: Option<bool>,
}

const INVALID_TAG: &str = r#"Use tag:git or tag:"code review"."#;
const INVALID_PARAMETER: &str = "Use arg:target, required:target or optional:target.";
const INVALID_HAS: &str = "Use has:args or has:required.";
const CONFLICT: &str = "Conflicting workflow filters.";
const SPACES: [char; 2] = [' ', '　'];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Tag,
    Has,
    Arg,
    Required,
    Optional,
}

impl Field {
    fn parse(name: &str) -> Option<Self> {
        [
            ("tag", "标签", Self::Tag),
            ("has", "有", Self::Has),
            ("arg", "参数", Self::Arg),
            ("required", "必填", Self::Required),
            ("optional", "可选", Self::Optional),
        ]
        .into_iter()
        .find_map(|(en, zh, field)| (name.eq_ignore_ascii_case(en) || name == zh).then_some(field))
    }
}

// A name has three possible states. Intersect them per name so exclusions
// also work on templates that lack the argument entirely.
struct ParameterFilter {
    absent: bool,
    required: bool,
    optional: bool,
}

impl ParameterFilter {
    fn matches(&self, name: &str, workflow: &Workflow) -> bool {
        match workflow.args.iter().find(|arg| arg.name == name) {
            None => self.absent,
            Some(arg) if arg.default.is_none() => self.required,
            Some(_) => self.optional,
        }
    }
}

fn value(input: &str, field: Field) -> Result<(&str, &str), &'static str> {
    let error = match field {
        Field::Has => return Ok(input.split_once(SPACES).unwrap_or((input, ""))),
        Field::Tag => INVALID_TAG,
        _ => INVALID_PARAMETER,
    };
    let mut chars = input.chars();
    let close = match chars.next() {
        Some('"') => Some('"'),
        Some('“') => Some('”'),
        Some('「') => Some('」'),
        Some('『') => Some('』'),
        _ => None,
    };
    if let Some(close) = close {
        let (label, rest) = chars.as_str().split_once(close).ok_or(error)?;
        if label.trim().is_empty() || (!rest.is_empty() && !rest.starts_with(SPACES)) {
            return Err(error);
        }
        return Ok((label, rest));
    }
    let (word, rest) = input.split_once(SPACES).unwrap_or((input, ""));
    if word.is_empty() || word.contains(['"', '“', '”', '「', '」', '『', '』']) {
        return Err(error);
    }
    Ok((word, rest))
}

impl<'a> Query<'a> {
    pub(super) fn parse(input: &'a str) -> Result<Self, &'static str> {
        let mut query = Self {
            text: input,
            ..Self::default()
        };
        loop {
            let rest = query.text.trim_start_matches(SPACES);
            let token = rest.strip_prefix('\\').unwrap_or(rest);
            let Some((field, tail)) = token.split_once([':', '：']) else {
                break;
            };
            let positive = !field.starts_with('-');
            let field = field.strip_prefix('-').unwrap_or(field);
            let Some(field) = Field::parse(field) else {
                break;
            };
            // Only escape a recognized operator. A normal backslash (such
            // as the first character of a path) remains searchable.
            if token.len() != rest.len() {
                query.text = token;
                break;
            }
            let (term, rest) = value(tail, field)?;
            match field {
                Field::Tag => {
                    if let Some((_, old)) = query
                        .tags
                        .iter()
                        .find(|(t, _)| t.eq_ignore_ascii_case(term))
                    {
                        if *old != positive {
                            return Err(CONFLICT);
                        }
                    } else {
                        query.tags.push((term, positive));
                    }
                }
                Field::Has => {
                    let flag = if term.eq_ignore_ascii_case("args") || term == "参数" {
                        &mut query.args
                    } else if term.eq_ignore_ascii_case("required")
                        || matches!(term, "必填" | "必填参数")
                    {
                        &mut query.required
                    } else {
                        return Err(INVALID_HAS);
                    };
                    if flag.replace(positive).is_some_and(|old| old != positive) {
                        return Err(CONFLICT);
                    }
                }
                _ => {
                    let parameter = query.parameters.entry(term).or_insert(ParameterFilter {
                        absent: true,
                        required: true,
                        optional: true,
                    });
                    parameter.absent &= !positive;
                    parameter.required &= (field != Field::Optional) == positive;
                    parameter.optional &= (field != Field::Required) == positive;
                }
            }
            query.text = rest.trim_start_matches(SPACES);
        }
        if query.args == Some(false) && query.required == Some(true) {
            return Err(CONFLICT);
        }
        for p in query.parameters.values() {
            let possible = p.optional || (p.required && query.required != Some(false));
            if !p.absent && (query.args == Some(false) || !possible) {
                return Err(CONFLICT);
            }
        }
        Ok(query)
    }

    pub(super) fn has_filters(&self) -> bool {
        !self.tags.is_empty()
            || !self.parameters.is_empty()
            || self.args.is_some()
            || self.required.is_some()
    }

    pub(super) fn matches(&self, workflow: &Workflow) -> bool {
        self.args.is_none_or(|yes| yes != workflow.args.is_empty())
            && self
                .required
                .is_none_or(|yes| yes == workflow.args.iter().any(|arg| arg.default.is_none()))
            && self
                .parameters
                .iter()
                .all(|(name, p)| p.matches(name, workflow))
            && self.tags.iter().all(|(label, positive)| {
                workflow
                    .tags
                    .iter()
                    .any(|tag| tag.eq_ignore_ascii_case(label))
                    == *positive
            })
    }
}

/// Never reinterpret a full-width space in a quoted field or fuzzy text.
pub(super) fn normalize_spaces(input: &mut String) {
    if !input.contains('　') {
        return;
    }
    let Ok(query) = Query::parse(input) else {
        return;
    };
    if query.has_filters()
        && !query.tags.iter().any(|(tag, _)| tag.contains('　'))
        && !query.parameters.keys().any(|name| name.contains('　'))
    {
        let end = input.len() - query.text.len();
        let normalized = input[..end].replace('　', " ");
        input.replace_range(..end, &normalized);
    }
}
