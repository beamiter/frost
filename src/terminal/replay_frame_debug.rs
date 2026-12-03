use std::fmt::{self, Debug};
use std::sync::LazyLock;

use jterm_engine::ScrollbackLine;
use regex::{Captures, Regex};
use serde_json::Value;

#[path = "replay_profile.rs"]
pub(super) mod profile;

struct FrozenScrollbackRow<'a>(&'a ScrollbackLine);

impl Debug for FrozenScrollbackRow<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let row = self.0;
        f.debug_struct("ScrollbackLine")
            .field("data", &row.content())
            .field("is_wrapped", &row.is_wrapped)
            .field("cols", &row.columns())
            .field("raw_row_id", &row.raw_row_id())
            .field("projected_active_len", &row.reflow_content_len())
            .field(
                "projected_wide_continuations",
                &row.reflow_wide_continuations(),
            )
            .finish()
    }
}

/// Keep the original row names and compressed bytes in the frozen observers.
pub(super) fn scrollback_lane<'a>(rows: impl IntoIterator<Item = &'a ScrollbackLine>) -> Value {
    let rows: Vec<_> = rows.into_iter().map(FrozenScrollbackRow).collect();
    Value::String(format!("{rows:?}"))
}

/// Preserve the original frame-stamp representation in sealed replay lanes.
/// The engine now wraps admitted IDs internally. Keep their exact values and
/// every other field in the snapshot that the original observer recorded.
pub(super) fn frame_lane(value: impl Debug) -> Value {
    static LEGACY_DEFAULTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            // Consume quoted Debug values first so user text, URIs and cell
            // characters can never be mistaken for an observer schema field.
            r#""(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])'|"#,
            r"(?P<stamp>CellFrame \{ stamp: AdmittedStamp \{ epoch: PublicationEpoch\((?P<epoch>[0-9]+)\), ",
            r"revision: FrameRevision\((?P<revision>[0-9]+)\), layout: LayoutRevision\((?P<layout>[0-9]+)\), ",
            r"screen: (?P<screen>Primary|Alternate) \})|",
            r"(?P<paint>, cursor_blink: false, reverse_video: false)|",
            r"(?P<rows>, wrap_margins: \[(?:Unknown(?:, Unknown)*)?\], history_wraps: \[\], blocked_file_rows: \[(?:false(?:, false)*)?\])",
        ))
        .expect("fixed legacy frame observer schema")
    });
    let rendered = format!("{value:?}");
    Value::String(
        LEGACY_DEFAULTS
            .replace_all(&rendered, |capture: &Captures<'_>| {
                if capture.name("stamp").is_some() {
                    format!(
                        "CellFrame {{ stamp: Stamp {{ epoch: {}, revision: {}, layout: {}, screen: {} }}",
                        &capture["epoch"], &capture["revision"], &capture["layout"], &capture["screen"],
                    )
                } else if capture.name("paint").is_some() || capture.name("rows").is_some() {
                    // These exact defaults add no legacy rendering or mapping
                    // behavior. Any nondefault new metadata remains in the
                    // full-value lane and must fail the frozen comparison.
                    String::new()
                } else {
                    capture[0].to_owned()
                }
            })
            .into_owned(),
    )
}

struct LegacyPlanRow<'a>(&'a super::ProjectionPlanRow);
impl Debug for LegacyPlanRow<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let row = self.0;
        f.debug_struct("ProjectionPlanRow")
            .field("raw_slices", &row.raw_slices)
            .field("row_source", &row.row_source)
            .field("wrapped", &row.wrapped)
            .field("kind", &row.kind)
            .finish()
    }
}

struct LegacyPlan<'a>(&'a super::ProjectionPlan);
impl Debug for LegacyPlan<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plan = self.0;
        let mut prior: Option<(jterm_engine::RawRowId, usize, bool)> = None;
        for row in &plan.rows {
            if let Some(file) = row.archived_file {
                assert!(
                    !file.blocked && !file.synthetic_gap,
                    "legacy projection cannot hide blocked or synthetic file metadata"
                );
                if file.part == 0 {
                    assert_eq!(
                        row.row_source.as_ref().map(|source| source.raw_row),
                        Some(file.group),
                        "file group must begin at its independently observed raw source"
                    );
                } else {
                    assert_eq!(
                        prior.map(|(group, part, wrapped)| (group, part + 1, wrapped)),
                        Some((file.group, file.part, true)),
                        "file parts must follow the independently observed soft wrap"
                    );
                }
                prior = Some((file.group, file.part, row.wrapped));
            } else {
                prior = None;
            }
        }
        f.debug_struct("ProjectionPlan")
            .field("cols", &plan.cols)
            .field(
                "rows",
                &plan.rows.iter().map(LegacyPlanRow).collect::<Vec<_>>(),
            )
            .field("raw_rows", &plan.raw_rows)
            .field("raw_slice_count", &plan.raw_slice_count)
            .field("spacer_count", &plan.spacer_count)
            .field("policy_revision", &plan.policy_revision)
            .field("effective_collapsed", &plan.effective_collapsed)
            .field("resolved_collapses", &plan.resolved_collapses)
            .field("plan_revision", &plan.plan_revision)
            .field("chat_rows", &plan.chat_rows)
            .field("chat_dock_start", &plan.chat_dock_start)
            .finish()
    }
}

pub(super) fn projection_plan_lane(cache: &Option<super::ProjectionPlanCache>) -> Value {
    let legacy = cache.as_ref().map(|(key, plan)| (key, LegacyPlan(plan)));
    Value::String(format!("{legacy:?}"))
}

#[cfg(test)]
mod tests {
    use super::frame_lane;
    use std::fmt;

