//! Leading workflow filters. The remaining text is passed unchanged to the
//! shared fuzzy picker, including whitespace in a plain search.

use super::Workflow;

#[derive(Default)]
pub(super) struct Query<'a> {
    pub(super) text: &'a str,
    tags: Vec<(&'a str, bool)>,
    args: Option<bool>,
    required: Option<bool>,
}

const INVALID_TAG: &str = r#"Use tag:git or tag:"code review"."#;
const INVALID_HAS: &str = "Use has:args or has:required.";
const CONFLICT: &str = "Conflicting workflow filters.";
const SPACES: [char; 2] = [' ', '　'];

fn value(input: &str, tag: bool) -> Result<(&str, &str), &'static str> {
    if tag {
        let mut chars = input.chars();
        let close = match chars.next() {
            Some('"') => Some('"'),
            Some('“') => Some('”'),
            Some('「') => Some('」'),
            Some('『') => Some('』'),
            _ => None,
        };
        if let Some(close) = close {
            let (label, rest) = chars.as_str().split_once(close).ok_or(INVALID_TAG)?;
            if label.trim().is_empty() || (!rest.is_empty() && !rest.starts_with(SPACES)) {
                return Err(INVALID_TAG);
            }
            return Ok((label, rest));
        }
    }
    let (word, rest) = input.split_once(SPACES).unwrap_or((input, ""));
    if tag && (word.is_empty() || word.contains(['"', '“', '”', '「', '」', '『', '』'])) {
        return Err(INVALID_TAG);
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
            let tag = field.eq_ignore_ascii_case("tag") || field == "标签";
            if !tag && !field.eq_ignore_ascii_case("has") && field != "有" {
                break;
            }
            // Only escape a recognized operator. A normal backslash (such
            // as the first character of a path) remains searchable.
            if token.len() != rest.len() {
                query.text = token;
                break;
            }
            let (term, rest) = value(tail, tag)?;
            if tag {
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
            } else {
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
            query.text = rest.trim_start_matches(SPACES);
        }
        if query.args == Some(false) && query.required == Some(true) {
            return Err(CONFLICT);
        }
        Ok(query)
    }

    pub(super) fn has_filters(&self) -> bool {
        !self.tags.is_empty() || self.args.is_some() || self.required.is_some()
    }

    pub(super) fn matches(&self, workflow: &Workflow) -> bool {
        self.args.is_none_or(|yes| yes != workflow.args.is_empty())
            && self
                .required
                .is_none_or(|yes| yes == workflow.args.iter().any(|arg| arg.default.is_none()))
            && self.tags.iter().all(|(label, positive)| {
                workflow
                    .tags
                    .iter()
                    .any(|tag| tag.eq_ignore_ascii_case(label))
                    == *positive
            })
    }
}

/// Never reinterpret a full-width space in a quoted tag or fuzzy text.
pub(super) fn normalize_spaces(input: &mut String) {
    if !input.contains('　') {
        return;
    }
    let Ok(query) = Query::parse(input) else {
        return;
    };
    if query.has_filters() && !query.tags.iter().any(|(tag, _)| tag.contains('　')) {
        let end = input.len() - query.text.len();
        let normalized = input[..end].replace('　', " ");
        input.replace_range(..end, &normalized);
    }
}
