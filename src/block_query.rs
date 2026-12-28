//! Metadata prefixes shared by command blocks and history. Borrow the search
//! suffix verbatim so literal, fuzzy and regex matching keep their semantics.

#[path = "../vendor/history_age.rs"]
#[allow(
    dead_code,
    reason = "The common history helper also serves other terminal hosts"
)]
pub(crate) mod history_age;
use crate::block_numbers::{
    parse_age, parse_count, parse_exit, parse_id, parse_time, NumberFilter,
};

#[derive(Clone, Copy, Debug)]
enum Directory<'a> {
    Missing,
    Exact(&'a str),
    Tree(&'a str),
}

impl Directory<'_> {
    fn matches(self, cwd: Option<&str>, valid_tree: &mut Option<bool>) -> bool {
        match self {
            Self::Missing => cwd.is_none_or(|path| path.trim().is_empty()),
            Self::Exact(path) => cwd == Some(path),
            Self::Tree(root) => cwd.is_some_and(|path| {
                // A valid root and a component boundary make validation of
                // the remaining tail equivalent to validating the whole path.
                // Cache it across overlapping roots on the same record.
                if path == root {
                    return true;
                }
                let Some(rest) = path.strip_prefix(root) else {
                    return false;
                };
                let tail = if root == "/" {
                    rest
                } else if let Some(tail) = rest.strip_prefix('/') {
                    tail
                } else {
                    return false;
                };
                *valid_tree.get_or_insert_with(|| valid_tree_tail(tail))
            }),
        }
    }
}

/// One positive predicate per field, plus any number of exclusions. The
/// ordinary positive-only path does not allocate. Unknown values are excluded
/// only when a predicate actually matches them, e.g. -@exit:unknown.
#[derive(Debug)]
struct Conditions<T> {
    required: Option<T>,
    excluded: Vec<T>,
}

impl<T> Default for Conditions<T> {
    fn default() -> Self {
        Self {
            required: None,
            excluded: Vec::new(),
        }
    }
}

impl<T> Conditions<T> {
    fn active(&self) -> bool {
        self.required.is_some() || !self.excluded.is_empty()
    }

    fn add(&mut self, value: T, exclude: bool) -> Result<(), &'static str> {
        if exclude {
            self.excluded.push(value);
        } else if self.required.is_some() {
            return Err("Use each positive filter once, e.g. @exit:1 @cwd:/work.");
        } else {
            self.required = Some(value);
        }
        Ok(())
    }

    fn accepts(&self, mut matches: impl FnMut(&T) -> bool) -> bool {
        self.required.as_ref().is_none_or(&mut matches) && !self.excluded.iter().any(matches)
    }
}

impl Conditions<NumberFilter> {
    fn matches(&self, value: Option<i128>) -> bool {
        self.accepts(|filter| filter.matches(value))
    }
}

#[derive(Debug, Default)]
pub(crate) struct Query<'a> {
    pub text: &'a str,
    id: Conditions<NumberFilter>,
    exit: Conditions<NumberFilter>,
    time: Conditions<NumberFilter>,
    age: Conditions<NumberFilter>,
    age_window: history_age::Window,
    command: Conditions<&'a str>,
    contains: Conditions<&'a str>,
    excluded_fragments: Option<regex::Regex>,
    /// Applied by the history picker after per-run predicates.
    count: Conditions<NumberFilter>,
    cwd: Conditions<Directory<'a>>,
}

/// Freeze elapsed-time filters for one picker lifetime, even across a refresh.
pub(crate) fn opened_at_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
}

/// Both values are Unix milliseconds. If the clock appears to run backwards,
/// the elapsed time is unknown, even for a new completion while the picker is open.
pub(crate) fn age_ms(opened_at_ms: Option<u64>, end_time_ms: Option<u64>) -> Option<u64> {
    opened_at_ms?.checked_sub(end_time_ms?)
}

/// Display completed units only. Matching always uses raw milliseconds.
pub(crate) fn age_label(age: u64) -> String {
    use crate::block_numbers::{DAY_MS, HOUR_MS, MINUTE_MS};
    match age {
        0..=999 => "now".into(),
        n if n < MINUTE_MS => format!("{}s", n / 1000),
        n if n < HOUR_MS => format!("{}m", n / MINUTE_MS),
        n if n < DAY_MS => format!("{}h", n / HOUR_MS),
        n => format!("{}d", n / DAY_MS),
    }
}

