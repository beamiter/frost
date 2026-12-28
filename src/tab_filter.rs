//! Ctrl+Shift+L matches tab strip positions and state before scoring the
//! displayed title. Only explicit pane queries can use split header titles.
//! Resolve the privacy mask before asking for any label.
use super::{config::TerminalMode, Tab};
use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use std::sync::LazyLock;
#[path = "../vendor/tab_pane_count.rs"]
mod tab_pane_count;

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
    pub pane_count: usize,
    pub mode: TerminalMode,
    pub label: String,
    score: i64,
}

#[derive(Default)]
pub(super) struct TabFilter<'a> {
    index: Option<usize>,
    panes: bool,
    pane_index: Option<usize>,
    counts: tab_pane_count::PaneCounts,
    zoomed: Option<bool>,
    pinned: Option<bool>,
    marked: Option<bool>,
    split: Option<bool>,
    private: Option<bool>,
    active: Option<bool>,
    excluded_modes: [bool; TerminalMode::PRESENTATIONS.len()],
    title: &'a str,
}

impl<'a> TabFilter<'a> {
    fn filter_mode(&mut self, value: &str, positive: bool) -> Result<(), &'static str> {
        let wanted = match value {
            "终端" | "命令行" => TerminalMode::Shell,
            "块" | "命令块" => TerminalMode::Block,
            "统一" => TerminalMode::Unified,
            "聊天" | "对话" => TerminalMode::Chat,
            _ => TerminalMode::PRESENTATIONS
                .into_iter()
                .find(|mode| mode.label().eq_ignore_ascii_case(value))
                .ok_or("Use mode:shell, mode:block, mode:unified or mode:chat")?,
        };
        // Intersect constraints instead of letting a later filter override
        // an earlier one. Repeating a filter in either language is harmless.
        for (excluded, mode) in self
            .excluded_modes
            .iter_mut()
            .zip(TerminalMode::PRESENTATIONS)
        {
            *excluded |= (mode == wanted) != positive;
        }
        if self.excluded_modes.iter().all(|excluded| *excluded) {
            return Err("Conflicting mode filters");
        }
        Ok(())
    }

    /// Only leading operators are special. Keep the rest of the title intact
    /// so typing spaces in a normal fuzzy query preserves its ranking.
    pub(super) fn parse(query: &'a str) -> Result<Self, &'static str> {
        if crate::review_text::contains_spoofing_or_replacement(query) {
            return Err("Invalid tab filter");
        }
        let mut filter = Self::default();
        let mut rest = query.trim_matches(' ');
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
                    // A standalone pane: can precede other filters. An
                    // attached title like pane:mode:chat always stays literal.
                    if value.is_empty() {
                        rest = tail.trim_start_matches(' ');
                        continue;
                    }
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
                if field.eq_ignore_ascii_case("panes") || field == "窗格数" {
                    filter.counts.add(value, positive)?;
                    rest = tail.trim_start_matches(' ');
                    continue;
                }
                if field.eq_ignore_ascii_case("mode") || field == "模式" {
                    filter.filter_mode(value, positive)?;
                    rest = tail.trim_start_matches(' ');
                    continue;
                }
                if !field.eq_ignore_ascii_case("is") && field != "状态" {
                    break;
                }
                let flag = match value.to_ascii_lowercase().as_str() {
                    "pinned" | "置顶" => &mut filter.pinned,
                    "marked" | "标记" => &mut filter.marked,
                    "split" | "分屏" => &mut filter.split,
                    "zoomed" | "放大" => &mut filter.zoomed,
                    "private" | "私密" | "隐藏标题" => &mut filter.private,
                    "active" | "current" | "当前" => &mut filter.active,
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

    /// Only pane and count queries need to traverse a split tree before a hit.
    /// For pane queries the ordinal
    /// is the one printed in the header, independent of the session vector.
    pub(super) fn ranked(
        &self,
        tabs: &[Tab],
        active: usize,
        default_mode: TerminalMode,
        tab_label: impl Fn(usize) -> String,
        session_id: impl Fn(usize) -> Option<usize>,
        pane_label: impl Fn(usize) -> String,
    ) -> Vec<Hit> {
        let mut hits = Vec::new();
        for (index, tab) in tabs.iter().enumerate() {
            if !self.includes(tab, index, active) {
                continue;
            }
            // sync_tab_presentation applies the owner's mode to every pane
            // on activation. A parked PTY can still hold an older projection.
            let mode = match tab.presentation.unwrap_or(default_mode) {
                TerminalMode::Normal => TerminalMode::Block,
                mode => mode,
            };
            if TerminalMode::PRESENTATIONS
                .into_iter()
                .zip(self.excluded_modes)
                .any(|(candidate, excluded)| candidate == mode && excluded)
            {
                continue;
            }
            // Zoom changes visibility, not membership. Count each split once
            // even when every pane is going to produce a separate result.
            let count = std::cell::LazyCell::new(|| tab.tree.leaf_count());
            if self.counts.active() && !self.counts.matches(*count) {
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
                    pane_count: *count,
                    mode,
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
            TerminalMode::Unified,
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
                TerminalMode::Unified,
                |_| panic!("masked tab"),
                Some,
                |_| panic!("masked pane"),
            );
            assert_eq!(rows.len(), count);
            assert!(rows.iter().all(|r| r.label == "Private"));
        }
    }

    #[test]
    fn counts_use_the_full_layout_and_invalidate_clicks_after_a_split_closes() {
        let (mut tabs, labels) = fixture();
        tabs[0].zoomed = true;
        for query in [
            "panes:2",
            "窗格数：2+ -状态：当前",
            "PANES:2-4 -panes:3+ is:split",
        ] {
            let rows = hits(TabFilter::parse(query).unwrap(), &tabs, &labels);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].target, Target::tab(8));
            assert_eq!(rows[0].pane_count, 2);
        }
        let rows = hits(
            TabFilter::parse("is:current panes:1").unwrap(),
            &tabs,
            &labels,
        );
        assert_eq!(rows[0].target, Target::tab(4));
        assert!(hits(TabFilter::parse("panes:1 panes:2").unwrap(), &tabs, &labels).is_empty());
        assert_eq!(TabFilter::parse("title:panes:2").unwrap().title, "panes:2");
        assert_eq!(TabFilter::parse("  server  ").unwrap().title, "server");
        tabs[0].private_title = true;
        let masked = |tabs: &[Tab]| {
            TabFilter::parse("状态：私密 panes:2 pane:")
                .unwrap()
                .restrict_to(0)
                .unwrap()
                .ranked(
                    tabs,
                    1,
                    TerminalMode::Unified,
                    |_| panic!("private tab"),
                    Some,
                    |_| panic!("private pane"),
                )
        };
        let rows = masked(&tabs);
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|row| row.label == "Private" && row.pane_count == 2));
        tabs[0].tree = PaneTree::Leaf(1);
        assert!(masked(&tabs).is_empty());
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
    fn modes_use_each_destination_tab_even_for_parked_or_zoomed_panes() {
        use TerminalMode::*;
        let (mut tabs, labels) = fixture();
        tabs[0].presentation = Some(Shell);
        tabs[0].zoomed = true;
        // The active tab has no explicit presentation, so it inherits Unified.
        tabs[2].presentation = Some(Chat);
        let rows = |query: &str| hits(TabFilter::parse(query).unwrap(), &tabs, &labels);
        for (query, mode, positions) in [
            ("#1 mode:shell is:split bld", Shell, vec![None]),
            (
                "模式：命令行 -模式：对话 窗格：",
                Shell,
                vec![Some(0), Some(1)],
            ),
            ("pane: MODE:Shell #1.2 -is:active", Shell, vec![Some(1)]),
            ("-mode:chat is:active 模式：统一", Unified, vec![None]),
            ("-mode:shell -模式：块 -mode:unified", Chat, vec![None]),
            (
                "模式：聊天 mode:chat is:private pane:Pri",
                Chat,
                vec![Some(0)],
            ),
        ] {
            let matches = rows(query);
            assert_eq!(
                matches
                    .iter()
                    .map(|hit| hit.pane_position)
                    .collect::<Vec<_>>(),
                positions,
                "{query}"
            );
            assert!(matches.iter().all(|hit| hit.mode == mode), "{query}");
        }
        assert!(rows("#1.1 -mode:shell").is_empty());
        assert!(rows("mode:chat sensitive").is_empty());
        assert!(rows("mode:unified pane:worker").is_empty());
        assert!(rows("mode:chat pane:worker").is_empty());
        assert_eq!(
            rows("模式：终端 窗格：worker 2")[0].target.session_id,
            Some(88)
        );
    }

    #[test]
    fn mode_changes_reject_stale_pane_targets_before_reading_masked_labels() {
        let (mut tabs, _) = fixture();
        tabs[0].private_title = true;
        let matching = |tabs: &[Tab]| {
            TabFilter::parse("模式：命令块 #1.2 Private")
                .unwrap()
                .restrict_to(0)
                .unwrap()
                .ranked(
                    tabs,
                    1,
                    TerminalMode::Chat,
                    |_| panic!("private tab"),
                    Some,
                    |_| panic!("private pane"),
                )
        };
        tabs[0].presentation = Some(TerminalMode::Normal);
        let original = matching(&tabs);
        assert_eq!(original[0].mode, TerminalMode::Block);
        assert_eq!(original[0].target.session_id, Some(2));
        tabs[0].presentation = Some(TerminalMode::Block);
        assert_eq!(matching(&tabs)[0].target, original[0].target);
        tabs[0].presentation = Some(TerminalMode::Unified);
        assert!(matching(&tabs).is_empty());
        tabs[0].presentation = None;
        assert!(matching(&tabs).is_empty());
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
            "mode:",
            "-模式：",
            "mode:normal",
            "panes:0",
            "-panes:2-",
            "窗格数：4-1",
            "mode:bloc",
            "模式：终端 -mode:SHELL",
            "mode:unified mode:chat",
            "pane: mode:shell -模式：命令行",
            "-mode:shell -mode:block -模式：统一 -模式：聊天",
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
            ("title:mode:chat", "mode:chat"),
            ("pane:mode:chat", "mode:chat"),
            ("窗格： 标题：-模式：聊天", "-模式：聊天"),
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
