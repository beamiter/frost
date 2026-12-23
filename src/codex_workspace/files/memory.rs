//! Review state for a single panel and project. A thread's local entry IDs
//! change on resume. Never retain a rendered pane, action token or diff here.

use super::{Action, Change, Index, Note, Panel, Reviews, Snapshot};
use std::{collections::VecDeque, mem};

const INACTIVE_LIMIT: usize = 8;

struct Saved {
    marks: Reviews,
    notes: Vec<Note>,
}

#[derive(Default)]
pub(in crate::codex_workspace) struct Memory {
    // The project is implicit: changing roots drops the entire collection.
    parked: VecDeque<(String, Saved)>,
    // Paginated resume can publish the new id before the first history page.
    loading: Option<Saved>,
    archiving: Option<String>,
}

impl Memory {
    pub(in crate::codex_workspace) fn has_notes(&self) -> bool {
        self.loading
            .iter()
            .chain(self.parked.iter().map(|(_, saved)| saved))
            .any(|saved| !saved.notes.is_empty())
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    fn finish_archive(&mut self, next: &Snapshot) -> Option<String> {
        // A normal history refresh can omit older threads. Only remove
        // the explicit archive target once the server has confirmed it.
        if next.error.is_some() {
            self.archiving = None;
        }
        let id = self.archiving.take_if(|id| {
            next.ready
                && thread(next) != Some(id.as_str())
                && !next.threads.iter().any(|t| t.id == *id)
        })?;
        self.take(&id);
        Some(id)
    }

    fn take(&mut self, thread: &str) -> Option<Saved> {
        let index = self.parked.iter().position(|(id, _)| id == thread)?;
        self.parked.remove(index).map(|(_, saved)| saved)
    }

    fn park(&mut self, thread: &str, mut saved: Saved) {
        self.take(thread);
        // Incomplete changes cannot restore read marks. An empty review
        // should never displace another conversation's saved notes.
        saved.marks.retain(|_, mark| mark.resumable);
        if saved.marks.is_empty() && saved.notes.is_empty() {
            return;
        }
        self.parked.push_front((thread.to_owned(), saved));
        self.parked.truncate(INACTIVE_LIMIT);
    }
}

fn thread(snapshot: &Snapshot) -> Option<&str> {
    snapshot
        .thread_id
        .as_deref()
        .filter(|id| !snapshot.root.is_empty() && !id.trim().is_empty() && id.len() <= 128)
}

impl Index {
    fn rebind(&self, path: &str, previous: Change) -> Option<Change> {
        self.change_for(path).filter(|current| {
            current.resumable && previous.resumable && current.fingerprint == previous.fingerprint
        })
    }
}

impl Panel {
    pub(in crate::codex_workspace) fn has_review(&self, thread_id: &str) -> bool {
        if thread(&self.state) == Some(thread_id) {
            !self.file_reviews.is_empty()
                || !self.file_notes.is_empty()
                || self.review_memory.loading.is_some()
        } else {
            self.review_memory
                .parked
                .iter()
                .any(|(id, _)| id == thread_id)
        }
    }

    pub(in crate::codex_workspace) fn review_request(&mut self, action: &Action) {
        self.review_memory.archiving = match action {
            Action::Archive(id) => Some(id.clone()),
            _ => None,
        };
    }

    fn take_review(&mut self) -> Option<Saved> {
        self.review_memory.loading.take().or_else(|| {
            (!self.file_reviews.is_empty() || !self.file_notes.is_empty()).then(|| Saved {
                marks: mem::take(&mut self.file_reviews),
                notes: mem::take(&mut self.file_notes),
            })
        })
    }

