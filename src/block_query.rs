//! Metadata prefixes for a validated block search. Borrow the search suffix
//! verbatim so the existing literal and regex matchers keep their semantics.

use crate::block_numbers::{parse_exit, parse_id, parse_time, NumberFilter};

#[derive(Clone, Copy, Debug)]
enum Directory<'a> {
    Missing,
    Exact(&'a str),
}

#[derive(Debug, Default)]
pub(crate) struct Query<'a> {
    pub text: &'a str,
    id: Option<NumberFilter>,
    exit: Option<NumberFilter>,
    time: Option<NumberFilter>,
    cwd: Option<Directory<'a>>,
}

impl Query<'_> {
    pub fn filters_time(&self) -> bool {
        self.time.is_some()
    }

    pub fn has_filters(&self) -> bool {
        self.id.is_some() || self.exit.is_some() || self.time.is_some() || self.cwd.is_some()
    }

    pub fn matches(
        &self,
        id: u64,
        exit: Option<i32>,
        duration_ms: Option<u64>,
        cwd: Option<&str>,
    ) -> bool {
        self.id.as_ref().is_none_or(|f| f.matches(Some(id.into())))
            && self
                .exit
                .as_ref()
                .is_none_or(|f| f.matches(exit.map(i128::from)))
            && self
                .time
                .as_ref()
                .is_none_or(|f| f.matches(duration_ms.map(i128::from)))
            && self.cwd.is_none_or(|dir| match dir {
                Directory::Missing => cwd.is_none(),
                Directory::Exact(path) => cwd == Some(path),
            })
    }
}

fn word(input: &str) -> (&str, &str) {
    input.split_at(input.find(char::is_whitespace).unwrap_or(input.len()))
}

fn directory(input: &str) -> Result<(Directory<'_>, &str), &'static str> {
    const INVALID: &str = r#"Use @cwd:/work, @cwd:"/my dir" or @cwd:unknown."#;
    // Quotes delimit the entire path. Never expand escapes, resolve aliases,
    // or interpret a recorded directory on the machine running the browser.
    let (path, rest) = if let Some(quoted) = input.strip_prefix('"') {
        let (path, rest) = quoted.split_once('"').ok_or(INVALID)?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return Err(INVALID);
        }
        (path, rest)
    } else {
        let (path, rest) = word(input);
        if path == "unknown" {
            return Ok((Directory::Missing, rest));
        }
        if path.contains('"') {
            return Err(INVALID);
        }
        (path, rest)
    };
    if path.trim().is_empty()
        || path.contains('\u{fffd}')
        || !jterm_core::execution_journal::is_valid_jsh_cwd(path)
    {
        return Err(INVALID);
    }
    Ok((Directory::Exact(path), rest))
}

fn set_once<T>(field: &mut Option<T>, value: T) -> Result<(), &'static str> {
    if field.is_some() {
        return Err("Use each filter once, e.g. @id:1..3 @exit:1.");
    }
    *field = Some(value);
    Ok(())
}

pub(crate) fn parse(input: &str) -> Result<Query<'_>, &'static str> {
    let mut query = Query {
        text: input,
        ..Query::default()
    };
    while let Some(prefix) = query.text.trim_start().strip_prefix('@') {
        if prefix.starts_with('@') {
            query.text = prefix;
            break;
        }
        let Some((field, input)) = prefix.split_once([':', '：']) else {
            break;
        };
        let rest = if matches!(field, "cwd" | "目录") {
            let (dir, rest) = directory(input)?;
            set_once(&mut query.cwd, dir)?;
            rest
        } else {
            let (value, rest) = word(input);
            match field {
                "id" | "编号" => set_once(&mut query.id, parse_id(value)?)?,
                "exit" | "退出码" => set_once(&mut query.exit, parse_exit(value)?)?,
                "time" | "耗时" => set_once(&mut query.time, parse_time(value)?)?,
                _ => break,
            }
            rest
        };
        query.text = rest.trim_start();
    }
    Ok(query)
}

#[cfg(test)]
mod tests {
    use super::*;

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