impl Query<'_> {
    pub fn filters_age(&self) -> bool {
        self.age.active() || self.age_window.active()
    }

    pub fn filters_time(&self) -> bool {
        self.time.active()
    }

    pub fn filters_count(&self) -> bool {
        self.count.active()
    }

    pub fn matches_count(&self, runs: usize) -> bool {
        self.count.matches(Some(runs as i128))
    }

    pub fn has_filters(&self) -> bool {
        self.id.active()
            || self.exit.active()
            || self.time.active()
            || self.age.active()
            || self.age_window.active()
            || self.command.active()
            || self.contains.active()
            || self.count.active()
            || self.cwd.active()
    }

    pub fn matches(
        &self,
        id: u64,
        exit: Option<i32>,
        duration_ms: Option<u64>,
        cwd: Option<&str>,
    ) -> bool {
        self.id.matches(Some(id.into()))
            && self.time.matches(duration_ms.map(i128::from))
            && self.matches_context(exit, cwd)
    }

    pub fn matches_history(&self, exit: i32, cwd: Option<&str>, age_ms: Option<u64>) -> bool {
        self.matches_age(age_ms) && self.matches_context(Some(exit), cwd)
    }

    pub fn matches_age(&self, age_ms: Option<u64>) -> bool {
        self.age.matches(age_ms.map(i128::from)) && self.age_window.matches(age_ms, Some(0))
    }

    /// Literal leading words and substrings, independent of the suffix search.
    /// Do not interpret shell syntax, aliases, assignments or executable paths.
    pub fn matches_command(&self, command: Option<&str>) -> bool {
        if !self.command.active() && !self.contains.active() {
            return true;
        }
        let Some(command) = command else {
            return self.command.required.is_none() && self.contains.required.is_none();
        };
        if self.command.active() {
            let start = command.trim_start();
            if !self.command.accepts(|&prefix| {
                start
                    .strip_prefix(prefix)
                    .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
            }) {
                return false;
            }
        }
        if let Some(excluded) = &self.excluded_fragments {
            self.contains.required.is_none_or(|s| command.contains(s))
                && !excluded.is_match(command)
        } else {
            self.contains.accepts(|&s| command.contains(s))
        }
    }

    fn matches_context(&self, exit: Option<i32>, cwd: Option<&str>) -> bool {
        let mut valid_tree = None;
        self.exit.matches(exit.map(i128::from))
            && self.cwd.accepts(|dir| dir.matches(cwd, &mut valid_tree))
    }
}

fn word(input: &str) -> (&str, &str) {
    input.split_at(input.find(char::is_whitespace).unwrap_or(input.len()))
}

// Validate only the path after a known slash. An empty suffix or one
// trailing slash is valid. Never collapse "." or ".." or resolve symlinks.
// Stored history paths can be longer than the OSC 133 query budget.
fn valid_tree_tail(tail: &str) -> bool {
    !tail
        .split_terminator('/')
        .any(|part| matches!(part, "" | "." | ".."))
        && !tail.chars().any(|ch| {
            ch.is_control()
                || ch == '\u{fffd}'
                || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
        })
}

// Quotes delimit a whole value. Never expand escapes or resolve aliases.
fn quoted_value<'a>(
    input: &'a str,
    invalid: &'static str,
) -> Result<(&'a str, &'a str), &'static str> {
    let quoted = input
        .strip_prefix('"')
        .map(|s| (s, '"'))
        .or_else(|| input.strip_prefix('“').map(|s| (s, '”')));
    if let Some((quoted, closing)) = quoted {
        let (value, rest) = quoted.split_once(closing).ok_or(invalid)?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return Err(invalid);
        }
        Ok((value, rest))
    } else {
        let (value, rest) = word(input);
        if value.contains('"') {
            return Err(invalid);
        }
        Ok((value, rest))
    }
}

fn command_value(input: &str, fragment: bool) -> Result<(&str, &str), &'static str> {
    let invalid = if fragment {
        r#"Use @contains:--lib or @contains:"test --lib" for literal command text."#
    } else {
        r#"Use @cmd:git or @cmd:"cargo test" for literal leading words."#
    };
    let (value, rest) = quoted_value(input, invalid)?;
    if value.is_empty()
        || value.trim() != value
        || value.chars().any(|ch| {
            ch.is_control()
                || ch == '\u{fffd}'
                || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
                || (ch.is_whitespace() && ch != ' ')
        })
        || (!input.starts_with(['"', '“']) && value.contains(['“', '”']))
    {
        return Err(invalid);
    }
    Ok((value, rest))
}