    pub(in crate::codex_workspace) fn reconcile_review(&mut self, next: &Snapshot) {
        let changed = self.state.root != next.root || self.state.thread_id != next.thread_id;
        if changed {
            self.files = None;
            self.file_picks.clear();
        }
        if self.state.root != next.root {
            self.file_reviews.clear();
            self.file_notes.clear();
            self.review_memory = Memory::default();
            return;
        }

        let removed = self.review_memory.finish_archive(next);

        if changed {
            let outgoing = self.take_review();
            // Take the destination first: returning to the least recently
            // used thread when full must not evict it to make room.
            self.review_memory.loading = thread(next).and_then(|id| self.review_memory.take(id));
            if let (Some(id), Some(saved)) = (thread(&self.state), outgoing) {
                if removed.as_deref() != Some(id) {
                    self.review_memory.park(id, saved);
                }
            }
        }
        if !next.ready && self.review_memory.is_loading() {
            return;
        }
        let Some(mut saved) = self.review_memory.loading.take() else {
            return self.refresh_files(next);
        };
        let index = Index::new(next);
        saved.marks.retain(|path, old| {
            if let Some(current) = index.rebind(path, *old) {
                *old = current;
                true
            } else {
                false
            }
        });
        for note in &mut saved.notes {
            note.change = note.change.and_then(|old| index.rebind(&note.path, old));
        }
        self.file_reviews = saved.marks;
        self.file_notes = saved.notes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_workspace::{
        files::{
            notes::{self, tests::add, NoteAction},
            tests::{batch, files_open, fixture},
            Batch, Command, Outcome,
        },
        tests::snapshot,
    };
    use jterm_core::codex_ide::Thread;
    use std::sync::Arc;

    const PATH: &str = "src/lib.rs";

    fn session(id: &str) -> Snapshot {
        let mut state = fixture();
        state.thread_id = Some(id.into());
        state.running = false;
        state.entries[1].status = "completed".into();
        state.entries[1].details =
            "file\n--- src/lib.rs [update]\n+ x\n\n--- src/main.rs [update]\n+ y".into();
        state
    }

    fn record(p: &mut Panel) {
        let _ = p.open_files(&p.navigation.scope.clone());
        let token = p
            .files
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find(|item| item.path == PATH)
            .unwrap()
            .token
            .clone();
        assert!(matches!(
            p.file_action(&token, Command::ToggleReviewed),
            Outcome::Selected
        ));
        let text = p.state.thread_id.clone().unwrap_or_default();
        add(p, PATH, &format!("核对 {text}"));
        assert_eq!(p.file_notes.len(), 1);
    }

    fn reviewed(state: &Snapshot) -> Panel {
        let mut p = files_open(state);
        record(&mut p);
        p
    }

    fn expect_restored(p: &Panel) {
        let id = p.state.thread_id.as_deref().unwrap();
        assert!(p.has_review(id));
        assert_eq!(p.file_reviews[PATH].entry, p.state.entries[1].id);
        assert!(notes::body(&p.file_notes)
            .unwrap()
            .ends_with(&format!("核对 {id}")));
    }

    fn expect_stale(p: &Panel) {
        assert!(p.file_reviews.is_empty());
        assert_eq!(p.file_notes.len(), 1);
        assert!(p.file_notes[0].matches("核对 one"));
        assert!(notes::body(&p.file_notes).is_none());
    }

    #[test]
    fn paginated_resume_restores_saved_reviews_without_picks_editors_or_old_actions() {
        let mut p = reviewed(&session("one"));
        let item = p.files.as_ref().unwrap().items[0].token.clone();
        assert!(matches!(
            p.file_action(&item, Command::Toggle),
            Outcome::Selected
        ));
        let old_batch = p.files.as_ref().unwrap().batch.clone();
        batch(&mut p, Batch::Annotate(PATH.into()));
        let editor = p.files.as_ref().unwrap().focus();
        assert!(p.files.as_ref().unwrap().editing());
        p.apply_snapshot(Arc::new(session("two")));
        assert!(p.has_review("one"));
        assert!(!p.has_review("two"));
        assert!(p.file_picks.is_empty());
        assert!(p.files.is_none());
        assert!(!p.request_close());
        p.close_confirmation = None;
        record(&mut p);
        let mut loading = snapshot("/project", Some("one"));
        loading.ready = false;
        p.apply_snapshot(Arc::new(loading));
        assert!(p.has_review("one"));
        assert!(p.file_notes.is_empty());
        let _ = p.open_files(&p.navigation.scope.clone());
        assert!(p.files.is_none());
        let mut resumed = session("one");
        resumed.entries[1].id = 404;
        p.apply_snapshot(Arc::new(resumed));
        expect_restored(&p);
        let _ = p.open_files(&p.navigation.scope.clone());
        assert!(!p.files.as_ref().unwrap().editing());
        assert!(matches!(
            p.file_action(&item, Command::Toggle),
            Outcome::Ignore
        ));
        let _ = p.file_batch(&old_batch, Batch::Annotate(PATH.into()));
        assert!(!p.files.as_ref().unwrap().editing());
        batch(&mut p, Batch::Annotate(PATH.into()));
        let _ = p.file_note(&editor, NoteAction::Clear);
        expect_restored(&p);
        p.apply_snapshot(Arc::new(session("two")));
        expect_restored(&p);
    }

    #[test]
    fn incomplete_or_clipped_identical_changes_always_need_confirmation_on_resume() {
        for (status, text, details) in [
            ("inProgress", "file", "+ x"),
            ("completed", "file", ""),
            ("completed", "file", "file\n"),
            ("completed", "file", "file\n--- src/lib.rs [update]"),
            ("completed", "file", "+ x…"),
            ("completed", "file", "--- a\n+ x…\n\n--- b\n+ y"),
            ("completed", "file", "--- a [update]"),
            ("completed", "file", "--- a\n+ x\n\n--- b [update]"),
            ("completed", "差异预览已达上限", "+ x"),
            ("completed", "仅统计前 24 项", "+ x"),
            ("completed", "仅索引前 24 个路径", "+ x"),
        ] {
            let mut state = session("one");
            let change = &mut state.entries[1];
            change.status = status.into();
            change.text = text.into();
            change.details = details.into();
            let mut p = reviewed(&state);
            p.apply_snapshot(Arc::new(session("two")));
            p.apply_snapshot(Arc::new(state));
            expect_stale(&p);
        }
    }

    #[test]
    fn changed_or_missing_patch_cannot_reactivate_even_when_later_replayed() {
        for missing in [false, true] {
            let mut p = reviewed(&session("one"));
            p.apply_snapshot(Arc::new(session("two")));
            let mut updated = session("one");
            if missing {
                updated.entries.clear();
            } else {
                updated.entries[1].details = "+ different".into();
            }
            p.apply_snapshot(Arc::new(updated));
            expect_stale(&p);
            p.apply_snapshot(Arc::new(session("two")));
            p.apply_snapshot(Arc::new(session("one")));
            expect_stale(&p);
        }
    }

    #[test]
    fn newest_change_in_transcript_order_rebinds_each_path_independently() {
        let mut p = reviewed(&session("one"));
        let second = p.files.as_ref().unwrap().items[0].token.clone();
        assert!(matches!(
            p.file_action(&second, Command::ToggleReviewed),
            Outcome::Selected
        ));
        add(&mut p, "src/main.rs", "第二条");
        p.apply_snapshot(Arc::new(session("two")));

        let mut resumed = session("one");
        let mut older = resumed.entries[1].clone();
        older.id = 999;
        older.details = "+ older page".into();
        resumed.entries.insert(0, older);
        let mut latest = resumed.entries[2].clone();
        latest.id = 12;
        latest.paths = vec![PATH.into()];
        latest.details = "+ new patch".into();
        resumed.entries.push(latest);
        p.apply_snapshot(Arc::new(resumed));
        assert_eq!(p.file_reviews.len(), 1);
        assert_eq!(p.file_reviews["src/main.rs"].entry, 9);
        let body = notes::body(&p.file_notes).unwrap();
        assert!(body.contains("第二条"));
        assert!(!body.contains("核对 one"));
    }

    #[test]
    fn failed_resume_keeps_the_original_thread_but_missing_history_requires_review() {
        let mut p = reviewed(&session("one"));
        p.review_request(&Action::Resume("two".into()));
        let mut failure = session("one");
        failure.error = Some("resume failed".into());
        p.apply_snapshot(Arc::new(failure));
        expect_restored(&p);
        p.apply_snapshot(Arc::new(session("two")));
        let mut history = snapshot("/project", Some("one"));
        history.ready = false;
        p.apply_snapshot(Arc::new(history.clone()));
        history.ready = true;
        history.error = Some("history failed".into());
        p.apply_snapshot(Arc::new(history.clone()));
        expect_stale(&p);
        assert!(p.can_resume("one"));
        p.review_request(&Action::Resume("one".into()));
        history.ready = false;
        history.error = None;
        p.apply_snapshot(Arc::new(history));
        assert!(!p.can_resume("one"));
        p.apply_snapshot(Arc::new(session("one")));
        assert!(!p.can_resume("one"));
        expect_stale(&p);
        let _ = p.open_files(&p.navigation.scope.clone());
        add(&mut p, PATH, " 已重新核对");
        assert!(notes::body(&p.file_notes).unwrap().contains("已重新核对"));
    }

    #[test]
    fn revisiting_the_oldest_of_eight_keeps_it_and_evicts_its_neighbor_next() {
        let mut p = reviewed(&session("0"));
        for id in 1..=8 {
            p.apply_snapshot(Arc::new(session(&id.to_string())));
            record(&mut p);
        }
        p.apply_snapshot(Arc::new(session("0")));
        expect_restored(&p);
        assert!(p.has_review("1"));
        p.apply_snapshot(Arc::new(session("9")));
        assert!(!p.has_review("1"));
        assert!(p.has_review("2"));
        assert!(p.has_review("0"));
        p.apply_snapshot(Arc::new(session("1")));
        assert!(p.file_notes.is_empty() && p.file_reviews.is_empty());
    }

    #[test]
    fn project_change_disconnect_and_missing_ids_cannot_carry_reviews() {
        for destination in [snapshot("/other", Some("two")), Snapshot::default()] {
            let mut p = reviewed(&session("one"));
            p.apply_snapshot(Arc::new(session("two")));
            record(&mut p);
            p.apply_snapshot(Arc::new(destination));
            assert!(!p.has_review("two"));
            p.apply_snapshot(Arc::new(session("one")));
            assert!(!p.has_review("one"));
            assert!(p.request_close());
        }
        for id in [None, Some("  ".into())] {
            let mut anonymous = session("one");
            anonymous.thread_id = id;
            let mut p = reviewed(&anonymous);
            p.apply_snapshot(Arc::new(session("one")));
            assert!(!p.has_review("one"));
            p.apply_snapshot(Arc::new(anonymous));
            assert!(p.file_notes.is_empty() && p.file_reviews.is_empty());
        }
    }

    #[test]
    fn history_omission_and_failed_archive_keep_reviews_but_success_forgets_only_its_target() {
        let mut p = reviewed(&session("one"));
        let mut two = session("two");
        two.threads.push(Thread {
            id: "one".into(),
            title: "first".into(),
        });
        p.apply_snapshot(Arc::new(two.clone()));
        record(&mut p);
        p.review_request(&Action::Archive("one".into()));
        two.error = Some("failed".into());
        p.apply_snapshot(Arc::new(two.clone()));
        p.apply_snapshot(Arc::new(session("two")));
        assert!(p.has_review("one"));
        two.error = None;
        p.apply_snapshot(Arc::new(two));
        p.review_request(&Action::Archive("one".into()));
        p.apply_snapshot(Arc::new(session("two")));
        assert!(!p.has_review("one"));
        expect_restored(&p);
        p.review_request(&Action::Archive("two".into()));
        p.apply_snapshot(Arc::new(snapshot("/project", None)));
        p.apply_snapshot(Arc::new(session("two")));
        assert!(!p.has_review("two"));
        assert!(p.request_close());
    }

    #[test]
    fn reselecting_an_active_thread_keeps_local_marks_even_if_a_request_fails() {
        let mut state = session("one");
        state.entries[1].details.push('…');
        let mut p = reviewed(&state);
        assert!(!p.can_resume("one"));
        assert!(p.can_resume("two"));
        p.review_request(&Action::Resume("one".into()));
        state.ready = false;
        p.apply_snapshot(Arc::new(state.clone()));
        expect_restored(&p);
        state.ready = true;
        state.error = Some("reload failed".into());
        p.apply_snapshot(Arc::new(state));
        assert!(!p.can_resume("one"));
        expect_restored(&p);
    }

    #[test]
    fn clipped_read_marks_alone_cannot_evict_another_threads_notes() {
        let mut p = reviewed(&session("one"));
        for id in 0..12 {
            let mut state = session(&id.to_string());
            state.entries[1].details.push('…');
            p.apply_snapshot(Arc::new(state));
            let _ = p.open_files(&p.navigation.scope.clone());
            let item = p.files.as_ref().unwrap().items[0].token.clone();
            assert!(matches!(
                p.file_action(&item, Command::ToggleReviewed),
                Outcome::Selected
            ));
        }
        p.apply_snapshot(Arc::new(session("one")));
        expect_restored(&p);
        assert!(!p.has_review("11"));
    }

    #[test]
    fn interrupted_history_waits_for_a_complete_snapshot() {
        let mut p = reviewed(&session("one"));
        p.apply_snapshot(Arc::new(session("two")));
        let mut resumed = session("one");
        resumed.entries[1].id = 18;
        let mut first = snapshot("/project", Some("one"));
        first.ready = false;
        first.error = Some("offline".into());
        p.apply_snapshot(Arc::new(first));
        assert!(p.has_review("one"));
        p.apply_snapshot(Arc::new(session("three")));
        p.apply_snapshot(Arc::new(resumed));
        expect_restored(&p);
    }

    #[test]
    fn history_filters_only_thread_labels_without_touching_active_or_parked_reviews() {
        use iced::widget::text_editor;

        let mut p = reviewed(&session("one"));
        p.draft.active.input = text_editor::Content::with_text("private draft one");
        p.apply_snapshot(Arc::new(session("two")));
        record(&mut p);
        let mut state = session("three");
        state.threads = [
            ("three", "Résumé"),
            ("one", "订单 api @draft"),
            ("two", "订单 API"),
            ("four", "@reviewed"),
            ("five", "@review CLI"),
        ]
        .into_iter()
        .map(|(id, title)| Thread {
            id: id.into(),
            title: title.into(),
        })
        .collect();
        p.apply_snapshot(Arc::new(state));
        p.draft.active.input = text_editor::Content::with_text("private draft three");
        let owner = p.owner.clone();
        for (query, expected) in [
            ("  @ReVieW  ", vec!["one", "two"]),
            ("@REVIEW\t订单 Api ", vec!["one", "two"]),
            ("@review TWO", vec!["two"]),
            ("@review @draft", vec!["one"]),
            ("@DraFt", vec!["three", "one"]),
            ("@WORK", vec!["three", "one", "two"]),
            ("@work 订单", vec!["one", "two"]),
            (" @BoTh ", vec!["one"]),
            ("@both 订单", vec!["one"]),
            ("@both two", vec![]),
            ("@work private", vec![]),
            ("@@work", vec![]),
            ("@@both", vec![]),
            ("@draft  RÉSUMÉ", vec!["three"]),
            ("@draft private", vec![]),
            ("@review 核对", vec![]),
            ("@reviewed", vec!["four"]),
            ("@@reviewed", vec![]),
            ("@@review", vec!["four", "five"]),
            ("@@DRAFT", vec!["one"]),
            (" @@review CLI ", vec!["five"]),
            ("订单", vec!["one", "two"]),
            ("  ", vec!["three", "one", "two", "four", "five"]),
        ] {
            p.history_filter = query.into();
            assert_eq!(
                p.matching_threads()
                    .iter()
                    .map(|t| t.id.as_str())
                    .collect::<Vec<_>>(),
                expected,
                "{query:?}"
            );
        }
        assert_eq!(p.owner, owner);
        assert_eq!(p.state.thread_id.as_deref(), Some("three"));
        assert_eq!(p.draft.active.input.text(), "private draft three");
        p.apply_snapshot(Arc::new(session("one")));
        assert_eq!(p.draft.active.input.text(), "private draft one");
        expect_restored(&p);
    }

    #[test]
    fn first_page_retry_does_not_require_a_visible_review_or_draft_row() {
        use iced::widget::text_editor;
        for mode in ["marks", "notes", "draft"] {
            let mut one = session("one");
            one.threads.push(Thread {
                id: "one".into(),
                title: "Hello".into(),
            });
            let mut p = files_open(&one);
            if mode == "draft" {
                p.draft.active.input = text_editor::Content::with_text("unsent");
                p.history_filter = "@draft HELLO".into();
            } else {
                record(&mut p);
                if mode == "marks" {
                    p.file_notes.clear();
                }
                p.history_filter = "@review HELLO".into();
            }
            let mut two = session("two");
            two.threads.clone_from(&one.threads);
            p.apply_snapshot(Arc::new(two.clone()));
            assert_eq!(p.matching_threads().len(), 1);
            let mut failed = one.clone();
            failed.entries.clear();
            failed.ready = false;
            p.apply_snapshot(Arc::new(failed.clone()));
            assert!(p.retry_thread(&p.owner, failed.revision).is_none());
            failed.ready = true;
            failed.error = Some("first page failed".into());
            failed.revision = 7;
            p.apply_snapshot(Arc::new(failed.clone()));
            let owner = p.owner.clone();
            assert_eq!(p.matching_threads().is_empty(), mode == "marks");
            assert_eq!(p.retry_thread(&owner, 7), Some("one"));
            assert!(p.retry_thread(&owner, 6).is_none());
            p.apply_snapshot(Arc::new(one));
            assert!(p.retry_thread(&owner, 7).is_none());
            assert!(p.retry_thread(&owner, p.state.revision).is_none());
            match mode {
                "draft" => assert_eq!(p.draft.active.input.text(), "unsent"),
                "notes" => expect_stale(&p),
                _ => assert!(!p.has_review("one")),
            }
            p.apply_snapshot(Arc::new(two));
            p.apply_snapshot(Arc::new(failed.clone()));
            assert!(p.retry_thread(&owner, 7).is_none());
            failed.threads.clear();
            p.apply_snapshot(Arc::new(failed));
            assert!(p.retry_thread(&p.owner, 7).is_none());
        }
    }
}
