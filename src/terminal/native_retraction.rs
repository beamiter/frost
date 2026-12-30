//! Private experimental ownership adapter. No raw buffer or VT is borrowed by
//! OwnerView. Old profiles use the same pure idle/echo/unregister helpers.
use super::*;
use jterm_engine::frost_retraction::{
    self as rt, OwnerCommit, PrintTicket, Refusal, RetractionHost,
};
use jterm_engine::{
    frost_csi::{FrostCsiEffect, FrostCsiHost},
    native_terminal::{NativeTerminal, NativeTerminalHost},
    protocol_state::ProtocolState,
    screen::ScreenState,
};
use std::{num::NonZeroU64, ops::Range};

pub(super) fn bump(t: &mut TerminalState) {
    t.native_owner_epoch = t.native_owner_epoch.and_then(|n| n.checked_add(1));
}
pub(super) fn begin(t: &mut TerminalState) -> bool {
    let Some(id) = jterm_engine::native_graphemes::NativeGraphemeInput::fresh_scope() else {
        return false;
    };
    t.native_owner_incarnation = Some(id);
    t.native_owner_epoch = Some(1);
    true
}
pub(super) fn reset(t: &mut TerminalState) {
    if t.native_owner_incarnation.is_some() && !begin(t) {
        t.native_owner_incarnation = None;
        t.native_owner_epoch = None;
    }
}
fn zone_key(z: &ZoneState) -> (u8, usize, usize, usize) {
    match *z {
        ZoneState::Idle => (0, 0, 0, 0),
        ZoneState::PromptStarted(a) => (1, a, 0, 0),
        ZoneState::CommandStarted(a, b) => (2, a, b, 0),
        ZoneState::OutputStarted(a, b, c) => (3, a, b, c),
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowContext {
    alternate: bool,
    absolute: usize,
    row_id: Option<RawRowId>,
}
impl RowContext {
    fn read(t: &TerminalState, row: usize) -> Self {
        Self {
            alternate: t.vt.screen.use_alt_buffer,
            absolute: t.scrollback.len().saturating_add(row),
            row_id: t.vt.screen.grid.raw_row_id(row),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IdleGeometry {
    initial_col: usize,
    columns: usize,
    start_row: usize,
    start_row_id: Option<RawRowId>,
    start_col: usize,
    last_row: usize,
    last_row_id: Option<RawRowId>,
    last_col_end: usize,
    anchor_started: bool,
    rows_evicted: bool,
}
struct IdleRefs<'a> {
    initial_col: &'a mut usize,
    columns: &'a mut usize,
    start_row: &'a mut usize,
    start_row_id: &'a mut Option<RawRowId>,
    start_col: &'a mut usize,
    last_row: &'a mut usize,
    last_row_id: &'a mut Option<RawRowId>,
    last_col_end: &'a mut usize,
    anchor_started: &'a mut bool,
    rows_evicted: &'a mut bool,
}
impl IdleRefs<'_> {
    fn snapshot(&self) -> IdleGeometry {
        IdleGeometry {
            initial_col: *self.initial_col,
            columns: *self.columns,
            start_row: *self.start_row,
            start_row_id: *self.start_row_id,
            start_col: *self.start_col,
            last_row: *self.last_row,
            last_row_id: *self.last_row_id,
            last_col_end: *self.last_col_end,
            anchor_started: *self.anchor_started,
            rows_evicted: *self.rows_evicted,
        }
    }
    fn restore(&mut self, g: IdleGeometry) {
        *self.initial_col = g.initial_col;
        *self.columns = g.columns;
        *self.start_row = g.start_row;
        *self.start_row_id = g.start_row_id;
        *self.start_col = g.start_col;
        *self.last_row = g.last_row;
        *self.last_row_id = g.last_row_id;
        *self.last_col_end = g.last_col_end;
        *self.anchor_started = g.anchor_started;
        *self.rows_evicted = g.rows_evicted;
    }
}
fn idle_refs(p: &mut IdleBackgroundOutput) -> IdleRefs<'_> {
    IdleRefs {
        initial_col: &mut p.initial_col,
        columns: &mut p.columns,
        start_row: &mut p.start_row,
        start_row_id: &mut p.start_row_id,
        start_col: &mut p.start_col,
        last_row: &mut p.last_row,
        last_row_id: &mut p.last_row_id,
        last_col_end: &mut p.last_col_end,
        anchor_started: &mut p.anchor_started,
        rows_evicted: &mut p.rows_evicted,
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Geometry {
    command_row: Option<usize>,
    output_start_col: Option<usize>,
    output_start_id: Option<RawRowId>,
    output_row: Option<usize>,
    output_col: Option<usize>,
    output_id: Option<RawRowId>,
    idle: Option<IdleGeometry>,
}
struct GeometryRefs<'a> {
    command_row: &'a mut Option<usize>,
    output_start_col: &'a mut Option<usize>,
    output_start_id: &'a mut Option<RawRowId>,
    output_row: &'a mut Option<usize>,
    output_col: &'a mut Option<usize>,
    output_id: &'a mut Option<RawRowId>,
    idle: Option<IdleRefs<'a>>,
}
impl GeometryRefs<'_> {
    fn snapshot(&self) -> Geometry {
        Geometry {
            command_row: *self.command_row,
            output_start_col: *self.output_start_col,
            output_start_id: *self.output_start_id,
            output_row: *self.output_row,
            output_col: *self.output_col,
            output_id: *self.output_id,
            idle: self.idle.as_ref().map(IdleRefs::snapshot),
        }
    }
    fn restore(&mut self, g: Geometry) {
        *self.command_row = g.command_row;
        *self.output_start_col = g.output_start_col;
        *self.output_start_id = g.output_start_id;
        *self.output_row = g.output_row;
        *self.output_col = g.output_col;
        *self.output_id = g.output_id;
        match (&mut self.idle, g.idle) {
            (Some(p), Some(g)) => p.restore(g),
            (None, None) => {}
            _ => unreachable!("prepared idle shape"),
        }
    }
    fn echo(&mut self, ctx: RowContext, zone: (u8, usize, usize, usize), columns: Range<usize>) {
        if ctx.alternate {
            return;
        }
        if zone.0 == 2 {
            *self.command_row = Some(self.command_row.unwrap_or(ctx.absolute).max(ctx.absolute));
        }
        if zone.0 == 3 {
            match (*self.output_row).cmp(&Some(ctx.absolute)) {
                std::cmp::Ordering::Less => {
                    *self.output_row = Some(ctx.absolute);
                    *self.output_col = Some(columns.end);
                    *self.output_id = ctx.row_id
                }
                std::cmp::Ordering::Equal => {
                    if *self.output_id != ctx.row_id {
                        *self.output_id = None
                    }
                    *self.output_col =
                        Some(self.output_col.unwrap_or(columns.end).max(columns.end));
                }
                _ => {}
            }
            if ctx.absolute == zone.3 {
                *self.output_start_col = Some(
                    self.output_start_col
                        .unwrap_or(columns.start)
                        .min(columns.start),
                );
            }
        }
    }
    fn idle(
        &mut self,
        ctx: RowContext,
        zone: (u8, usize, usize, usize),
        dirty: bool,
        columns: Range<usize>,
        nonblank: bool,
    ) {
        if ctx.alternate || dirty || zone.0 != 2 {
            return;
        }
        let Some(p) = self.idle.as_mut() else { return };
        if !*p.anchor_started {
            if nonblank {
                *p.start_row = ctx.absolute;
                *p.start_row_id = ctx.row_id;
                *p.start_col = columns.start;
                *p.last_row = ctx.absolute;
                *p.last_row_id = ctx.row_id;
                *p.last_col_end = columns.end;
                *p.anchor_started = true;
            }
            return;
        }
        if ctx.absolute < *p.start_row {
            *p.start_row = ctx.absolute;
            *p.start_row_id = ctx.row_id;
            *p.start_col = columns.start
        } else if ctx.absolute == *p.start_row {
            if *p.start_row_id != ctx.row_id {
                *p.start_row_id = None
            }
            *p.start_col = (*p.start_col).min(columns.start)
        }
        if ctx.absolute > *p.last_row {
            *p.last_row = ctx.absolute;
            *p.last_row_id = ctx.row_id;
            *p.last_col_end = columns.end
        } else if ctx.absolute == *p.last_row {
            if *p.last_row_id != ctx.row_id {
                *p.last_row_id = None
            }
            *p.last_col_end = (*p.last_col_end).max(columns.end)
        }
    }
}
fn geometry_refs(t: &mut TerminalState) -> GeometryRefs<'_> {
    GeometryRefs {
        command_row: &mut t.current_command_extent_row,
        output_start_col: &mut t.current_output_start_col,
        output_start_id: &mut t.current_output_start_row_id,
        output_row: &mut t.current_output_extent_row,
        output_col: &mut t.current_output_extent_col,
        output_id: &mut t.current_output_extent_row_id,
        idle: t.idle_background_output.as_mut().map(idle_refs),
    }
}
pub(super) fn echo(t: &mut TerminalState, a: usize, b: usize) {
    // Every write retires the old ownership proof, even without shell markers.
    // Only a primary-screen command or its output has an extent to maintain.
    bump(t);
    if t.vt.screen.use_alt_buffer
        || matches!(
            t.current_zone_state,
            ZoneState::Idle | ZoneState::PromptStarted(_)
        )
    {
        return;
    }
    let ctx = RowContext::read(t, t.vt.screen.cursor_row);
    let z = zone_key(&t.current_zone_state);
    geometry_refs(t).echo(ctx, z, a..b)
}
pub(super) fn idle(t: &mut TerminalState, a: usize, b: usize, nonblank: bool) {
    bump(t);
    if !t.idle_background_capture_active() {
        return;
    }
    let ctx = RowContext::read(t, t.vt.screen.cursor_row);
    let z = zone_key(&t.current_zone_state);
    let dirty = t.idle_prompt_input_dirty;
    geometry_refs(t).idle(ctx, z, dirty, a..b, nonblank)
}
fn unregister(
    provenance: &mut HashMap<u64, FinishedOutputProvenance>,
    owners: &mut HashMap<RawRowId, Vec<FinishedOutputOwner>>,
    id: u64,
) -> bool {
    let Some(p) = provenance.remove(&id) else {
        return false;
    };
    for row in p.row_ids {
        if let Some(v) = owners.get_mut(&row) {
            v.retain(|o| o.zone_id != id);
            if v.is_empty() {
                owners.remove(&row);
            }
        }
    }
    true
}
pub(super) fn unregister_zone(t: &mut TerminalState, id: u64) -> bool {
    unregister(
        &mut t.finished_output_provenance,
        &mut t.finished_output_owners,
        id,
    )
}
fn owner_equal(a: &[FinishedOutputOwner], b: &[FinishedOutputOwner]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a.zone_id == b.zone_id && a.start == b.start && a.end == b.end)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Context {
    incarnation: Option<NonZeroU64>,
    epoch: Option<u64>,
    prompt: u64,
    completed: u64,
    history: u64,
    history_len: usize,
    zone: (u8, usize, usize, usize),
    taints: [bool; 6],
    command_start: Option<usize>,
}
impl Context {
    fn read(t: &TerminalState) -> Self {
        Self {
            incarnation: t.native_owner_incarnation,
            epoch: t.native_owner_epoch,
            prompt: t.agent_prompt_generation,
            completed: t.completed_history_revision,
            history: t.history_revision,
            history_len: t.scrollback.len(),
            zone: zone_key(&t.current_zone_state),
            taints: [
                t.agent_prompt_input_tainted,
                t.prompt_submission_pending,
                t.prompt_cancel_pending,
                t.chat_native_takeover,
                t.idle_prompt_input_dirty,
                t.pending_prompt_typeahead,
            ],
            command_start: t.current_command_start_col,
        }
    }
}
struct Seal {
    context: Context,
    geometry: Geometry,
    index: Vec<FinishedOutputOwner>,
}
pub(super) struct OwnershipCheckpoint {
    ticket: PrintTicket,
    before: Geometry,
    before_context: Context,
    original: Vec<(u64, FinishedOutputProvenance)>,
    index: Vec<FinishedOutputOwner>,
    post: Option<Seal>,
}
pub(super) struct Prepared {
    checkpoint: OwnershipCheckpoint,
    next_epoch: u64,
}
trait ClearCache {
    fn clear(&mut self);
}
impl<T> ClearCache for Option<T> {
    fn clear(&mut self) {
        *self = None;
    }
}
pub(super) struct OwnerView<'a> {
    geometry: GeometryRefs<'a>,
    provenance: &'a mut HashMap<u64, FinishedOutputProvenance>,
    owners: &'a mut HashMap<RawRowId, Vec<FinishedOutputOwner>>,
    epoch: &'a mut Option<u64>,
    context: Context,
    row: RowContext,
    versions: &'a mut Vec<u64>,
    version: u64,
    caches: [&'a mut dyn ClearCache; 3],
}
impl OwnerCommit<Prepared> for OwnerView<'_> {
    fn validate(&self, p: &Prepared) -> bool {
        let Some(post) = &p.checkpoint.post else {
            return false;
        };
        let mut c = self.context;
        c.epoch = *self.epoch;
        c == post.context
            && self.geometry.snapshot() == post.geometry
            && owner_equal(
                self.owners
                    .get(&p.checkpoint.ticket.row_id())
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                &post.index,
            )
            && p.checkpoint
                .original
                .iter()
                .all(|(id, _)| !self.provenance.contains_key(id))
    }
    fn restore_and_observe_idle(&mut self, p: &mut Prepared, t: &PrintTicket, track: bool) {
        self.geometry.restore(p.checkpoint.before);
        for (id, prov) in p.checkpoint.original.drain(..) {
            self.provenance.insert(id, prov);
        }
        if p.checkpoint.index.is_empty() {
            self.owners.remove(&t.row_id());
        } else {
            self.owners
                .insert(t.row_id(), std::mem::take(&mut p.checkpoint.index));
        }
        if track {
            self.geometry.idle(
                self.row,
                self.context.zone,
                self.context.taints[4],
                t.columns().start..t.columns().start + 1,
                true,
            )
        }
    }
    fn finish_written(&mut self, p: Prepared, m: &jterm_engine::screen::RowMutation) {
        let mut ids = [None; 2];
        let mut n = 0;
        if let Some(v) = self.owners.get(&m.row_id) {
            for o in v {
                if m.changed.start < o.end && o.start < m.changed.end {
                    ids[n] = Some(o.zone_id);
                    n += 1;
                }
            }
        }
        for id in ids.into_iter().flatten() {
            unregister(self.provenance, self.owners, id);
        }
        self.geometry.echo(
            self.row,
            self.context.zone,
            m.printed.clone().expect("narrow print"),
        );
        if let Some(v) = self.versions.get_mut(m.row) {
            *v = self.version;
        }
        for cache in &mut self.caches {
            cache.clear();
        }
        *self.epoch = Some(p.next_epoch);
    }
}
pub(super) struct Adapter<'a>(pub(super) &'a mut TerminalState);
impl NativeTerminalHost for Adapter<'_> {
    fn native_terminal(&mut self) -> &mut NativeTerminal {
        &mut self.0.vt
    }
    fn native_effect(&mut self, e: jterm_engine::native_terminal::NativeEffect<'_>) {
        self.0.native_effect(e)
    }
    fn idle_capture_active(&self) -> bool {
        self.0.idle_capture_active()
    }
}
impl FrostCsiHost for Adapter<'_> {
    fn csi_state(&mut self) -> (&mut ScreenState, &mut ProtocolState) {
        self.0.csi_state()
    }
    fn csi_effect(&mut self, e: FrostCsiEffect<'_>) {
        self.0.csi_effect(e)
    }
    fn allow_alt_archive(&self) -> bool {
        self.0.allow_alt_archive()
    }
    fn background_is_dark(&self) -> bool {
        self.0.background_is_dark()
    }
    fn graphic_width(c: char) -> usize {
        <TerminalState as FrostCsiHost>::graphic_width(c)
    }
}
impl RetractionHost for Adapter<'_> {
    type Checkpoint = OwnershipCheckpoint;
    type Prepared = Prepared;
    type Owners<'a>
        = OwnerView<'a>
    where
        Self: 'a;
    fn capture_before_idle(&self, t: &PrintTicket) -> Result<OwnershipCheckpoint, Refusal> {
        let s = &*self.0;
        if s.native_owner_incarnation.is_none() || s.native_owner_epoch.is_none() {
            return Err(Refusal::EpochExhausted);
        }
        if s.kitty_graphics.placements_on(false).next().is_some() || t.row() >= s.row_versions.len()
        {
            return Err(Refusal::Geometry);
        }
        let index = s
            .finished_output_owners
            .get(&t.row_id())
            .map(Vec::as_slice)
            .unwrap_or_default();
        if index.len() > rt::MAX_OWNER_ZONES {
            return Err(Refusal::OwnerBudget);
        }
        for (i, a) in index.iter().enumerate() {
            for b in &index[i + 1..] {
                if a.zone_id == b.zone_id || a.start < b.end && b.start < a.end {
                    return Err(Refusal::OwnerShape);
                }
            }
        }
        let mut original = Vec::with_capacity(rt::MAX_OWNER_ZONES);
        for o in index {
            if o.start < t.columns().end && t.columns().start < o.end {
                let p = s
                    .finished_output_provenance
                    .get(&o.zone_id)
                    .ok_or(Refusal::OwnerShape)?;
                if p.row_ids.len() != 1
                    || p.row_ids[0] != t.row_id()
                    || p.range.start.row != t.row_id()
                    || p.range.end.row != t.row_id()
                {
                    return Err(Refusal::OwnerBudget);
                }
                if p.range.zone_id != o.zone_id
                    || p.range.start.col != o.start
                    || p.range.end.col != o.end
                    || o.end > s.vt.screen.grid.cols()
                {
                    return Err(Refusal::OwnerShape);
                }
                original.push((o.zone_id, p.clone()));
            }
        }
        let cost = std::mem::size_of::<OwnershipCheckpoint>()
            + 2 * std::mem::size_of::<(u64, FinishedOutputProvenance)>()
            + 2 * std::mem::size_of::<RawRowId>()
            + 4 * std::mem::size_of::<FinishedOutputOwner>();
        if cost > rt::MAX_OWNER_CHECKPOINT_BYTES {
            return Err(Refusal::OwnerBudget);
        }
        let before = Geometry {
            command_row: s.current_command_extent_row,
            output_start_col: s.current_output_start_col,
            output_start_id: s.current_output_start_row_id,
            output_row: s.current_output_extent_row,
            output_col: s.current_output_extent_col,
            output_id: s.current_output_extent_row_id,
            idle: s.idle_background_output.as_ref().map(|p| IdleGeometry {
                initial_col: p.initial_col,
                columns: p.columns,
                start_row: p.start_row,
                start_row_id: p.start_row_id,
                start_col: p.start_col,
                last_row: p.last_row,
                last_row_id: p.last_row_id,
                last_col_end: p.last_col_end,
                anchor_started: p.anchor_started,
                rows_evicted: p.rows_evicted,
            }),
        };
        Ok(OwnershipCheckpoint {
            ticket: t.clone(),
            before,
            before_context: Context::read(s),
            original,
            index: index.to_vec(),
            post: None,
        })
    }
    fn seal_after_written(
        &self,
        c: &mut OwnershipCheckpoint,
        t: &PrintTicket,
    ) -> Result<(), Refusal> {
        if c.ticket != *t {
            return Err(Refusal::StaleSource);
        }
        let s = &*self.0;
        let context = Context::read(s);
        let mut prior = c.before_context;
        prior.epoch = context.epoch;
        if prior != context {
            return Err(Refusal::StaleSource);
        }
        if context.epoch.is_none() {
            return Err(Refusal::EpochExhausted);
        }
        let mut geometry = c.before;
        geometry.command_row = s.current_command_extent_row;
        geometry.output_start_col = s.current_output_start_col;
        geometry.output_start_id = s.current_output_start_row_id;
        geometry.output_row = s.current_output_extent_row;
        geometry.output_col = s.current_output_extent_col;
        geometry.output_id = s.current_output_extent_row_id;
        geometry.idle = s.idle_background_output.as_ref().map(|p| IdleGeometry {
            initial_col: p.initial_col,
            columns: p.columns,
            start_row: p.start_row,
            start_row_id: p.start_row_id,
            start_col: p.start_col,
            last_row: p.last_row,
            last_row_id: p.last_row_id,
            last_col_end: p.last_col_end,
            anchor_started: p.anchor_started,
            rows_evicted: p.rows_evicted,
        });
        if c.before.idle.is_some() != geometry.idle.is_some() {
            return Err(Refusal::OwnerShape);
        }
        c.post = Some(Seal {
            context,
            geometry,
            index: s
                .finished_output_owners
                .get(&t.row_id())
                .cloned()
                .unwrap_or_default(),
        });
        Ok(())
    }
    fn prepare_retraction(
        &self,
        c: OwnershipCheckpoint,
        t: &PrintTicket,
    ) -> Result<Prepared, Refusal> {
        if c.ticket != *t {
            return Err(Refusal::StaleSource);
        }
        let s = &*self.0;
        if s.kitty_graphics.placements_on(false).next().is_some() {
            return Err(Refusal::Geometry);
        }
        let post = c.post.as_ref().ok_or(Refusal::Unarmed)?;
        if post.context != Context::read(s)
            || !c
                .original
                .iter()
                .all(|(id, _)| !s.finished_output_provenance.contains_key(id))
        {
            return Err(Refusal::StaleSource);
        }
        if s.finished_output_provenance.capacity()
            < s.finished_output_provenance.len() + c.original.len()
            || s.finished_output_owners.capacity()
                < s.finished_output_owners.len()
                    + usize::from(
                        !c.index.is_empty() && !s.finished_output_owners.contains_key(&t.row_id()),
                    )
        {
            return Err(Refusal::OwnerBudget);
        }
        let next_epoch = s
            .native_owner_epoch
            .and_then(|n| n.checked_add(1))
            .ok_or(Refusal::EpochExhausted)?;
        Ok(Prepared {
            checkpoint: c,
            next_epoch,
        })
    }
    fn split_commit(&mut self) -> (&mut NativeTerminal, OwnerView<'_>) {
        let t = &mut *self.0;
        let context = Context::read(t);
        let row = RowContext::read(t, t.vt.screen.cursor_row);
        let TerminalState {
            vt,
            current_command_extent_row,
            current_output_start_col,
            current_output_start_row_id,
            current_output_extent_row,
            current_output_extent_col,
            current_output_extent_row_id,
            idle_background_output,
            finished_output_provenance,
            finished_output_owners,
            native_owner_epoch,
            row_versions,
            grid_version,
            projection_plan_cache,
            projected_viewport_cache,
            visible_cells_cache,
            ..
        } = t;
        let geometry = GeometryRefs {
            command_row: current_command_extent_row,
            output_start_col: current_output_start_col,
            output_start_id: current_output_start_row_id,
            output_row: current_output_extent_row,
            output_col: current_output_extent_col,
            output_id: current_output_extent_row_id,
            idle: idle_background_output.as_mut().map(idle_refs),
        };
        (
            vt,
            OwnerView {
                geometry,
                provenance: finished_output_provenance,
                owners: finished_output_owners,
                epoch: native_owner_epoch,
                context,
                row,
                versions: row_versions,
                version: *grid_version,
                caches: [
                    projection_plan_cache,
                    projected_viewport_cache,
                    visible_cells_cache,
                ],
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_geometry_matches_unconditional_observers_across_shell_states() {
        for zone in [
            ZoneState::Idle,
            ZoneState::PromptStarted(0),
            ZoneState::CommandStarted(0, 0),
            ZoneState::OutputStarted(0, 0, 1),
        ] {
            for flags in 0..8 {
                let mut t = TerminalState::new(80, 4);
                t.current_zone_state = zone.clone();
                t.vt.screen.use_alt_buffer = flags & 1 != 0;
                t.idle_prompt_input_dirty = flags & 2 != 0;
                t.idle_background_output =
                    (flags & 4 != 0).then(|| IdleBackgroundOutput::new(0, 0, 80));
                t.native_owner_epoch = Some(1);
                // A space before the first glyph, a wide glyph, a leftward
                // rewrite and a trailing blank on the following row.
                for (row, start, end, nonblank) in [
                    (1, 0, 1, false),
                    (1, 4, 6, true),
                    (1, 2, 3, true),
                    (2, 0, 1, false),
                ] {
                    t.vt.screen.cursor_row = row;
                    let ctx = RowContext::read(&t, row);
                    let key = zone_key(&zone);
                    let dirty = t.idle_prompt_input_dirty;
                    // Run the original observers on the same physical rows,
                    // then restore their inputs before testing the fast path.
                    let mut geometry = geometry_refs(&mut t);
                    let before = geometry.snapshot();
                    geometry.idle(ctx, key, dirty, start..end, nonblank);
                    let after_idle = geometry.snapshot();
                    geometry.echo(ctx, key, start..end);
                    let after_echo = geometry.snapshot();
                    geometry.restore(before);

                    let epoch = t.native_owner_epoch.unwrap();
                    idle(&mut t, start, end, nonblank);
                    assert_eq!(t.native_owner_epoch, Some(epoch + 1));
                    assert_eq!(
                        geometry_refs(&mut t).snapshot(),
                        after_idle,
                        "{zone:?} flags={flags}"
                    );
                    echo(&mut t, start, end);
                    assert_eq!(t.native_owner_epoch, Some(epoch + 2));
                    assert_eq!(
                        geometry_refs(&mut t).snapshot(),
                        after_echo,
                        "{zone:?} flags={flags}"
                    );
                }
            }
        }
    }

    #[test]
    fn native_geometry_skipped_observers_still_retire_exhausted_epochs() {
        let mut t = TerminalState::new(80, 4);
        for epoch in [None, Some(u64::MAX)] {
            t.native_owner_epoch = epoch;
            idle(&mut t, 0, 2, true);
            assert_eq!(t.native_owner_epoch, None);
            t.native_owner_epoch = epoch;
            echo(&mut t, 0, 2);
            assert_eq!(t.native_owner_epoch, None);
        }
    }
}
