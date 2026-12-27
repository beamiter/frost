//! Ctrl+Shift+L matches tab strip positions and state before scoring the
//! displayed title. Never look up the underlying pane title here.
use super::Tab;
use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use std::sync::LazyLock;

#[derive(Default)]
pub(super) struct TabFilter<'a> {
    index: Option<usize>,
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
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            {
                let Some(index) = number.parse::<usize>().ok().and_then(|n| n.checked_sub(1))
                else {
                    return Err("Enter a tab number, e.g. #3");
                };
                if filter.index.replace(index).is_some() {
                    return Err("Choose one tab number");
                }
            } else if let Some((field, value)) = token.split_once([':', '：']) {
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
                    "private" | "隐藏标题" => &mut filter.private,
                    "active" | "当前" => &mut filter.active,
                    _ => return Err("Use is:pinned, marked, split, private or active"),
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

    /// A click can be delivered after a reorder, title change, or filter
    /// edit. Recheck the tab's current strip position and visible label.
    pub(super) fn accepts(&self, tab: &Tab, index: usize, active: usize, label: &str) -> bool {
        self.includes(tab, index, active) && (self.title.is_empty() || self.score(label).is_some())
    }

    pub(super) fn ranked(
        &self,
        tabs: &[Tab],
        active: usize,
        labels: &[String],
    ) -> Vec<(usize, usize)> {
        let candidates = tabs
            .iter()
            .zip(labels)
            .enumerate()
            .filter(|(index, (tab, _))| self.includes(tab, *index, active));
        if self.title.is_empty() {
            return candidates.map(|(index, _)| index).enumerate().collect();
        }
        let mut hits: Vec<_> = candidates
            .filter_map(|(index, (_, label))| {
                self.score(label)
                    .map(|score| (std::cmp::Reverse(score), index))
            })
            .collect();
        hits.sort_unstable();
        hits.into_iter()
            .map(|(_, index)| index)
            .enumerate()
            .collect()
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
            let filter = TabFilter::parse(query).unwrap();
            let rows = filter.ranked(&tabs, 1, &labels);
            assert_eq!(
                rows,
                expected.into_iter().enumerate().collect::<Vec<_>>(),
                "{query}"
            );
            for (index, tab) in tabs.iter().enumerate() {
                assert_eq!(
                    filter.accepts(tab, index, 1, &labels[index]),
                    rows.iter().any(|&(_, i)| i == index),
                    "{query}"
                );
            }
        }
    }

    #[test]
    fn malformed_selectors_never_fall_through_to_an_unrelated_title() {
        for query in [
            "#",
            "#0",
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
            ("标题：is:pinned", "is:pinned"),
            ("#docs", "#docs"),
            ("ssh:work", "ssh:work"),
        ] {
            assert!(TabFilter::parse(query).unwrap().accepts(&tab, 0, 0, label));
        }
    }

    #[test]
    fn queued_row_requires_the_same_position_and_flags_at_delivery() {
        let (mut tabs, mut labels) = fixture();
        let filter = TabFilter::parse("#1 is:pinned").unwrap();
        assert!(filter.accepts(&tabs[0], 0, 1, &labels[0]));
        tabs.swap(0, 1);
        labels.swap(0, 1);
        assert!(!filter.accepts(&tabs[1], 1, 0, &labels[1]));
        assert!(!filter.accepts(&tabs[0], 0, 0, &labels[0]));
        assert!(filter.ranked(&tabs, 0, &labels).is_empty());
    }

    #[test]
    fn long_titles_preserve_matches_and_break_ties_by_strip_position() {
        let query = "界".repeat(300);
        let filter = TabFilter::parse(&query).unwrap();
        let (tabs, _) = fixture();
        let label = format!("{}{}", "x".repeat(500), query);
        let labels = [label.clone(), label, "Private".into()];
        assert_eq!(filter.ranked(&tabs, 1, &labels), [(0, 0), (1, 1)]);
        assert!(filter.accepts(&tabs[1], 1, 1, &labels[1]));
    }
}
