//! Ctrl+Shift+L matches tab strip positions and state before scoring the
//! displayed title. Only explicit pane queries can use split header titles.
//! Resolve the privacy mask before asking for any label.
use super::Tab;
use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use std::sync::LazyLock;

/// Both parts survive index shifts. A pane moved into a different tab no
/// longer belongs to the selection, even if its session is still running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub tab_id: usize,
    pub session_id: Option<usize>,
}

impl Target {
    pub fn tab(tab_id: usize) -> Self {
        Self {
            tab_id,
            session_id: None,
        }
    }
}

#[derive(Debug)]
pub(super) struct Hit {
    pub target: Target,
    pub tab_index: usize,
    pub pane_position: Option<usize>,
    pub label: String,
    score: i64,
}

#[derive(Default)]
pub(super) struct TabFilter<'a> {
    index: Option<usize>,
    panes: bool,
    pane_index: Option<usize>,
    zoomed: Option<bool>,
    pinned: Option<bool>,
    marked: Option<bool>,
    split: Option<bool>,
    private: Option<bool>,
    active: Option<bool>,
    title: &'a str,
}

impl<'a> TabFilter<'a> {
    /// Only leading operators are special. Keep the rest of the title intact
    /// so typing spaces in a normal fuzzy query preserves its ranking.
    pub(super) fn parse(query: &'a str) -> Result<Self, &'static str> {
        if crate::review_text::contains_spoofing_or_replacement(query) {
            return Err("Invalid tab filter");
        }
        let mut filter = Self::default();
        let mut rest = query.trim_start_matches(' ');
        while !rest.is_empty() {
            let (token, tail) = rest.split_once(' ').unwrap_or((rest, ""));
            if let Some(number) = token
                .strip_prefix('#')
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            {
                let position = |value: &str| value.parse::<usize>().ok()?.checked_sub(1);
                let tab = if let Some((tab, pane)) = number.split_once('.') {
                    filter.panes = true;
                    filter.pane_index =
                        Some(position(pane).ok_or("Enter a pane number, e.g. #3.2")?);
                    tab
                } else {
                    number
                };
                let index = position(tab).ok_or("Enter a tab number, e.g. #3")?;
                if filter.index.replace(index).is_some() {
                    return Err("Choose one tab number");
                }
            } else if let Some((field, value)) = token.split_once([':', '：']) {
                if field.eq_ignore_ascii_case("pane") || field == "窗格" {
                    filter.panes = true;
                    rest = rest[token.len() - value.len()..].trim_start_matches(' ');
                    break;
                }
                if field.eq_ignore_ascii_case("title") || field == "标题" {
                    rest = rest[token.len() - value.len()..].trim_start_matches(' ');
                    if rest.trim_matches(' ').is_empty() {
                        return Err("Enter a tab title");
                    }
                    break;
                }
                let (field, positive) = field
                    .strip_prefix('-')
                    .map_or((field, true), |name| (name, false));
                if !field.eq_ignore_ascii_case("is") && field != "状态" {
                    break;
                }
                let flag = match value.to_ascii_lowercase().as_str() {
                    "pinned" | "置顶" => &mut filter.pinned,
                    "marked" | "标记" => &mut filter.marked,
                    "split" | "分屏" => &mut filter.split,
                    "zoomed" | "放大" => &mut filter.zoomed,
                    "private" | "隐藏标题" => &mut filter.private,
                    "active" | "当前" => &mut filter.active,
                    _ => return Err("Use is:pinned, marked, split, zoomed, private or active"),
                };
                if flag.replace(positive).is_some_and(|was| was != positive) {
                    return Err("Conflicting tab filters");
                }
            } else {
                break;
            }
            rest = tail.trim_start_matches(' ');
        }
        filter.title = rest;
        Ok(filter)
    }

    fn includes(&self, tab: &Tab, index: usize, active: usize) -> bool {
        self.index.is_none_or(|i| i == index)
            && self.active.is_none_or(|v| v == (index == active))
            && self.pinned.is_none_or(|v| v == tab.pinned)
            && self.marked.is_none_or(|v| v == tab.marked)
            && self.split.is_none_or(|v| v != tab.tree.is_leaf())
            && self.zoomed.is_none_or(|v| v == tab.zoomed)
            && self.private.is_none_or(|v| v == tab.private_title)
    }

    // Bound dynamic programming on long pasted queries against long shell
    // titles, using the same work budget as the history picker.
    fn score(&self, label: &str) -> Option<i64> {
        // Skim owns per-thread scratch buffers. Reuse them across redraws.
        static FULL: LazyLock<SkimMatcherV2> = LazyLock::new(SkimMatcherV2::default);
        static LINEAR: LazyLock<SkimMatcherV2> =
            LazyLock::new(|| SkimMatcherV2::default().element_limit(1));
        let matcher = if label.len().saturating_mul(self.title.len()) > 64 * 1024 {
            &LINEAR
        } else {
            &FULL
        };
        matcher.fuzzy_match(label, self.title)
    }

    pub(super) fn panes(&self) -> bool {
        self.panes
    }

    /// A queued click must still satisfy the current query, including any
    /// positional selector. Only evaluate labels in the clicked tab.
    pub(super) fn restrict_to(mut self, index: usize) -> Option<Self> {
        if self.index.is_some_and(|wanted| wanted != index) {
            return None;
        }
        self.index = Some(index);
        Some(self)
    }

    /// Ordinary queries never walk split trees. For pane queries the ordinal
    /// is the one printed in the header, independent of the session vector.
    pub(super) fn ranked(
        &self,
        tabs: &[Tab],
        active: usize,
        tab_label: impl Fn(usize) -> String,
        session_id: impl Fn(usize) -> Option<usize>,
        pane_label: impl Fn(usize) -> String,
    ) -> Vec<Hit> {
        let mut hits = Vec::new();
        for (index, tab) in tabs.iter().enumerate() {
            if !self.includes(tab, index, active) {
                continue;
            }
            let mut add = |pane_position, session| {
                let mut target = Target::tab(tab.id);
                if let Some(session) = session {
                    let Some(id) = session_id(session) else {
                        return;
                    };
                    target.session_id = Some(id);
                }
                let label = match session {
                    _ if tab.private_title => "Private".to_owned(),
                    Some(session) if !tab.tree.is_leaf() => pane_label(session),
                    _ => tab_label(index),
                };
                let score = if self.title.is_empty() {
                    0
                } else if let Some(score) = self.score(&label) {
                    score
                } else {
                    return;
                };
                hits.push(Hit {
                    target,
                    tab_index: index,
                    pane_position,
                    label,
                    score,
                });
            };
            if self.panes {
                for (position, session) in tab.sessions().into_iter().enumerate() {
                    if self.pane_index.is_none_or(|i| i == position) {
                        add(Some(position), Some(session));
                    }
                }
            } else {
                add(None, None);
            }
        }
        if !self.title.is_empty() {
            hits.sort_unstable_by_key(|hit| {
                (
                    std::cmp::Reverse(hit.score),
                    hit.tab_index,
                    hit.pane_position,
                )
            });
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Axis, PaneTree};

    fn fixture() -> ([Tab; 3], [String; 3]) {
        let mut tabs = [Tab::new(8, 1), Tab::new(4, 0), Tab::new(3, 3)];
        tabs[0].pinned = true;
        tabs[0].marked = true;
        tabs[0].tree = PaneTree::Split {
            axis: Axis::Vertical,
            children: vec![PaneTree::Leaf(1), PaneTree::Leaf(2)],
            ratios: vec![0.5, 0.5],
        };
        tabs[2].private_title = true;
        tabs[2].title = Some("sensitive".into());
        (
            tabs,
            ["Build output".into(), "Build".into(), "Private".into()],
        )
    }

    fn hits(filter: TabFilter<'_>, tabs: &[Tab], labels: &[String]) -> Vec<Hit> {
        filter.ranked(
            tabs,
            1,
            |i| labels[i].clone(),
            |s| Some(90 - s),
            |s| format!("worker {s}"),
        )
    }

    #[test]
    fn pane_queries_preserve_display_order_and_use_only_visible_names() {
        let (mut tabs, labels) = fixture();
        tabs[0].zoomed = true;
        for query in [
            "is:zoomed pane:worker",
            "状态：放大 窗格：worker",
            "#1 pane:",
        ] {
            let rows = hits(TabFilter::parse(query).unwrap(), &tabs, &labels);
            assert_eq!(rows.len(), 2);
            assert_eq!(
                rows[0].target,
                Target {
                    tab_id: 8,
                    session_id: Some(89)
                }
            );
            assert_eq!(
                rows[1].target,
                Target {
                    tab_id: 8,
                    session_id: Some(88)
                }
            );
            assert_eq!(rows[1].pane_position, Some(1));
        }
        let rows = hits(
            TabFilter::parse("#1.2 is:split worker").unwrap(),
            &tabs,
            &labels,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "worker 2");
        assert!(hits(TabFilter::parse("#2.2").unwrap(), &tabs, &labels).is_empty());
        assert!(hits(TabFilter::parse("worker").unwrap(), &tabs, &labels).is_empty());
        assert_eq!(
            hits(TabFilter::parse("#2.1").unwrap(), &tabs, &labels)[0].label,
            "Build"
        );
        tabs[0].private_title = true;
        for (query, count) in [
            ("is:private pane:worker", 0),
            ("#1.2 Private", 1),
            ("is:private 窗格：", 3),
        ] {
            let rows = TabFilter::parse(query).unwrap().ranked(
                &tabs,
                1,
                |_| panic!("masked tab"),
                Some,
                |_| panic!("masked pane"),
            );
            assert_eq!(rows.len(), count);
            assert!(rows.iter().all(|r| r.label == "Private"));
        }
    }

    #[test]
    fn pane_targets_follow_ids_but_numeric_queries_recheck_current_positions() {
        let (mut tabs, labels) = fixture();
        let rows = |tabs: &[Tab], q: &str| {
            hits(
                TabFilter::parse(q).unwrap().restrict_to(0).unwrap(),
                tabs,
                &labels,
            )
        };
        let first = rows(&tabs, "#1.1")[0].target;
        let PaneTree::Split { children, .. } = &mut tabs[0].tree else {
            unreachable!()
        };
        children.reverse();
        assert_ne!(rows(&tabs, "#1.1")[0].target, first);
        assert_eq!(rows(&tabs, "pane:")[1].target, first);
        assert_ne!(rows(&tabs, "#1")[0].target, first);
        assert!(TabFilter::parse("#1.1").unwrap().restrict_to(1).is_none());
        tabs[0].tree = PaneTree::Leaf(2);
        assert!(rows(&tabs, "pane:").iter().all(|r| r.target != first));
    }

    #[test]
    fn filters_compose_with_titles_and_keep_strip_order_without_a_query() {
        let (tabs, labels) = fixture();
        for (query, expected) in [
            ("", vec![0, 1, 2]),
            ("#2", vec![1]),
            ("#2 is:active Build", vec![1]),
            ("-is:active", vec![0, 2]),
            ("is:pinned is:split bld", vec![0]),
            ("状态：标记 -状态：当前", vec![0]),
            ("IS:SPLIT -is:marked", vec![]),
            ("状态：分屏 -is:private", vec![0]),
            ("is:private sensitive", vec![]),
            ("状态：隐藏标题 Pri", vec![2]),
            ("#99", vec![]),
            ("-is:marked Build", vec![1]),
        ] {
            let rows = hits(TabFilter::parse(query).unwrap(), &tabs, &labels);
            assert_eq!(
                rows.iter().map(|r| r.tab_index).collect::<Vec<_>>(),
                expected,
                "{query}"
            );
            for (index, tab) in tabs.iter().enumerate() {
                let matches = TabFilter::parse(query)
                    .unwrap()
                    .restrict_to(index)
                    .is_some_and(|filter| {
                        hits(filter, &tabs, &labels)
                            .iter()
                            .any(|r| r.target == Target::tab(tab.id))
                    });
                assert_eq!(matches, expected.contains(&index), "{query}");
            }
        }
    }

    #[test]
    fn malformed_selectors_never_fall_through_to_an_unrelated_title() {
        for query in [
            "#",
            "#0",
            "#1.",
            "#0.1",
            "#1.0",
            "#1.2.3",
            "#1.18446744073709551616",
            "#1.2 #1",
            "is:zoomed -状态：放大",
            "#18446744073709551616",
            "#1 #2",
            "is:",
            "-状态：",
            "is:typo",
            "is:pinned -is:pinned",
            "title:",
            "is:split\u{202e}",
        ] {
            assert!(TabFilter::parse(query).is_err(), "{query}");
        }
        let tab = Tab::new(4, 8);
        for (query, label) in [
            ("title:#42", "#42"),
            ("title:#1.2", "#1.2"),
            ("title:pane:hi", "pane:hi"),
            ("标题：is:pinned", "is:pinned"),
            ("#docs", "#docs"),
            ("ssh:work", "ssh:work"),
        ] {
            assert_eq!(
                hits(
                    TabFilter::parse(query).unwrap(),
                    std::slice::from_ref(&tab),
                    &[label.into()]
                )
                .len(),
                1
            );
        }
    }

    #[test]
    fn queued_row_requires_the_same_position_and_flags_at_delivery() {
        let (mut tabs, mut labels) = fixture();
        let filter = || TabFilter::parse("#1 is:pinned").unwrap();
        assert_eq!(hits(filter(), &tabs, &labels)[0].target, Target::tab(8));
        tabs.swap(0, 1);
        labels.swap(0, 1);
        assert!(filter().restrict_to(1).is_none());
        assert!(hits(filter().restrict_to(0).unwrap(), &tabs, &labels).is_empty());
        assert!(hits(filter(), &tabs, &labels).is_empty());
    }

    #[test]
    fn long_titles_preserve_matches_and_break_ties_by_strip_position() {
        let query = "界".repeat(300);
        let filter = TabFilter::parse(&query).unwrap();
        let (tabs, _) = fixture();
        let label = format!("{}{}", "x".repeat(500), query);
        let labels = [label.clone(), label, "Private".into()];
        let rows = hits(filter, &tabs, &labels);
        assert_eq!(rows.iter().map(|r| r.tab_index).collect::<Vec<_>>(), [0, 1]);
    }
}
