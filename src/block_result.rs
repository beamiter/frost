//! Selected-result actions and bounded, display-only highlighting for the block browser.

use super::{
    block_context,
    block_hit_copy::{self, CopyError, CopyPart},
    block_mode::{display_block_search_text, BlockSearchHit},
    BlockSearchBuildIdentity, BlockSearchState, BlockSearchZoneVersion, Frost, Message,
};
use iced::{
    keyboard::{Key, Modifiers},
    widget::{button, column, container, rich_text, row, text, tooltip},
    Color, Element, Length, Task,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Hit(CopyPart),
    Results,
    Context,
}

/// Only the selected result owns escaped neighboring rows. No index offsets
/// are resolved during repaint or ordinary updates to the terminal behind it.
pub(super) struct ContextPreview {
    request: Request,
    rows: block_context::Context,
}

/// A reset or a second toggle can leave the search worker unchanged.
/// Invalidate clicks from the previous view independently of that worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Toggle {
    owner: BlockSearchBuildIdentity,
    revision: u64,
}

/// Buttons carry no clipboard data. A queued click cannot silently follow
/// the selection to a different item, index generation or pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Request {
    owner: BlockSearchBuildIdentity,
    index: usize,
    target: Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Feedback {
    Command,
    Line,
    Match,
    Results,
    Context,
    Failed(CopyError),
}

impl Feedback {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Command => "Copied command",
            Self::Line => "Copied line",
            Self::Match => "Copied match",
            Self::Results => "Copied results",
            Self::Failed(CopyError::Incomplete) => "Incomplete results · not copied",
            Self::Context => "Copied context",
            Self::Failed(CopyError::Stale) => "Result expired",
            Self::Failed(CopyError::Empty) => "Empty line",
            Self::Failed(CopyError::NoMatch) => "No text matched",
            Self::Failed(CopyError::Unsafe) => "Unsafe text · not copied",
            Self::Failed(CopyError::TooLarge) => "Over 1 MiB · not copied",
        }
    }
}

impl BlockSearchState {
    fn owner(&self) -> BlockSearchBuildIdentity {
        BlockSearchBuildIdentity {
            session_id: self.session_id,
            epoch: self.epoch,
        }
    }

    pub(super) fn context_toggle(&self) -> Toggle {
        Toggle {
            owner: self.owner(),
            revision: self.context_revision,
        }
    }

    pub(super) fn set_context_visible(&mut self, visible: bool) {
        self.context_revision = self.context_revision.wrapping_add(1);
        self.show_context = visible;
        self.context_preview = None;
        self.copy_feedback = None;
    }

    fn request(&self, target: Target) -> Request {
        Request {
            owner: self.owner(),
            index: self.selected,
            target,
        }
    }

    fn context(&self) -> Option<&block_context::Context> {
        let preview = self.context_preview.as_ref()?;
        (self.show_context
            && !self.busy()
            && self.query_error.is_none()
            && preview.request == self.request(Target::Context))
        .then_some(&preview.rows)
    }

    pub(super) fn sync_context(&mut self) {
        if !self.show_context || self.busy() || self.query_error.is_some() {
            self.context_preview = None;
        } else if self.context().is_none() {
            self.context_preview = self
                .hits
                .get(self.selected)
                .and_then(|hit| block_context::preview(&self.cache, hit))
                .map(|rows| ContextPreview {
                    request: self.request(Target::Context),
                    rows,
                });
        }
    }

    // Missing output in a different directory, or in Cmd scope, cannot
    // hide a requested result. A skipped block outside the index might.
    fn results_complete(&self) -> bool {
        !self.capped
            && !self.older_not_indexed
            && !self.cache.iter().any(|zone| {
                ((zone.output_partial && self.scope.includes_output())
                    || (zone.command_truncated && self.scope.includes_command()))
                    && self.matched_eligible.contains(&zone.zone_id)
            })
    }

    fn copy_results(&self, eligible: &std::collections::HashSet<u64>) -> Result<String, CopyError> {
        // An unselected bookmark can change without advancing the zone
        // version. Check the entire membership, not just the current hit.
        if self.matched_intent.as_ref() != Some(&self.intent())
            || &self.matched_eligible != eligible
            || self.hits.iter().any(|hit| !eligible.contains(&hit.zone_id))
        {
            return Err(CopyError::Stale);
        }
        if !self.results_complete() {
            return Err(CopyError::Incomplete);
        }
        block_hit_copy::results(&self.cache, &self.hits)
    }

