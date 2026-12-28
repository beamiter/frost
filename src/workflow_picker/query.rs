//! Leading workflow filters. The remaining text is passed unchanged to the
//! shared fuzzy picker, including whitespace in a plain search.

use super::Workflow;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Query<'a> {
    pub(super) text: &'a str,
    tags: Vec<(&'a str, bool)>,
    parameters: BTreeMap<&'a str, ParameterFilter>,
    fragments: BTreeMap<TextField, BTreeMap<String, bool>>,
    args: Option<bool>,
    required: Option<bool>,
}

const INVALID_TAG: &str = r#"Use tag:git or tag:"code review"."#;
const INVALID_FRAGMENT: &str = r#"Use name:build, desc:local or cmd:"cargo test"."#;
const INVALID_PARAMETER: &str = "Use arg:target, required:target or optional:target.";
const INVALID_HAS: &str = "Use has:args or has:required.";
const CONFLICT: &str = "Conflicting workflow filters.";
const SPACES: [char; 2] = [' ', '　'];

// Inspect cheaper metadata before potentially long commands. Ordered fields
// and deduplicated needles give the same scan cost for reordered prefixes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TextField {
    Name,
    Description,
    Command,
}

// A library can contain 64 MiB of commands and a valid pasted query can
// contain hundreds of exclusions. Charge one field length per literal test.
const MAX_SCAN_BYTES: usize = 256 * 1024 * 1024;
const SCAN_LIMIT: &str = "Too much text to search. Narrow the library or use fewer filters.";

#[derive(Default)]
pub(super) struct Scan {
    bytes: usize,
    // One reusable scratch allocation per ranking, never a second command
    // library. No command is read unless explicitly requested via cmd:.
    lower: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Text(TextField),
    Tag,
    Has,
    Arg,
    Required,
    Optional,
}

impl Field {
    fn parse(name: &str) -> Option<Self> {
        [
            ("name", "名称", Self::Text(TextField::Name)),
            ("desc", "描述", Self::Text(TextField::Description)),
            ("cmd", "命令", Self::Text(TextField::Command)),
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
        Field::Text(_) => INVALID_FRAGMENT,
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
                Field::Text(field) => {
                    let terms = query.fragments.entry(field).or_default();
                    let needle = term.to_ascii_lowercase();
                    // A required phrase cannot contain an excluded phrase.
                    if terms.iter().any(|(old, &include)| {
                        if positive {
                            !include && needle.contains(old)
                        } else {
                            include && old.contains(&needle)
                        }
                    }) {
                        return Err(CONFLICT);
                    }
                    terms.insert(needle, positive);
                }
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
            || !self.fragments.is_empty()
            || self.args.is_some()
            || self.required.is_some()
    }

    fn matches_metadata(&self, workflow: &Workflow) -> bool {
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

    pub(super) fn matches(
        &self,
        workflow: &Workflow,
        scan: &mut Scan,
    ) -> Result<bool, &'static str> {
        if !self.matches_metadata(workflow) {
            return Ok(false);
        }
        for (field, terms) in &self.fragments {
            let original = match field {
                TextField::Name => &workflow.name,
                TextField::Description => &workflow.description,
                TextField::Command => &workflow.command,
            };
            scan.lower.clear();
            scan.lower.push_str(original);
            scan.lower.make_ascii_lowercase();
            for (needle, &include) in terms {
                scan.bytes += original.len();
                if scan.bytes > MAX_SCAN_BYTES {
                    return Err(SCAN_LIMIT);
                }
                if scan.lower.contains(needle) != include {
                    return Ok(false);
                }
            }
        }
        Ok(true)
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
        && !query
            .fragments
            .values()
            .any(|terms| terms.keys().any(|part| part.contains('　')))
    {
        let end = input.len() - query.text.len();
        let normalized = input[..end].replace('　', " ");
        input.replace_range(..end, &normalized);
    }
}