    struct DebugRecord(&'static str);
    impl fmt::Debug for DebugRecord {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    #[test]
    fn legacy_frame_adapter_only_elides_exact_new_defaults() {
        let observed = frame_lane(DebugRecord("VisibleRows { frame: CellFrame { cursor: Cursor {}, cursor_blink: false, reverse_video: false }, wrap_margins: [Unknown, Unknown], history_wraps: [], blocked_file_rows: [] }"));
        assert_eq!(
            observed.as_str().unwrap(),
            "VisibleRows { frame: CellFrame { cursor: Cursor {} } }"
        );
        assert_eq!(
            frame_lane(DebugRecord("VisibleRows { storage: Materialized([]), wrap_margins: [Unknown], history_wraps: [], blocked_file_rows: [false] }")).as_str().unwrap(),
            "VisibleRows { storage: Materialized([]) }",
        );
        for record in [
            "CellFrame { cursor: Cursor {}, cursor_blink: true, reverse_video: false }",
            "CellFrame { cursor: Cursor {}, cursor_blink: false, reverse_video: true }",
            "VisibleRows { wrap_margins: [FullWidth], history_wraps: [], blocked_file_rows: [] }",
            "VisibleRows { wrap_margins: [Unknown], history_wraps: [true], blocked_file_rows: [] }",
            "VisibleRows { wrap_margins: [Unknown], history_wraps: [], blocked_file_rows: [true] }",
        ] {
            assert_eq!(frame_lane(DebugRecord(record)).as_str().unwrap(), record);
        }
    }

    #[test]
    fn legacy_frame_adapter_preserves_schema_like_user_values() {
        let record = r#"Cell { text: ", cursor_blink: false, reverse_video: false", url: ", wrap_margins: [Unknown], history_wraps: [], blocked_file_rows: []", character: '"' }"#;
        assert_eq!(frame_lane(DebugRecord(record)).as_str().unwrap(), record);
    }

    #[test]
    fn legacy_graphics_observer_keeps_alternate_pixels_and_placement_geometry() {
        let mut terminal = crate::terminal::TerminalState::new(6, 5);
        terminal.process_batch(b"\x1b[?1049h\x1b[2;3H\x1b_Ga=T,f=32,s=1,v=1,i=41;AQIDBA==\x1b\\");
        assert!(terminal.kitty_graphics.get_image_on(41, false).is_none());
        assert_eq!(
            terminal.kitty_graphics.get_image_on(41, true).unwrap().data,
            [1, 2, 3, 4]
        );
        let observed = terminal
            .kitty_graphics
            .title_oracle_legacy_snapshot(terminal.vt.screen.grid.row_ids());
        assert_eq!(observed["access_order"], serde_json::json!([41]));
        assert_eq!(observed["images"], "[(41, KittyImage { generation: 1, format: Rgba8, width: 1, height: 1, data: [1, 2, 3, 4] })]");
        assert_eq!(observed["placements"], "[KittyPlacement { image_id: 41, placement_id: None, col: 2, row: 1, buffer_row: 1, cols: 1, rows: 1, src_x: 0, src_y: 0, src_width: None, src_height: None, z_index: 0 }]");
    }

    #[test]
    #[should_panic(expected = "legacy oracle requires unambiguous image IDs")]
    fn legacy_graphics_observer_cannot_collapse_equal_ids_from_two_screens() {
        let mut terminal = crate::terminal::TerminalState::new(6, 5);
        terminal.process_batch(b"\x1b_Ga=T,f=32,s=1,v=1,i=41;AQIDBA==\x1b\\\x1b[?1049h\x1b_Ga=T,f=32,s=1,v=1,i=41;BQYHCA==\x1b\\");
        terminal
            .kitty_graphics
            .title_oracle_legacy_snapshot(terminal.vt.screen.grid.row_ids());
    }

    #[test]
    fn legacy_projection_adapter_checks_file_groups_parts_and_refusal_flags() {
        use super::super::{
            ArchivedFileRow, ProjectedRowKind, ProjectionPlan, ProjectionPlanRow, RowSource,
        };
        use super::LegacyPlan;

        let terminal = crate::terminal::TerminalState::new(6, 2);
        let ids = terminal.vt.screen.grid.row_ids();
        let plan = ProjectionPlan {
            cols: 6,
            rows: (0..2)
                .map(|part| ProjectionPlanRow {
                    raw_slices: Default::default(),
                    row_source: Some(RowSource {
                        raw_row: ids[part],
                        raw_absolute_row: part,
                    }),
                    wrapped: part == 0,
                    kind: ProjectedRowKind::Raw,
                    archived_file: Some(ArchivedFileRow {
                        group: ids[0],
                        part,
                        synthetic_gap: false,
                        blocked: false,
                    }),
                })
                .collect(),
            raw_rows: Vec::new(),
            raw_slice_count: 0,
            spacer_count: 0,
            policy_revision: 1,
            effective_collapsed: Default::default(),
            resolved_collapses: Vec::new(),
            plan_revision: 1,
            chat_rows: Vec::new(),
            chat_dock_start: None,
        };
        let observed = format!("{:?}", LegacyPlan(&plan));
        assert!(observed.contains("wrapped: true, kind: Raw"));
        assert!(!observed.contains("archived_file"));
        for field in ["group", "part", "blocked", "synthetic_gap"] {
            let mut invalid = plan.clone();
            let file = invalid.rows[1].archived_file.as_mut().unwrap();
            match field {
                "group" => file.group = ids[1],
                "part" => file.part = 2,
                "blocked" => file.blocked = true,
                "synthetic_gap" => file.synthetic_gap = true,
                _ => unreachable!(),
            }
            assert!(
                std::panic::catch_unwind(|| format!("{:?}", LegacyPlan(&invalid))).is_err(),
                "{field}"
            );
        }
    }
}