    fn selected_for_copy(
        &self,
        request: Request,
        session_id: usize,
        version: BlockSearchZoneVersion,
    ) -> Option<&BlockSearchHit> {
        if self.busy()
            || self.query_error.is_some()
            || !self.accepts_build(request.owner)
            || self.session_id != session_id
            || self.zone_version != version
            || self.selected != request.index
            || (request.target == Target::Context && self.context().is_none())
        {
            return None;
        }
        self.hits.get(request.index)
    }
}

impl Frost {
    pub(super) fn toggle_block_context(&mut self, toggle: Toggle) -> Task<Message> {
        if !self.focused || !self.block_action_available() {
            return Task::none();
        }
        let Some(state) = self.block_search.as_mut() else {
            return Task::none();
        };
        if state.context_toggle() != toggle || self.sessions[self.active].id != state.session_id {
            return Task::none();
        }
        state.set_context_visible(!state.show_context);
        self.block_search_refocus_task()
    }

    pub(super) fn copy_block_context(&mut self) -> Task<Message> {
        let Some(state) = self.block_search.as_ref() else {
            return Task::none();
        };
        self.copy_block_result(state.request(Target::Context))
    }

    pub(super) fn copy_block_result(&mut self, request: Request) -> Task<Message> {
        if !self.focused || !self.block_action_available() {
            return Task::none();
        }
        let Some(session) = self.sessions.get(self.active) else {
            return Task::none();
        };
        let Some(state) = self.block_search.as_ref() else {
            return Task::none();
        };
        let Some(hit) = state.selected_for_copy(
            request,
            session.id,
            BlockSearchZoneVersion::from_terminal(&session.terminal),
        ) else {
            return Task::none();
        };
        let Some(zone) = session.terminal.zone_by_id(hit.zone_id) else {
            return Task::none();
        };
        // Unread, bookmark and slow membership can change without a new zone.
        if !state.filter.matches(
            zone,
            session.block_bookmarks.contains(zone.id),
            session.block_reading.seen_through,
            self.config.notify_long_block_threshold_ms,
            || crate::block_mode::classify(zone.command.as_deref(), zone.exit_code),
        ) {
            return Task::none();
        }
        let payload = match request.target {
            Target::Results => {
                let Ok(query) = super::parsed_block_query(&state.query) else {
                    return Task::none();
                };
                state.copy_results(&self.block_search_eligible(state.filter, &query))
            }
            Target::Context => block_context::copy(&state.cache, hit),
            Target::Hit(part) => {
                block_hit_copy::extract(&state.cache, hit, part).map(str::to_owned)
            }
        };
        let (feedback, write) = match payload {
            Ok(value) => {
                let feedback = match request.target {
                    Target::Results => Feedback::Results,
                    Target::Context => Feedback::Context,
                    Target::Hit(CopyPart::Match) => Feedback::Match,
                    Target::Hit(CopyPart::Entry) if hit.is_output_line => Feedback::Line,
                    Target::Hit(CopyPart::Entry) => Feedback::Command,
                };
                (feedback, iced::clipboard::write(value))
            }
            Err(error) => (Feedback::Failed(error), Task::none()),
        };
        let state = self.block_search.as_mut().expect("current block picker");
        state.copy_feedback = Some(feedback);
        state.bookmark_notice = None;
        Task::batch([write, self.block_search_refocus_task()])
    }

    pub(super) fn block_result_copy_key(
        &mut self,
        key: &Key,
        mods: Modifiers,
        repeat: bool,
    ) -> Option<Task<Message>> {
        if !crate::find_focus::is_copy_key(key) {
            return None;
        }
        let state = self.block_search.as_mut()?;
        if state.copy_key_claimed {
            return Some(Task::none());
        }
        if !crate::find_focus::is_picker_copy_chord(key, mods) {
            return None;
        }
        let target = if mods.alt() {
            Target::Results
        } else if mods.shift() {
            Target::Hit(CopyPart::Match)
        } else {
            Target::Hit(CopyPart::Entry)
        };
        if repeat {
            return Some(Task::none());
        }
        state.copy_key_claimed = true;
        let request = state.request(target);
        Some(self.copy_block_result(request))
    }