fn directory(input: &str, tree: bool) -> Result<(Directory<'_>, &str), &'static str> {
    let invalid = if tree {
        r#"Use @tree:/work or @tree:"/my dir" without . or .. components or repeated slashes."#
    } else {
        r#"Use @cwd:/work, @cwd:"/my dir" or @cwd:unknown."#
    };
    let (path, rest) = quoted_value(input, invalid)?;
    if !tree && path == "unknown" && input.starts_with("unknown") {
        return Ok((Directory::Missing, rest));
    }
    if path.trim().is_empty()
        || path.contains('\u{fffd}')
        || !jterm_core::execution_journal::is_valid_jsh_cwd(path)
    {
        return Err(invalid);
    }
    if !tree {
        return Ok((Directory::Exact(path), rest));
    }
    if !path.strip_prefix('/').is_some_and(valid_tree_tail) {
        return Err(invalid);
    }
    let root = if path == "/" {
        path
    } else {
        path.strip_suffix('/').unwrap_or(path)
    };
    Ok((Directory::Tree(root), rest))
}

pub(crate) fn parse(input: &str) -> Result<Query<'_>, &'static str> {
    parse_prefixes(input, true)
}

pub(crate) fn parse_history(input: &str) -> Result<Query<'_>, &'static str> {
    parse_prefixes(input, false)
}

pub(crate) fn normalize_history_spaces(input: &mut String) {
    normalize_prefix_spaces(input, false);
}

pub(crate) fn normalize_block_spaces(input: &mut String) {
    normalize_prefix_spaces(input, true);
}

// Call only on inputs within the picker's byte budget, before the single-line
// sanitizer. A valid prefix can contain U+3000 only as a separator. Both
// directory and command validation reject it in quoted values. Never rewrite the search text.
fn normalize_prefix_spaces(input: &mut String, blocks: bool) {
    if !input.contains('　') {
        return;
    }
    let Ok(query) = parse_prefixes(input, blocks) else {
        return;
    };
    if query.has_filters() {
        let start = input.len() - input.trim_start().len();
        let end = input.len() - query.text.len();
        let prefix = &input[start..end];
        if prefix.contains('　') {
            let normalized = prefix.replace('　', " ");
            input.replace_range(start..end, &normalized);
        }
    }
}

fn parse_prefixes(input: &str, blocks: bool) -> Result<Query<'_>, &'static str> {
    let mut query = Query {
        text: input,
        ..Query::default()
    };
    loop {
        let token = query.text.trim_start();
        if !blocks {
            if let Some((field, values)) = token.split_once([':', '：']) {
                if history_age::is_key(field) {
                    let (value, rest) = word(values);
                    if !query.age_window.add(field, value) {
                        return Err(history_age::HINT);
                    }
                    query.text = rest.trim_start();
                    continue;
                }
            }
        }
        let (prefix, exclude) = if let Some(prefix) = token.strip_prefix("-@") {
            (prefix, true)
        } else if let Some(prefix) = token.strip_prefix('@') {
            // Escape the entire remaining suffix: @@cmd:x -> @cmd:x,
            // @-@cmd:x -> -@cmd:x. Keep regex and literal bytes unchanged.
            if prefix.starts_with('@') || prefix.starts_with("-@") {
                query.text = prefix;
                break;
            }
            (prefix, false)
        } else {
            break;
        };
        let Some((field, input)) = prefix.split_once([':', '：']) else {
            break;
        };
        let tree = matches!(field, "tree" | "目录树");
        let rest = if tree || matches!(field, "cwd" | "目录") {
            if !exclude && query.cwd.required.is_some() {
                return Err("Use only one positive directory filter, @cwd or @tree.");
            }
            let (dir, rest) = directory(input, tree)?;
            query.cwd.add(dir, exclude)?;
            rest
        } else if matches!(field, "cmd" | "命令") {
            let (prefix, rest) = command_value(input, false)?;
            query.command.add(prefix, exclude)?;
            rest
        } else if matches!(field, "contains" | "包含") {
            let (fragment, rest) = command_value(input, true)?;
            query.contains.add(fragment, exclude)?;
            rest
        } else {
            let (value, rest) = word(input);
            match field {
                "id" | "编号" if blocks => query.id.add(parse_id(value)?, exclude)?,
                "exit" | "退出码" => query.exit.add(parse_exit(value)?, exclude)?,
                "time" | "耗时" if blocks => query.time.add(parse_time(value)?, exclude)?,
                "count" | "次数" if !blocks => query.count.add(parse_count(value)?, exclude)?,
                "age" | "距今" => query.age.add(parse_age(value)?, exclude)?,
                _ => break,
            }
            rest
        };
        query.text = rest.trim_start();
    }
    // A pasted query can contain hundreds of exclusions. Scan each command
    // once for their union instead of rescanning the whole history per term.
    // Keep the usual short lists on the allocation-free str::contains path.
    if query.contains.excluded.len() >= 8 {
        let mut pattern = String::new();
        for fragment in &query.contains.excluded {
            if !pattern.is_empty() {
                pattern.push('|');
            }
            pattern.push_str(&regex::escape(fragment));
        }
        query.excluded_fragments =
            Some(regex::Regex::new(&pattern).map_err(|_| "Use fewer -@contains filters.")?);
    }
    Ok(query)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_relative_aliases_intersect_legacy_age_and_preserve_literal_suffix() {
        let q = parse_history("within:24h older:1h @exit:1 cargo older:7d").unwrap();
        assert_eq!(q.text, "cargo older:7d");
        assert!(q.filters_age() && q.has_filters());
        assert!(q.matches_history(1, None, Some(3_600_001)));
        assert!(q.matches_history(1, None, Some(86_400_000)));
        assert!(!q.matches_history(1, None, Some(3_600_000)));
        assert!(!q.matches_history(1, None, None));
        let q = parse_history("近：24小时 早于：1小时 @age:<12h git").unwrap();
        assert!(q.matches_history(0, None, Some(7_200_000)));
        assert!(!q.matches_history(0, None, Some(43_200_000)));
        assert_eq!(parse("within:24h git").unwrap().text, "within:24h git");
        assert_eq!(
            parse_history("@@age:2d older:7d").unwrap().text,
            "@age:2d older:7d"
        );
        for raw in [
            "within:",
            "older:0h",
            "-within:24h",
            "早于：7日",
            "within:1h30m",
        ] {
            assert!(parse_history(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn exclusions_share_aliases_word_boundaries_and_tree_semantics() {
        for parse in [parse, parse_history] {
            let query = parse(concat!(
                r#"-@命令：“cargo fmt”　@cmd:cargo -@cmd:"cargo test" "#,
                r#"@tree:/work -@目录树：/work/vendor -@cwd:/work ^err\s+[0-9]+$  "#
            ))
            .unwrap();
            assert_eq!(query.text, r"^err\s+[0-9]+$  ");
            assert!(query.matches_command(Some("  cargo test-next")));
            assert!(!query.matches_command(Some("cargo test --lib")));
            assert!(!query.matches_command(Some("cargo fmt")));
            assert!(!query.matches_command(Some("echo cargo")));
            assert!(!query.matches_command(None));
            for (cwd, wanted) in [
                ("/work", false),
                ("/work/vendor", false),
                ("/work/vendor/pkg", false),
                ("/work/vendorized", true),
                ("/work/src", true),
                ("/worker", false),
                ("/work/vendorized/../other", false),
            ] {
                assert_eq!(query.matches_context(Some(1), Some(cwd)), wanted, "{cwd}");
            }
            let missing = parse(r#"-@cwd:unknown -@cwd:"unknown" -@cmd:git"#).unwrap();
            assert!(missing.has_filters() && missing.matches_command(None));
            let unknown = parse("@cwd:unknown").unwrap();
            for cwd in [None, Some(""), Some("    ")] {
                assert!(unknown.matches_context(None, cwd));
                assert!(!missing.matches_context(None, cwd));
            }
            assert!(!unknown.matches_context(None, Some("/work/ ")));
            assert!(!missing.matches_context(None, Some("unknown")));
            assert!(missing.matches_context(None, Some("/work")));
        }
    }

    #[test]
    fn unknown_metadata_survives_only_non_matching_exclusions() {
        let q =
            parse("-@exit:0 -@退出码：-2..-1 -@编号：2 -@id:4..5 -@耗时：<1s -@age:>1d").unwrap();
        assert!(q.filters_age() && q.filters_time());
        assert!(q.matches(1, None, None, None));
        assert!(q.matches(1, Some(101), Some(1000), None));
        assert!(!q.matches(1, Some(0), None, None));
        assert!(!q.matches(1, Some(-2), None, None));
        assert!(!q.matches(2, None, None, None));
        assert!(!q.matches(5, None, None, None));
        assert!(!q.matches(1, None, Some(999), None));
        assert!(q.matches_age(None) && q.matches_age(Some(86_400_000)));
        assert!(!q.matches_age(Some(86_400_001)));
        let known = parse("-@exit:unknown -@time:unknown -@距今：unknown").unwrap();
        assert!(!known.matches(1, None, Some(0), None));
        assert!(!known.matches(1, Some(0), None, None));
        assert!(!known.matches_age(None));
        assert!(known.matches(1, Some(0), Some(0), None));
    }

    #[test]
    fn leading_exclusion_escape_preserves_suffix_and_unsupported_fields() {
        for parse in [parse, parse_history] {
            for raw in [
                "-@other:x -@exit:0",
                "text -@exit:1",
                "-@cmd",
                "--@cmd:x",
                "a-@cmd:git",
            ] {
                let query = parse(raw).unwrap();
                assert_eq!(query.text, raw);
                assert!(!query.has_filters());
            }
            assert_eq!(
                parse("@-@cmd:git -@exit:0  ").unwrap().text,
                "-@cmd:git -@exit:0  "
            );
            assert_eq!(parse("-@exit:0 @@cmd:git").unwrap().text, "@cmd:git");
            assert_eq!(parse("-@exit:0 @-@exit:").unwrap().text, "-@exit:");
            for raw in [
                "-@exit:",
                "-@命令：“bad",
                "-@tree:unknown",
                "-@目录：",
                "-@age:1d..1s",
                "-@cmd:git @cmd:ls @cmd:git",
                "-@cwd:/src @tree:/work @cwd:/work",
            ] {
                assert!(parse(raw).is_err(), "{raw}");
            }
        }
        assert_eq!(
            parse_history("-@id:3 -@time:2s").unwrap().text,
            "-@id:3 -@time:2s"
        );
        assert_eq!(parse("-@count:2").unwrap().text, "-@count:2");
        assert!(parse_history("-@count:bad").is_err());
        for normalize in [normalize_history_spaces, normalize_block_spaces] {
            let mut raw = "-@目录：unknown　-@命令：“git log”　@-@exit:0　text".to_owned();
            normalize(&mut raw);
            assert_eq!(raw, "-@目录：unknown -@命令：“git log” @-@exit:0　text");
        }
    }

    #[test]
    fn mixed_prefixes_intersect_and_leave_the_regex_untouched() {
        let query =
            parse(r#"  @编号:1..3　@exit：1 @耗时：>=1.5s @cwd:"/work/my dir" ^err\s+@id:4$  "#)
                .unwrap();
        let cwd = Some("/work/my dir");
        assert!(query.has_filters());
        assert_eq!(query.text, r"^err\s+@id:4$  ");
        assert!(query.matches(1, Some(1), Some(1500), cwd));
        assert!(query.matches(3, Some(1), Some(1600), cwd));
        assert!(!query.matches(4, Some(1), Some(1500), cwd));
        assert!(!query.matches(1, Some(0), Some(1500), cwd));
        assert!(!query.matches(1, Some(1), Some(1499), cwd));
        assert!(!query.matches(1, Some(1), None, cwd));
        assert!(!query.matches(1, Some(1), Some(1500), None));
    }

    #[test]
    fn only_known_leading_fields_are_special() {
        for raw in [
            "",
            "  ",
            "  @user:foo @exit:1  ",
            "@id",
            "@Exit:1",
            "@exit :1",
            r"^\s+@id:1..3$",
            r"  \@cwd:/work",
            "error @time: @exit:1",
            "user@example.com",
        ] {
            let query = parse(raw).unwrap();
            assert_eq!(query.text, raw);
            assert!(!query.has_filters());
            assert!(query.matches(1, None, None, None));
        }
        let escaped = parse("@@exit:1 @cwd:/work").unwrap();
        assert_eq!(escaped.text, "@exit:1 @cwd:/work");
        assert!(!escaped.has_filters());
        let query = parse(" @id:3  @@time:1s @cwd:").unwrap();
        assert_eq!(query.text, "@time:1s @cwd:");
        assert!(query.matches(3, None, None, None));
        assert!(!query.matches(2, None, None, None));
        assert_eq!(
            parse("@exit:1 @other:q @id:").unwrap().text,
            "@other:q @id:"
        );
    }

    #[test]
    fn directory_matching_is_literal_and_missing_is_explicit() {
        let query = parse("@目录：/work　").unwrap();
        assert_eq!(query.text, "");
        assert!(query.matches(1, None, None, Some("/work")));
        for other in ["/Work", "/work/", "/work/src", "/tmp/../work", "/work "] {
            assert!(!query.matches(1, None, None, Some(other)));
        }
        let quoted = parse(r#"@cwd:"/x\y:目录 @exit:0 " find"#).unwrap();
        assert_eq!(quoted.text, "find");
        assert!(quoted.matches(1, None, None, Some(r"/x\y:目录 @exit:0 ")));
        let missing = parse("@退出码：unknown @time:unknown @目录:unknown").unwrap();
        assert!(missing.matches(1, None, None, None));
        assert!(!missing.matches(1, Some(0), None, None));
        assert!(!missing.matches(1, None, Some(0), None));
        assert!(!missing.matches(1, None, None, Some("unknown")));
        let literal = parse(r#"@cwd:"unknown""#).unwrap();
        assert!(literal.matches(1, None, None, Some("unknown")));
        assert!(!literal.matches(1, None, None, None));
    }

    #[test]
    fn project_tree_matches_whole_components_in_blocks_and_history() {
        for input in ["@tree:/work", "@目录树：/work/", r#"@tree:"/work/""#] {
            let blocks = parse(input).unwrap();
            let history = parse_history(input).unwrap();
            assert!(blocks.has_filters() && history.has_filters());
            assert_eq!(history.text, "");
            for (cwd, expected) in [
                (None, false),
                (Some("/work"), true),
                (Some("/work/"), true),
                (Some("/work/子 目录/代码"), true),
                (Some("/work/.git/../other"), false),
                (Some("/work/.git/refs/"), true),
                (Some("/work/..cache"), true),
                (Some("/worker"), false),
                (Some("/work-2"), false),
                (Some("/work子"), false),
                (Some("/Work"), false),
                (Some("/tmp/work"), false),
            ] {
                assert_eq!(
                    blocks.matches(0, None, None, cwd),
                    expected,
                    "{input} {cwd:?}"
                );
                assert_eq!(
                    history.matches_history(0, cwd, None),
                    expected,
                    "{input} {cwd:?}"
                );
            }
        }
    }

    #[test]
    fn root_tree_rejects_ambiguous_queries_and_recorded_paths() {
        let all = parse_history("@tree:/").unwrap();
        let deep = format!("/work/{}", "module/".repeat(700));
        assert!(deep.len() > jterm_core::execution_journal::MAX_CWD_BYTES);
        assert!(parse_history("@tree:/work")
            .unwrap()
            .matches_history(0, Some(&deep), None));
        for path in ["/", "/tmp/", "/目录/文件", "/.hidden", "/a/..b"] {
            assert!(all.matches_history(0, Some(path), None), "{path}");
        }
        for path in [
            "",
            "unknown",
            "relative",
            "~/work",
            "//",
            "//host/work",
            "/work//",
            "/work//sub",
            "/.",
            "/work/./sub",
            "/work/..",
            "/work/../sub/",
            "/work/\u{fffd}",
            "/work/\u{fff9}spoof",
            "/work/\n",
        ] {
            let input = format!("@tree:\"{path}\"");
            assert!(parse(&input).is_err(), "{input:?}");
            assert!(parse_history(&input).is_err(), "{input:?}");
            assert!(!all.matches_history(0, Some(path), None), "{path:?}");
        }
        assert!(!all.matches_history(0, None, None));
    }

    #[test]
    fn quoted_prefixes_compose_with_numeric_filters_and_preserve_inner_quotes() {
        let query = parse(r#"@编号:2 @目录树：“/my "dir"” @耗时：>=1s @exit:1 ^a\s+b$"#).unwrap();
        assert_eq!(query.text, r"^a\s+b$");
        let path = Some(r#"/my "dir"/sub"#);
        assert!(query.matches(2, Some(1), Some(1000), path));
        assert!(!query.matches(2, Some(1), Some(999), path));
        let history = parse_history(r#"@退出码：-2..1 @tree:"/my “dir”"  git  log  "#).unwrap();
        assert_eq!(history.text, "git  log  ");
        assert!(history.matches_history(-2, Some("/my “dir”/sub"), None));
        assert!(!history.matches_history(2, Some("/my “dir”/sub"), None));
        assert!(!history.matches_history(0, Some("/my “dir”x"), None));
        let exact = parse_history("@目录：“/my dir/”").unwrap();
        assert!(exact.matches_history(0, Some("/my dir/"), None));
        assert!(!exact.matches_history(0, Some("/my dir"), None));
        assert!(!exact.matches_history(0, Some("/my dir/sub"), None));
        let literal = parse("@cwd:/work/“test”").unwrap();
        assert!(literal.matches(0, None, None, Some("/work/“test”")));
    }

    #[test]
    fn history_only_consumes_supported_leading_filters() {
        for raw in [
            "  ",
            "   grep  abc   ",
            "  @编号：3  ",
            "@id: @cwd:/work",
            " @time:1s",
            "@耗时：bad",
            "@cwd",
            "git @tree:/work",
            "@other:x @exit:0",
        ] {
            let query = parse_history(raw).unwrap();
            assert!(!query.has_filters());
            assert_eq!(query.text, raw);
        }
        let literal = parse_history("@@tree:/work  ").unwrap();
        assert_eq!(literal.text, "@tree:/work  ");
        assert!(!literal.has_filters());
        let query = parse_history("@exit:>=1　@@cwd:/work  ").unwrap();
        assert_eq!(query.text, "@cwd:/work  ");
        assert!(!query.matches_history(0, Some("/work"), None));
        assert!(query.matches_history(1, None, None));
        let missing = parse_history("@cwd:unknown @id:4 @exit:2").unwrap();
        assert_eq!(missing.text, "@id:4 @exit:2");
        assert!(missing.matches_history(0, None, None));
        assert!(!missing.matches_history(2, Some("unknown"), None));
        assert!(!parse_history("@exit:unknown")
            .unwrap()
            .matches_history(0, None, None));
    }

    #[test]
    fn count_is_history_only_and_requires_one_unsigned_predicate() {
        let query = parse_history("@次数：>=3　@exit:1 @@count:4").unwrap();
        assert_eq!(query.text, "@count:4");
        assert!(query.filters_count());
        assert!(query.matches_count(3));
        assert!(!query.matches_count(2));
        assert!(parse_history("@count:0").unwrap().has_filters());
        assert!(!parse_history("@@count:2").unwrap().has_filters());
        for literal in ["@count:2 @exit:1", "@次数：3..1"] {
            assert_eq!(parse(literal).unwrap().text, literal);
        }
        assert_eq!(parse("@exit:1 @count:2").unwrap().text, "@count:2");
        for invalid in [
            "@count:",
            "@count:unknown",
            "@count:-1",
            "@count:+1",
            "@count:1.5",
            "@count:3..2",
            "@count:18446744073709551616",
            "@count:2 @次数:1",
        ] {
            assert!(parse_history(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn command_words_are_anchored_literal_and_keep_the_suffix_verbatim() {
        for parse in [parse, parse_history] {
            let raw = r#"@命令：“cargo test”　@exit:1 ^panic\s+.*$  "#;
            let query = parse(raw).unwrap();
            assert!(query.has_filters());
            assert_eq!(query.text, r"^panic\s+.*$  ");
            for good in ["cargo test", "  cargo test --lib", "cargo test\t--release"] {
                assert!(query.matches_command(Some(good)), "{good}");
            }
            for bad in [
                "cargo Test",
                "cargo test-all",
                "echo cargo test",
                "cargo  test",
                "/bin/cargo test",
            ] {
                assert!(!query.matches_command(Some(bad)), "{bad}");
            }
            assert!(!query.matches_command(None));
            assert!(parse("@cmd:g.t").unwrap().matches_command(Some("g.t show")));
            assert!(!parse("@cmd:g.t").unwrap().matches_command(Some("git show")));
            let literal = parse("@@cmd:git").unwrap();
            assert!(literal.matches_command(None));
            assert_eq!(literal.text, "@cmd:git");
            assert_eq!(parse("@cmd:git @@age:2h").unwrap().text, "@age:2h");
        }
    }

    #[test]
    fn command_fragments_match_literal_interior_text_before_the_suffix_search() {
        for parse in [parse, parse_history] {
            let q = parse(
                r#"@cmd:cargo @包含：“test --lib”　-@contains:--dry-run -@包含：[slow] ^error\s+  "#,
            )
            .unwrap();
            assert!(q.has_filters());
            assert_eq!(q.text, r"^error\s+  ");
            for (command, wanted) in [
                ("  cargo +nightly test --lib --no-run", true),
                ("cargo test --library", true),
                ("cargo test --lib --dry-run", false),
                ("cargo test --lib [slow]", false),
                ("cargo test --lib slow", true),
                ("cargo test  --lib", false),
                ("cargo test --Lib", false),
                ("cargo-nextest --lib", false),
            ] {
                assert_eq!(q.matches_command(Some(command)), wanted, "{command}");
            }
            assert!(!q.matches_command(None));
            let q = parse(r#"@contains:"路径/a.*""#).unwrap();
            assert!(q.has_filters() && q.text.is_empty());
            assert!(q.matches_command(Some("cp ./路径/a.* ./data")));
            assert!(!q.matches_command(Some("cp ./路径/abc ./data")));
            assert!(!q.matches_command(None));
            let q = parse("-@contains:--quiet").unwrap();
            assert!(q.has_filters() && q.matches_command(None));
            assert!(!q.matches_command(Some("test --quiet=true")));
            assert!(q.matches_command(Some("test --QUIET")));
            assert_eq!(parse("@@contains:x").unwrap().text, "@contains:x");
            assert_eq!(parse("@-@包含：x").unwrap().text, "-@包含：x");
            assert_eq!(
                parse("error @contains:x").unwrap().text,
                "error @contains:x"
            );
        }
    }

    #[test]
    fn many_fragment_exclusions_preserve_literal_semantics_and_positive_requirements() {
        let terms = [
            "a|b", ".+", "^$", "x[", "(?i)", r"\d", "附件", "{}", "--quiet",
        ];
        let mut raw = String::new();
        for term in terms {
            raw.push_str(&format!("-@contains:{term} "));
        }
        let required = format!("{raw}@contains:log");
        for parse in [parse, parse_history] {
            let exclude = parse(&raw).unwrap();
            let both = parse(&required).unwrap();
            assert!(exclude.matches_command(None));
            assert!(!both.matches_command(None));
            assert!(exclude.matches_command(Some("echo abc 9")));
            assert!(!both.matches_command(Some("echo abc 9")));
            assert!(both.matches_command(Some("echo abc 9 > log")));
            for term in terms {
                let command = format!("echo {term} > log");
                assert!(!exclude.matches_command(Some(&command)), "{term}");
                assert!(!both.matches_command(Some(&command)), "{term}");
            }
        }
    }

    #[test]
    fn invalid_command_fragments_do_not_broaden_results() {
        for parse in [parse, parse_history] {
            for raw in [
                "@contains:",
                "-@包含：“”",
                r#"@contains:" cargo""#,
                "-@contains:“test”extra",
                "-@contains:\"test",
                "@contains:--\u{202e}no",
                "@contains:\"git\ntest\"",
                "@contains:foo @包含：bar",
            ] {
                assert!(parse(raw).is_err(), "{raw:?}");
            }
        }
        for normalize in [normalize_history_spaces, normalize_block_spaces] {
            let mut raw = "@包含：“test --lib”　-@contains:--quiet　a　b".to_owned();
            normalize(&mut raw);
            assert_eq!(raw, "@包含：“test --lib” -@contains:--quiet a　b");
        }
    }

    #[test]
    fn command_prefix_requires_complete_visible_values_and_separators() {
        for raw in [
            "@cmd:",
            "@命令：  ls",
            "@cmd:\"\"",
            "@cmd:\"git",
            "@cmd:git\"",
            "@cmd:“git”x",
            "@cmd:git”",
            "@cmd:\" git\"",
            "@cmd:\"git \"",
            "@cmd:“cargo　test”",
            "@cmd:\"cargo\ntest\"",
            "@cmd:g\u{200b}it",
            "@cmd:g\u{fffd}it",
            "@cmd:ls @命令：ls",
        ] {
            assert!(parse(raw).is_err(), "{raw:?}");
            assert!(parse_history(raw).is_err(), "{raw:?}");
        }
        for normalize in [normalize_history_spaces, normalize_block_spaces] {
            let mut raw = String::from("@cmd:\"cargo test\"　@距今：<1天　two　words");
            normalize(&mut raw);
            assert_eq!(raw, "@cmd:\"cargo test\" @距今：<1天 two　words");
        }
    }

    #[test]
    fn age_intersects_both_history_and_block_filters() {
        let input = "@距今：<24小时　@tree:/work @exit:2 @@age:1d";
        let query = parse_history(input).unwrap();
        assert_eq!(query.text, "@age:1d");
        let cwd = Some("/work/ui");
        assert!(query.matches_history(2, cwd, Some(0)));
        assert!(!query.matches_history(1, cwd, Some(0)));
        assert!(!query.matches_history(2, Some("/worker"), Some(0)));
        assert!(!query.matches_history(2, cwd, None));
        let blocks = parse(input).unwrap();
        assert_eq!(blocks.text, "@age:1d");
        assert!(blocks.matches_age(Some(86_399_999)));
        assert!(!blocks.matches_age(Some(86_400_000)));
        assert!(!blocks.matches_age(None));
        assert!(parse("@age:1d @距今：1天").is_err());
        assert_eq!(parse_history("@@age:1d").unwrap().text, "@age:1d");
        assert!(parse_history("@age:1d @距今：1天").is_err());
        let missing = parse_history("@age:unknown").unwrap();
        assert!(missing.has_filters() && missing.matches_history(0, None, None));
        assert!(!missing.matches_history(0, None, Some(0)));
    }

    #[test]
    fn directory_aliases_share_one_field_and_reject_broken_quotes() {
        for raw in [
            "@tree:",
            "@tree:unknown",
            "@目录树:/work @tree:/work",
            "@tree:/work @目录:unknown",
            "@cwd:/work @tree:/work",
            "@目录树：“/my dir",
            "@cwd:“/work”suffix",
            "@tree:“/work\"",
            "@cwd:\"/work”",
            "@tree:”/work”",
            "@exit:1 @退出码：2",
        ] {
            assert!(parse(raw).is_err(), "{raw:?}");
            assert!(parse_history(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn ideographic_separators_only_change_in_valid_filter_prefixes() {
        for normalize in [normalize_block_spaces, normalize_history_spaces] {
            let mut input = String::from("@目录树：“/my dir”　@退出码：1　git　log");
            normalize(&mut input);
            assert_eq!(input, "@目录树：“/my dir” @退出码：1 git　log");
            let mut input = String::from("@exit:1　");
            normalize(&mut input);
            assert_eq!(input, "@exit:1 ");
            for raw in [
                "git　log",
                "　@tree:/work",
                "@@exit:1　git",
                "@exit:1　@cwd:\"/my　dir\"",
                "@目录树：“/my　dir”",
                "@exit:0　@退出码：1",
            ] {
                let mut input = raw.to_string();
                normalize(&mut input);
                assert_eq!(input, raw);
            }
        }
        let mut input = String::from("@编号：1　@耗时：1s");
        normalize_history_spaces(&mut input);
        assert_eq!(input, "@编号：1　@耗时：1s");
        normalize_block_spaces(&mut input);
        assert_eq!(input, "@编号：1 @耗时：1s");
    }

    #[test]
    fn malformed_or_duplicate_prefixes_never_silently_broaden_the_search() {
        for raw in [
            "@exit:",
            "@time: ",
            "@编号：",
            "@cwd: @exit:1",
            "@cwd:\"\"",
            "@cwd:\"  \"",
            "@cwd:\"/my dir",
            "@cwd:/tmp\"",
            "@cwd:\"/tmp\"tail",
            "@cwd:\"/work\tspace\"",
            "@cwd:/x\u{fffd}",
            "@cwd:/\u{fff9}spoof",
            "@目录:/tmp @cwd:/tmp",
            "@id:1 @编号：1",
            "@exit:1 @退出码:2",
            "@耗时:1s @time:1m",
            "@exit:0 @id:3..1",
        ] {
            assert!(parse(raw).is_err(), "{raw:?}");
        }
    }
}