    pub(super) fn block_result_controls(
        &self,
        state: &BlockSearchState,
        count: String,
    ) -> Element<'_, Message> {
        let selected = state.hits.get(state.selected);
        let is_line = selected.is_some_and(|hit| hit.is_output_line);
        let size = self.effective_font_size();
        let copy = |label: &'static str, help: &'static str, part, enabled| {
            tooltip(
                button(text(label).size(size))
                    .padding([3, 7])
                    .style(self.picker_control_style(false))
                    .on_press_maybe(
                        (!state.busy() && enabled)
                            .then(|| Message::BlockSearchCopy(state.request(part))),
                    ),
                help,
                tooltip::Position::Top,
            )
            .style(self.popup_style())
        };
        let complete = !state.busy() && state.results_complete();
        let matched = selected
            .and_then(|h| h.matched_bytes.as_ref())
            .is_some_and(|r| !r.is_empty());
        row![
            text(count).size(size).style(if state.busy() {
                text::warning
            } else {
                text::secondary
            }),
            copy(
                if is_line { "Copy line" } else { "Copy command" },
                if is_line {
                    "Copy the entire selected output line (Ctrl+Y)"
                } else {
                    "Copy the entire selected command (Ctrl+Y)"
                },
                Target::Hit(CopyPart::Entry),
                selected.is_some()
            ),
            copy(
                "Copy match",
                "Copy only the matched text (Ctrl+Shift+Y)",
                Target::Hit(CopyPart::Match),
                matched
            ),
            copy(
                "Copy results",
                if complete {
                    "Copy full entries in result order, newest block first (Ctrl+Alt+Y)"
                } else {
                    "Incomplete results. Try narrower filters or Cmd scope to copy as a group."
                },
                Target::Results,
                complete && selected.is_some()
            ),
            tooltip(
                button(text("Context").size(size))
                    .padding([3, 7])
                    .style(self.picker_control_style(state.show_context))
                    .on_press(Message::BlockSearchToggleContext(state.context_toggle())),
                "Show nearby output in this block (F2)",
                tooltip::Position::Top,
            )
            .style(self.popup_style()),
        ]
        .extend(state.show_context.then(|| {
            copy(
                "Copy context",
                "Copy this result with surrounding output (F3)",
                Target::Context,
                state.context().is_some(),
            )
            .into()
        }))
        .spacing(6)
        .align_y(iced::Alignment::Center)
        .wrap()
        .into()
    }
}

/// Neighbors are read-only. The jump target and bookmark still belong to
/// the actual hit, and the entire expanded row scrolls as a single group.
pub(super) fn with_context<'a>(
    state: &BlockSearchState,
    result: Element<'a, Message>,
    size: f32,
) -> Element<'a, Message> {
    let Some(rows) = state.context() else {
        return result;
    };
    let neighbor = |line: &block_context::Neighbor| -> Element<'a, Message> {
        container(
            row![
                text(format!("L{}", line.line_no))
                    .size(size)
                    .font(iced::Font::MONOSPACE)
                    .style(text::secondary),
                text(line.text.clone())
                    .size(size)
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(10)
            .align_y(iced::Alignment::Center),
        )
        .width(Length::Fill)
        .padding([1, 8])
        .clip(true)
        .into()
    };
    let mut group = column![].spacing(1).width(Length::Fill);
    group = group.extend(rows.before.iter().map(neighbor));
    group = group.push(
        container(result)
            .id(crate::block_search_layout::HIT_ID)
            .width(Length::Fill),
    );
    group = group.extend(rows.after.iter().map(neighbor));
    if rows.before.is_empty() && rows.after.is_empty() {
        group = group.push(
            container(
                text("No nearby output in this block")
                    .size(size)
                    .style(text::secondary),
            )
            .padding([2, 8]),
        );
    }
    group.into()
}

/// Limit the text before the match to part of the actual row width. A
/// 200-character search preview can still put a late match off the right
/// edge. Cut the raw prefix before escaping so we never split an escape.
fn prefix(text: &str, cells: usize) -> String {
    let mut used = 0;
    for (index, ch) in text.char_indices().rev() {
        used += if ch.is_control() || jterm_core::review_input::is_visual_spoofing_character(ch) {
            10
        } else {
            crate::char_width::cached_char_width(ch)
        };
        if used > cells {
            let suffix = &text[index + ch.len_utf8()..];
            return format!("…{}", display_block_search_text(suffix));
        }
    }
    display_block_search_text(text)
}

fn highlighted(
    hit: &BlockSearchHit,
    cells: usize,
    panel: Color,
) -> Option<[text::Span<'static>; 3]> {
    let range = hit.preview_match.as_ref()?;
    let matched = hit.line_text.get(range.clone())?;
    if matched.is_empty() {
        return None;
    }
    // Keep all preceding context when it fits. For a long match reserve at
    // least one third of the row for the context that disambiguates it.
    let matched = display_block_search_text(matched);
    let match_cells = matched
        .chars()
        .map(crate::char_width::cached_char_width)
        .sum::<usize>();
    let available = cells.saturating_sub(match_cells).max(cells / 3);
    Some([
        text::Span::new(prefix(&hit.line_text[..range.start], available)),
        crate::theme::search_match_span(matched, panel),
        text::Span::new(display_block_search_text(&hit.line_text[range.end..])),
    ])
}

pub(super) fn line(
    hit: &BlockSearchHit,
    stale: bool,
    size: f32,
    width: f32,
    panel: Color,
) -> Element<'static, Message> {
    if !stale {
        // Leave room for the bookmark control, scrollbar and side padding.
        let cells = ((width - 56.0 - 9.0 * size) / (size * 0.75)) as usize;
        if let Some(spans) = highlighted(hit, cells, panel) {
            return rich_text(spans)
                .size(size)
                .wrapping(text::Wrapping::None)
                .into();
        }
    }
    text(display_block_search_text(&hit.line_text))
        .size(size)
        .wrapping(text::Wrapping::None)
        .style(if stale {
            text::secondary
        } else {
            text::default
        })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_mode::{search_blocks, CachedBlockSearchZone};

    #[test]
    fn batch_requires_current_membership_and_complete_sources_in_the_selected_scope() {
        use crate::block_mode::BlockSearchScope;
        let mut state = BlockSearchState {
            query: "hit".into(),
            cache: vec![
                CachedBlockSearchZone::new(1, Some("other"), None),
                CachedBlockSearchZone::new(2, Some("hit"), Some("out".into())),
            ],
            matched_eligible: [1, 2].into_iter().collect(),
            ..Default::default()
        };
        state.hits = search_blocks(&state.cache, "hit").hits;
        state.matched_intent = Some(state.intent());
        let both = state.matched_eligible.clone();
        let newest = [2].into_iter().collect();
        let incomplete = Err(CopyError::Incomplete);
        assert_eq!(state.copy_results(&both).unwrap(), "hit");
        assert_eq!(state.copy_results(&newest), Err(CopyError::Stale));
        state.capped = true;
        assert_eq!(state.copy_results(&both), incomplete);
        state.capped = false;
        state.older_not_indexed = true;
        assert_eq!(state.copy_results(&both), incomplete);
        state.older_not_indexed = false;
        state.cache[0].output_partial = true;
        assert_eq!(state.copy_results(&both), incomplete);
        state.matched_eligible = newest.clone();
        assert_eq!(state.copy_results(&newest).unwrap(), "hit");
        state.matched_eligible = both.clone();
        state.scope = BlockSearchScope::Command;
        assert_eq!(state.copy_results(&both), Err(CopyError::Stale));
        state.matched_intent = Some(state.intent());
        assert_eq!(state.copy_results(&both).unwrap(), "hit");
        state.cache[1].command_truncated = true;
        assert_eq!(state.copy_results(&both), incomplete);
        state.scope = BlockSearchScope::Output;
        state.query = "out".into();
        state.matched_intent = Some(state.intent());
        state.cache[0].output_partial = false;
        state.hits = search_blocks(&state.cache, "out").hits;
        assert_eq!(state.copy_results(&both).unwrap(), "out");
    }

    #[test]
    fn queued_copy_cannot_follow_selection_or_a_rebuilt_picker() {
        let mut state = BlockSearchState {
            session_id: 5,
            epoch: 13,
            cache: vec![CachedBlockSearchZone::new(
                0,
                Some("cmd"),
                Some("one\ntwo".into()),
            )],
            ..Default::default()
        };
        state.hits = search_blocks(&state.cache, "o").hits;
        let request = state.request(Target::Hit(CopyPart::Match));
        let can_copy = |state: &BlockSearchState| {
            state
                .selected_for_copy(request, 5, state.zone_version)
                .is_some()
        };
        assert!(can_copy(&state));
        assert!(state
            .selected_for_copy(request, 6, state.zone_version)
            .is_none());
        let changed = BlockSearchZoneVersion {
            len: 1,
            oldest: Some(0),
            newest: Some(0),
        };
        assert!(state.selected_for_copy(request, 5, changed).is_none());
        state.copy_feedback = Some(Feedback::Match);
        state.select_next();
        assert!(state.copy_feedback.is_none());
        assert!(!can_copy(&state));
        state.select_first();
        state.query_error = Some("invalid".into());
        assert!(!can_copy(&state));
        state.query_error = None;
        state.match_pending = true;
        assert!(!can_copy(&state));
        state.match_pending = false;
        state.epoch += 1;
        assert!(!can_copy(&state));
    }

    #[test]
    fn context_tracks_only_the_ready_selection_and_expires_with_its_index() {
        let mut state = BlockSearchState {
            session_id: 5,
            epoch: 13,
            cache: vec![CachedBlockSearchZone::new(
                0,
                Some("cmd"),
                Some("hit 1\nbetween\nhit 2".into()),
            )],
            ..Default::default()
        };
        state.hits = search_blocks(&state.cache, "hit").hits;
        let can_copy = |state: &BlockSearchState, request| {
            state
                .selected_for_copy(request, 5, state.zone_version)
                .is_some()
        };
        let first = state.request(Target::Context);
        state.set_context_visible(true);
        assert!(!can_copy(&state, first));
        state.sync_context();
        assert!(can_copy(&state, first));
        assert_eq!(state.context().unwrap().after[0].text, "between");

        state.select_next();
        assert!(state.context().is_none());
        state.sync_context();
        assert!(!can_copy(&state, first));
        assert_eq!(state.context().unwrap().before[0].text, "hit 1");
        let second = state.request(Target::Context);
        assert!(can_copy(&state, second));

        state.epoch += 1;
        assert!(state.context().is_none());
        state.sync_context();
        assert!(!can_copy(&state, second));
        assert!(state.context().is_some());
        state.match_pending = true;
        state.sync_context();
        assert!(state.context_preview.is_none());
        state.match_pending = false;
        state.query_error = Some("invalid".into());
        state.sync_context();
        assert!(state.context_preview.is_none());
        state.query_error = None;
        state.sync_context();
        assert!(state.context().is_some());
        state.reset_intent();
        state.sync_context();
        assert!(!state.show_context);
        assert!(state.context_preview.is_none());
    }

    #[test]
    fn escaping_before_highlighting_never_moves_the_mark_to_a_different_word() {
        let cache = [CachedBlockSearchZone::new(
            5,
            None,
            Some("bad\u{1b}界İST\tist".into()),
        )];
        let mut result = search_blocks(&cache, "i\u{307}st");
        let hit = &mut result.hits[0];
        for bg in [Color::WHITE, Color::BLACK] {
            let [before, matched, after] = highlighted(hit, 100, bg).unwrap();
            assert_eq!(before.text, "bad\\u{1B}界");
            assert_eq!(matched.text, "İST");
            assert_eq!(after.text, "\\tist");
            assert!(before.highlight.is_none() && after.highlight.is_none());
            let iced::Background::Color(paper) = matched.highlight.unwrap().background else {
                panic!("solid highlight")
            };
            assert!(matched.color.unwrap().relative_contrast(paper) >= 4.5);
        }
        hit.preview_match = Some(5..6); // inside the UTF-8 encoding of 界
        assert!(highlighted(hit, 80, Color::WHITE).is_none());
        hit.preview_match = Some(0..0);
        assert!(highlighted(hit, 80, Color::WHITE).is_none());
    }

    #[test]
    fn narrow_rows_keep_a_late_match_and_clip_only_the_display_prefix() {
        let line = format!("{}界界NEEDLE end", "z".repeat(500));
        let cache = [CachedBlockSearchZone::new(5, None, Some(line.clone()))];
        let mut result = search_blocks(&cache, "needle");
        let hit = result.hits.pop().unwrap();
        let [before, matched, after] = highlighted(&hit, 10, Color::BLACK).unwrap();
        assert_eq!(before.text, "…界界");
        assert_eq!(matched.text, "NEEDLE");
        assert_eq!(after.text, " end");
        assert_eq!(
            block_hit_copy::extract(&cache, &hit, CopyPart::Entry),
            Ok(line.as_str())
        );
    }
}
