use camino::{Utf8Path, Utf8PathBuf};

use crate::session::{CanonicalSessionRead, CanonicalTurnPage, SessionRecord};
use crate::tui::state::{AppState, RunStatus};

use super::models::DesktopSessionDetail;
use super::query::{
    build_session_detail, build_session_detail_from_app_state_with_session,
    build_session_detail_with_roots,
    transcript_rows_from_turn_items_with_context_and_elapsed_and_roots,
    turn_work_summary_stable_identity,
};

#[derive(Debug, Clone)]
pub struct OpenSessionView {
    read: CanonicalSessionRead,
    stored_detail: DesktopSessionDetail,
    file_change_storage_root: Option<Utf8PathBuf>,
    file_change_display_root: Option<Utf8PathBuf>,
}

impl OpenSessionView {
    pub fn from_loaded(read: &CanonicalSessionRead) -> Self {
        let stored_detail = build_session_detail(read, None);
        Self {
            read: read.clone(),
            stored_detail,
            file_change_storage_root: None,
            file_change_display_root: None,
        }
    }

    pub fn from_loaded_with_roots(
        read: &CanonicalSessionRead,
        storage_root: &Utf8Path,
        display_root: &Utf8Path,
    ) -> Self {
        let stored_detail =
            build_session_detail_with_roots(read, None, Some(storage_root), Some(display_root));
        Self {
            read: read.clone(),
            stored_detail,
            file_change_storage_root: Some(storage_root.to_path_buf()),
            file_change_display_root: Some(display_root.to_path_buf()),
        }
    }

    pub fn session(&self) -> &SessionRecord {
        &self.read.session
    }

    pub fn has_sent_request(&self) -> bool {
        self.read.session_token_usage.model_request_count > 0
    }

    pub fn latest_main_request(
        &self,
    ) -> Option<&crate::context::context_window::MainRequestTokens> {
        self.read.latest_main_request.as_ref()
    }

    pub fn session_id(&self) -> crate::session::SessionId {
        self.read.session.id
    }

    pub fn turn_items(&self) -> &[crate::protocol::TurnItem] {
        &self.read.turns.items
    }

    pub fn loaded_turn_end(&self) -> usize {
        self.read
            .turns
            .offset
            .saturating_add(self.read.turns.items.len())
    }

    pub fn active_turn_id(&self) -> Option<crate::protocol::TurnId> {
        self.read.active_turn_id
    }

    pub fn turn_progress(&self) -> Option<&crate::session::model::CanonicalTurnProgress> {
        self.read.turn_progress.as_ref().filter(|progress| {
            Some(progress.turn_id) == self.read.active_turn_id.or(self.read.latest_turn_id)
        })
    }

    pub fn latest_turn_id(&self) -> Option<crate::protocol::TurnId> {
        self.read.latest_turn_id
    }

    pub fn admission_revision(&self) -> u64 {
        self.read.admission_revision
    }

    pub fn active_turn_expectation(&self) -> crate::session::ActiveTurnExpectation {
        self.read.active_turn_id.map_or(
            crate::session::ActiveTurnExpectation::Idle {
                latest_turn_id: self.read.latest_turn_id,
                revision: self.read.admission_revision,
            },
            |turn_id| crate::session::ActiveTurnExpectation::Turn {
                turn_id,
                revision: self.read.admission_revision,
            },
        )
    }

    pub fn pending_turn_inputs(&self) -> &[crate::session::PendingTurnInputProjection] {
        &self.read.pending_turn_inputs
    }

    pub fn replace_session_record(&mut self, session: SessionRecord) -> bool {
        if self.session_id() != session.id {
            return false;
        }
        self.read.session = session.clone();
        self.read.history.session = session.clone();
        self.read.turns.session = session;
        self.stored_detail = build_session_detail_with_roots(
            &self.read,
            None,
            self.file_change_storage_root.as_deref(),
            self.file_change_display_root.as_deref(),
        );
        true
    }

    pub fn merge_contiguous(&mut self, incoming: &CanonicalSessionRead) -> bool {
        if self.session_id() != incoming.session.id
            || incoming.session.id != incoming.turns.session.id
        {
            return false;
        }
        let Some(turns) = merge_contiguous_turn_pages(&self.read.turns, &incoming.turns) else {
            return false;
        };
        let mut read = if canonical_metadata_is_newer(&self.read, incoming) {
            incoming.clone()
        } else {
            self.read.clone()
        };
        let mut turn_elapsed_ms = self.read.turn_elapsed_ms.clone();
        turn_elapsed_ms.extend(
            incoming
                .turn_elapsed_ms
                .iter()
                .map(|(turn_id, elapsed_ms)| (*turn_id, *elapsed_ms)),
        );
        read.turns = turns;
        read.turns.session = read.session.clone();
        read.turn_elapsed_ms = turn_elapsed_ms;
        // Queue and usage belong to the selected metadata snapshot. An older
        // history page may extend the transcript without restoring discarded input.
        self.stored_detail = build_session_detail_with_roots(
            &read,
            None,
            self.file_change_storage_root.as_deref(),
            self.file_change_display_root.as_deref(),
        );
        self.read = read;
        true
    }

    pub fn refresh_metadata_preserving_loaded_history(
        &mut self,
        incoming: &CanonicalSessionRead,
    ) -> bool {
        if self.session_id() != incoming.session.id
            || incoming.session.id != incoming.turns.session.id
        {
            return false;
        }
        if self.read.admission_revision > incoming.admission_revision
            || (self.read.admission_revision == incoming.admission_revision
                && self.read.active_turn_id.is_some()
                && self.read.active_turn_id == incoming.active_turn_id
                && self.read.active_turn_sequence_no > incoming.active_turn_sequence_no)
        {
            return true;
        }
        self.read.session = incoming.session.clone();
        self.read.history = incoming.history.clone();
        self.read.pending_turn_inputs = incoming.pending_turn_inputs.clone();
        self.read.latest_turn_id = incoming.latest_turn_id;
        self.read.active_turn_id = incoming.active_turn_id;
        self.read.active_turn_sequence_no = incoming.active_turn_sequence_no;
        self.read.turn_progress = incoming.turn_progress.clone();
        self.read.admission_revision = incoming.admission_revision;
        self.read.turn_elapsed_ms.extend(
            incoming
                .turn_elapsed_ms
                .iter()
                .map(|(turn_id, elapsed_ms)| (*turn_id, *elapsed_ms)),
        );
        self.read.latest_main_request = incoming.latest_main_request.clone();
        self.read.session_token_usage = incoming.session_token_usage.clone();
        self.read.turns.session = incoming.turns.session.clone();
        self.read.turns.limit = self.read.turns.limit.max(incoming.turns.limit);
        self.read.turns.total = self.read.turns.total.max(incoming.turns.total);
        self.read.turns.has_more = self.loaded_turn_end() < self.read.turns.total;
        self.stored_detail = build_session_detail_with_roots(
            &self.read,
            None,
            self.file_change_storage_root.as_deref(),
            self.file_change_display_root.as_deref(),
        );
        true
    }

    pub fn live_detail(
        &self,
        app_state: &AppState,
        fallback_snapshot_detail: Option<&DesktopSessionDetail>,
    ) -> DesktopSessionDetail {
        let mut detail =
            build_session_detail_from_app_state_with_session(app_state, Some(&self.read.session));
        let live_work_summary_turn_id = if app_state.current_session_id != Some(self.session_id()) {
            None
        } else if matches!(app_state.run_status, RunStatus::Running) {
            self.read.active_turn_id
        } else {
            app_state
                .last_summary
                .as_ref()
                .filter(|summary| summary.session_id() == self.session_id())
                .map(crate::session::RunSummary::turn_id)
        };
        if let Some(turn_id) = live_work_summary_turn_id
            && let Some(row) = detail
                .transcript_rows
                .iter_mut()
                .rev()
                .find(|row| is_work_summary_kind(row.row_kind))
        {
            row.stable_history_identity = Some(turn_work_summary_stable_identity(turn_id));
            // The live renderer may still have only the first answer. The
            // committed marker belongs to this segment, never to a later steer.
            if row.row_kind == super::models::DesktopTranscriptRowKind::WorkSummaryRunning
                && self
                    .stored_detail
                    .transcript_rows
                    .iter()
                    .rev()
                    .any(|saved| {
                        saved.row_kind == row.row_kind
                            && saved.stable_history_identity == row.stable_history_identity
                            && saved.title == super::query::REVIEW_TITLE
                    })
            {
                row.title = super::query::REVIEW_TITLE.into();
            }
        }
        if matches!(app_state.run_status, RunStatus::Running) {
            detail.transcript_rows = merge_canonical_prefix_with_live_suffix(
                self.canonical_prefix_rows(),
                detail.transcript_rows,
            );
            detail.thread_empty = detail.transcript_rows.is_empty();
            detail.transcript_text = transcript_text_from_rows(&detail.transcript_rows);
        }
        if !matches!(app_state.run_status, RunStatus::Running)
            && stored_lifecycle_matches_live(self.read.session.status, app_state.run_status)
            && stored_transcript_covers_live_conversation(
                &self.stored_detail,
                &detail,
                &self.read.turns.items,
            )
        {
            detail.thread_empty = self.stored_detail.thread_empty;
            detail.transcript_text = self.stored_detail.transcript_text.clone();
            detail.transcript_rows = self.stored_detail.transcript_rows.clone();
        }
        detail.turn_page_offset = self.stored_detail.turn_page_offset;
        detail.turn_page_limit = self.stored_detail.turn_page_limit;
        detail.turn_page_total = self.stored_detail.turn_page_total;
        detail.turn_page_has_more = self.stored_detail.turn_page_has_more;
        detail.session_usage_label = self.stored_detail.session_usage_label.clone();
        detail.session_usage_title = self.stored_detail.session_usage_title.clone();
        detail.session_usage_state = self.stored_detail.session_usage_state.clone();
        if detail.artifacts.is_empty() {
            let fallback = fallback_snapshot_detail.unwrap_or(&self.stored_detail);
            detail.artifacts = fallback.artifacts.clone();
            detail.file_changes = fallback.file_changes.clone();
            detail.file_change_summary_text = fallback.file_change_summary_text.clone();
            detail.artifact_preview_text = fallback.artifact_preview_text.clone();
        }
        detail.artifact_preview_available = !detail.artifacts.is_empty();
        detail
    }

    fn canonical_prefix_rows(&self) -> Vec<super::models::DesktopTranscriptRow> {
        let Some(active_turn_id) = self.read.active_turn_id else {
            return self.stored_detail.transcript_rows.clone();
        };
        let (prior_items, active_items): (Vec<_>, Vec<_>) = self
            .read
            .turns
            .items
            .iter()
            .cloned()
            .partition(|item| item.turn_id != active_turn_id);
        let mut rows = transcript_rows_from_turn_items_with_context_and_elapsed_and_roots(
            &self.read.session,
            &prior_items,
            &self.read.turn_elapsed_ms,
            self.file_change_storage_root.as_deref(),
            self.file_change_display_root.as_deref(),
        );
        rows.extend(
            transcript_rows_from_turn_items_with_context_and_elapsed_and_roots(
                &self.read.session,
                &active_items,
                &self.read.turn_elapsed_ms,
                self.file_change_storage_root.as_deref(),
                self.file_change_display_root.as_deref(),
            )
            .into_iter()
            .filter(|row| {
                matches!(
                    row.row_kind,
                    super::models::DesktopTranscriptRowKind::User
                        | super::models::DesktopTranscriptRowKind::SubAgentStarted
                        | super::models::DesktopTranscriptRowKind::SubAgentUpdated
                        | super::models::DesktopTranscriptRowKind::SubAgentInterrupted
                )
            }),
        );
        rows
    }

    pub fn stored_detail(&self) -> &DesktopSessionDetail {
        &self.stored_detail
    }
}

fn merge_canonical_prefix_with_live_suffix(
    mut prefix: Vec<super::models::DesktopTranscriptRow>,
    live: Vec<super::models::DesktopTranscriptRow>,
) -> Vec<super::models::DesktopTranscriptRow> {
    use super::models::DesktopTranscriptRowKind::{Assistant, EmptyPlaceholder, Error};

    prefix.retain(|row| row.row_kind != EmptyPlaceholder);
    let expected = canonical_conversation_rows_with_indices(&prefix)
        .into_iter()
        .map(|(kind, body, _)| (kind, body))
        .collect::<Vec<_>>();
    let suffix_start =
        canonical_suffix_boundary(&expected, &live).map_or(0, |index| index.saturating_add(1));

    let current_work_summary = live
        .iter()
        .rev()
        .find(|row| is_work_summary_kind(row.row_kind))
        .cloned();
    let mut suffix = live
        .into_iter()
        .skip(suffix_start)
        .filter(|row| !is_work_summary_kind(row.row_kind))
        .collect::<Vec<_>>();
    if let Some(work_summary) = current_work_summary {
        let insert_at = suffix
            .iter()
            .position(|row| matches!(row.row_kind, Assistant | Error))
            .unwrap_or(suffix.len());
        suffix.insert(insert_at, work_summary);
    }
    prefix.extend(suffix);
    prefix
}

fn canonical_suffix_boundary(
    expected: &[(super::models::DesktopTranscriptRowKind, String)],
    live: &[super::models::DesktopTranscriptRow],
) -> Option<usize> {
    use super::models::DesktopTranscriptRowKind::{Assistant, Error, User};

    let live_primary = live
        .iter()
        .enumerate()
        .filter(|(_, row)| matches!(row.row_kind, User | Assistant | Error))
        .collect::<Vec<_>>();
    let mut best_partial: Option<(usize, usize)> = None;
    for expected_start in 0..expected.len() {
        let mut expected_index = expected_start;
        let mut boundary = None;
        let mut invalid = false;
        for (live_index, row) in &live_primary {
            if let Some(matched) =
                canonical_conversation_match(expected, expected_index, row.row_kind, &row.body, &[])
            {
                expected_index = matched + 1;
                boundary = Some(*live_index);
                if expected_index == expected.len() {
                    break;
                }
            } else {
                // Unknown live content is not an overlap. Preserve the remaining
                // suffix, including streaming text, instead of skipping it to
                // find a later matching user row.
                invalid = row.row_kind != Assistant;
                break;
            }
        }
        if !invalid && expected_index == expected.len() {
            return boundary;
        }
        // A canonical refresh can move a queued steer into history before the
        // live renderer has any corresponding local row. In that case the
        // live conversation is a prefix of the now-newer canonical sequence.
        // Keep only the live suffix after the matched boundary; otherwise the
        // already canonical user rows would be appended a second time.
        if !invalid
            && expected_index > expected_start
            && let Some(boundary) = boundary
        {
            let matched = expected_index - expected_start;
            if best_partial.is_none_or(|(best, _)| matched > best) {
                best_partial = Some((matched, boundary));
            }
        }
    }
    best_partial.map(|(_, boundary)| boundary)
}

fn primary_conversation_rows_from_rows(
    transcript_rows: &[super::models::DesktopTranscriptRow],
) -> Vec<(super::models::DesktopTranscriptRowKind, String)> {
    primary_conversation_rows_with_indices(transcript_rows)
        .into_iter()
        .map(|(kind, body, _)| (kind, body))
        .collect()
}

fn primary_conversation_rows_with_indices(
    transcript_rows: &[super::models::DesktopTranscriptRow],
) -> Vec<(super::models::DesktopTranscriptRowKind, String, usize)> {
    use super::models::DesktopTranscriptRowKind::{Assistant, Error, User};

    let mut rows = Vec::new();
    let mut user: Option<(String, usize)> = None;
    let mut errors: Vec<(String, usize)> = Vec::new();
    let mut final_assistant: Option<(String, usize)> = None;
    let flush = |rows: &mut Vec<_>,
                 user: &mut Option<(String, usize)>,
                 errors: &mut Vec<(String, usize)>,
                 final_assistant: &mut Option<(String, usize)>| {
        if let Some((body, index)) = user.take() {
            rows.push((User, body, index));
        }
        rows.extend(errors.drain(..).map(|(body, index)| (Error, body, index)));
        if let Some((body, index)) = final_assistant.take() {
            rows.push((Assistant, body, index));
        }
    };

    for (index, row) in transcript_rows.iter().enumerate() {
        match row.row_kind {
            User => {
                flush(&mut rows, &mut user, &mut errors, &mut final_assistant);
                user = Some((row.body.clone(), index));
            }
            Assistant if !row.body.trim().is_empty() => {
                final_assistant = Some((row.body.clone(), index));
            }
            Error => errors.push((row.body.clone(), index)),
            _ => {}
        }
    }
    flush(&mut rows, &mut user, &mut errors, &mut final_assistant);
    rows
}

/// Stored rows are already folded, so every answer in them stays on screen.
/// A turn has more than one after formal verification asked for a supplement.
fn canonical_conversation_rows_with_indices(
    transcript_rows: &[super::models::DesktopTranscriptRow],
) -> Vec<(super::models::DesktopTranscriptRowKind, String, usize)> {
    use super::models::DesktopTranscriptRowKind::Assistant;
    let mut rows = primary_conversation_rows_with_indices(transcript_rows);
    let finals = rows.iter().map(|(_, _, index)| *index).collect::<Vec<_>>();
    for (index, row) in transcript_rows.iter().enumerate() {
        if row.row_kind != Assistant || row.body.trim().is_empty() || finals.contains(&index) {
            continue;
        }
        let at = rows
            .iter()
            .position(|(kind, _, final_index)| *kind == Assistant && *final_index > index)
            .unwrap_or(rows.len());
        rows.insert(at, (Assistant, row.body.clone(), index));
    }
    rows
}

fn is_work_summary_kind(kind: super::models::DesktopTranscriptRowKind) -> bool {
    use super::models::DesktopTranscriptRowKind::{
        WorkSummaryCancelled, WorkSummaryCompleted, WorkSummaryFailed, WorkSummaryIncomplete,
        WorkSummaryRunning,
    };
    matches!(
        kind,
        WorkSummaryRunning
            | super::models::DesktopTranscriptRowKind::WorkSummarySegment
            | WorkSummaryIncomplete
            | WorkSummaryCompleted
            | WorkSummaryFailed
            | WorkSummaryCancelled
    )
}

fn transcript_text_from_rows(rows: &[super::models::DesktopTranscriptRow]) -> String {
    rows.iter()
        .map(|row| {
            if row.body.trim().is_empty() {
                row.title.clone()
            } else {
                format!("{}\n{}", row.title, row.body.trim())
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn stored_transcript_covers_live_conversation(
    stored: &DesktopSessionDetail,
    live: &DesktopSessionDetail,
    items: &[crate::protocol::TurnItem],
) -> bool {
    let (stored_rows, indices): (Vec<_>, Vec<_>) =
        canonical_conversation_rows_with_indices(&stored.transcript_rows)
            .into_iter()
            .map(|(kind, body, index)| ((kind, body), index))
            .unzip();
    let live_rows = primary_conversation_rows(live);
    if stored_rows.ends_with(&live_rows) {
        return true;
    }
    if live_rows.is_empty() || live_rows.len() > stored_rows.len() {
        return false;
    }

    // The live renderer can miss a delivered steer, just as it can miss a final
    // answer or a tool error. Never skip an ordinary user request or queued input.
    let delivered = items
        .iter()
        .filter_map(|item| {
            if matches!(
                item.payload,
                crate::protocol::TurnItemPayload::SteerMessage { .. }
            ) {
                item.source_item_id.map(|id| id.to_string())
            } else {
                None
            }
        })
        .collect::<std::collections::HashSet<_>>();
    let steers: Vec<_> = indices
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let row = &stored.transcript_rows[*row];
            if row.row_kind != super::models::DesktopTranscriptRowKind::User {
                return None;
            }
            let source = row.stable_history_identity.as_ref()?;
            delivered.contains(source).then_some(index)
        })
        .collect();
    canonical_suffix_covers_live_conversation(&stored_rows, &live_rows, &steers)
}

fn canonical_suffix_covers_live_conversation(
    stored: &[(super::models::DesktopTranscriptRowKind, String)],
    live: &[(super::models::DesktopTranscriptRowKind, String)],
    steers: &[usize],
) -> bool {
    for suffix_start in 0..stored.len() {
        let mut stored_index = suffix_start;
        let mut valid = true;
        for (kind, body) in live {
            if let Some(matched) =
                canonical_conversation_match(stored, stored_index, *kind, body, steers)
            {
                stored_index = matched + 1;
            } else {
                valid = false;
                break;
            }
        }
        if valid
            && stored[stored_index..]
                .iter()
                .enumerate()
                .all(|(offset, row)| {
                    canonical_row_may_be_missing_live(row.0)
                        || steers.contains(&(stored_index + offset))
                })
        {
            return true;
        }
    }
    false
}

/// Ordered overlap shared by active and terminal projection. Canonical assistant
/// and error delivery may precede live rendering, but a user boundary may not be
/// skipped and unmatched live content is never treated as already stored.
fn canonical_conversation_match(
    stored: &[(super::models::DesktopTranscriptRowKind, String)],
    start: usize,
    live_kind: super::models::DesktopTranscriptRowKind,
    live_body: &str,
    steers: &[usize],
) -> Option<usize> {
    use super::models::DesktopTranscriptRowKind::Assistant;
    for (index, (kind, body)) in stored.iter().enumerate().skip(start) {
        if *kind == live_kind
            && (body == live_body
                || (*kind == Assistant && !live_body.is_empty() && body.starts_with(live_body)))
        {
            return Some(index);
        }
        if !canonical_row_may_be_missing_live(*kind) && !steers.contains(&index) {
            return None;
        }
    }
    None
}

fn canonical_row_may_be_missing_live(kind: super::models::DesktopTranscriptRowKind) -> bool {
    use super::models::DesktopTranscriptRowKind::{Assistant, Error};
    matches!(kind, Assistant | Error)
}

fn stored_lifecycle_matches_live(stored: crate::session::SessionStatus, live: RunStatus) -> bool {
    matches!(
        (stored, live),
        (crate::session::SessionStatus::Idle, RunStatus::Idle)
            | (crate::session::SessionStatus::Running, RunStatus::Running)
            | (
                crate::session::SessionStatus::Completed,
                RunStatus::Completed
            )
            | (
                crate::session::SessionStatus::Cancelled,
                RunStatus::Cancelled
            )
            | (crate::session::SessionStatus::Failed, RunStatus::Failed)
    )
}

fn primary_conversation_rows(
    detail: &DesktopSessionDetail,
) -> Vec<(super::models::DesktopTranscriptRowKind, String)> {
    primary_conversation_rows_from_rows(&detail.transcript_rows)
}

fn merge_contiguous_turn_pages(
    existing: &CanonicalTurnPage,
    incoming: &CanonicalTurnPage,
) -> Option<CanonicalTurnPage> {
    if existing.session.id != incoming.session.id {
        return None;
    }
    let existing_end = existing.offset.checked_add(existing.items.len())?;
    let incoming_end = incoming.offset.checked_add(incoming.items.len())?;
    if incoming.offset > existing_end || existing.offset > incoming_end {
        return None;
    }

    let overlap_start = existing.offset.max(incoming.offset);
    let overlap_end = existing_end.min(incoming_end);
    for position in overlap_start..overlap_end {
        let existing_item = &existing.items[position - existing.offset];
        let incoming_item = &incoming.items[position - incoming.offset];
        if existing_item.id != incoming_item.id {
            return None;
        }
    }

    let merged_offset = existing.offset.min(incoming.offset);
    let merged_end = existing_end.max(incoming_end);
    let mut merged = vec![None; merged_end.saturating_sub(merged_offset)];
    for (index, item) in existing.items.iter().cloned().enumerate() {
        merged[existing.offset - merged_offset + index] = Some(item);
    }
    for (index, item) in incoming.items.iter().cloned().enumerate() {
        merged[incoming.offset - merged_offset + index] = Some(item);
    }
    let items = merged.into_iter().collect::<Option<Vec<_>>>()?;
    let total = existing.total.max(incoming.total).max(merged_end);
    Some(CanonicalTurnPage {
        session: incoming.session.clone(),
        offset: merged_offset,
        limit: existing.limit.max(incoming.limit),
        total,
        has_more: merged_end < total,
        items,
    })
}

fn canonical_metadata_is_newer(
    existing: &CanonicalSessionRead,
    incoming: &CanonicalSessionRead,
) -> bool {
    if incoming.admission_revision != existing.admission_revision {
        return incoming.admission_revision > existing.admission_revision;
    }
    if incoming.active_turn_id.is_some()
        && incoming.active_turn_id == existing.active_turn_id
        && incoming.active_turn_sequence_no != existing.active_turn_sequence_no
    {
        return incoming.active_turn_sequence_no > existing.active_turn_sequence_no;
    }
    if incoming.session.updated_at_ms != existing.session.updated_at_ms {
        return incoming.session.updated_at_ms > existing.session.updated_at_ms;
    }
    session_status_rank(incoming.session.status) >= session_status_rank(existing.session.status)
}

const fn session_status_rank(status: crate::session::SessionStatus) -> u8 {
    match status {
        crate::session::SessionStatus::Idle => 0,
        crate::session::SessionStatus::Running => 1,
        crate::session::SessionStatus::Completed
        | crate::session::SessionStatus::Cancelled
        | crate::session::SessionStatus::Failed => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::models::{
        DesktopArtifactRow, DesktopTranscriptRow, DesktopTranscriptRowKind,
    };
    use crate::protocol::{
        HistoryItemId, TurnId, TurnItem, TurnItemId, TurnItemPayload, TurnTerminalOutcome,
    };
    use crate::session::{
        CanonicalHistoryPage, CanonicalTurnPage, PendingTurnInputProjection, ProjectId, SessionId,
        SessionStatus,
    };
    use crate::tui::state::{TranscriptEntry, TranscriptKind};

    fn session() -> SessionRecord {
        SessionRecord {
            id: SessionId::new(),
            project_id: ProjectId::new(),
            title: "session".to_string(),
            status: SessionStatus::Completed,
            cwd: "C:/workspace".into(),
            model: "model".to_string(),
            base_url: "http://127.0.0.1:1234".to_string(),
            access_mode: crate::config::AccessMode::AutoReview,
            model_parameters: Default::default(),
            provider_connection: None,
            formal_verification: false,
            session_settings_revision: 0,
            created_at_ms: 1,
            updated_at_ms: 2,
            completed_at_ms: Some(2),
        }
    }

    fn canonical_read(
        session: &SessionRecord,
        offset: usize,
        limit: usize,
        total: usize,
        items: Vec<TurnItem>,
    ) -> CanonicalSessionRead {
        CanonicalSessionRead {
            session: session.clone(),
            history: CanonicalHistoryPage {
                session: session.clone(),
                offset: 0,
                limit: 0,
                total: 0,
                has_more: false,
                items: Vec::new(),
            },
            turns: CanonicalTurnPage {
                session: session.clone(),
                offset,
                limit,
                total,
                has_more: offset.saturating_add(items.len()) < total,
                items,
            },
            pending_turn_inputs: Vec::new(),
            turn_elapsed_ms: Default::default(),
            latest_main_request: None,
            session_token_usage: Default::default(),
            turn_progress: None,
            latest_turn_id: None,
            active_turn_id: None,
            active_turn_sequence_no: None,
            admission_revision: 0,
        }
    }

    fn turn_item(
        session_id: SessionId,
        turn_id: TurnId,
        sequence_no: i64,
        payload: TurnItemPayload,
    ) -> TurnItem {
        TurnItem {
            id: TurnItemId::new(),
            session_id,
            turn_id,
            source_item_id: None,
            sequence_no,
            payload,
        }
    }

    fn pending_input(id: HistoryItemId, turn_id: TurnId, text: &str) -> PendingTurnInputProjection {
        PendingTurnInputProjection {
            id,
            turn_id,
            text: text.to_string(),
            image_count: 0,
            accepted_at_ms: 10,
            client_user_message_id: None,
        }
    }

    #[test]
    fn restart_snapshot_projects_pending_input_without_adding_it_to_transcript() {
        let mut session = session();
        session.status = SessionStatus::Running;
        session.completed_at_ms = None;
        let turn_id = TurnId::new();
        let first_id = HistoryItemId::new();
        let second_id = HistoryItemId::new();
        let mut read = canonical_read(&session, 0, 50, 0, Vec::new());
        read.active_turn_id = Some(turn_id);
        read.pending_turn_inputs = vec![
            pending_input(first_id, turn_id, "identical"),
            pending_input(second_id, turn_id, "identical"),
        ];

        let view = OpenSessionView::from_loaded(&read);

        assert_eq!(
            view.pending_turn_inputs()
                .iter()
                .map(|input| input.id)
                .collect::<Vec<_>>(),
            vec![first_id, second_id]
        );
        assert!(
            !view.stored_detail().transcript_text.contains("identical"),
            "pending queue input is not canonical transcript/export content"
        );
        assert!(
            !crate::session::canonical_session_read_to_markdown(&read).contains("identical"),
            "Markdown export is derived from canonical history, not the pending queue"
        );
    }

    #[test]
    fn delivered_pending_input_moves_once_to_transcript_with_the_same_history_identity() {
        let mut session = session();
        session.status = SessionStatus::Running;
        session.completed_at_ms = None;
        let turn_id = TurnId::new();
        let input_id = HistoryItemId::new();
        let mut queued = canonical_read(&session, 0, 50, 0, Vec::new());
        queued.active_turn_id = Some(turn_id);
        queued.pending_turn_inputs = vec![pending_input(input_id, turn_id, "deliver me")];
        let mut view = OpenSessionView::from_loaded(&queued);

        let mut delivered = canonical_read(
            &session,
            0,
            50,
            1,
            vec![TurnItem {
                id: TurnItemId::new(),
                session_id: session.id,
                turn_id,
                source_item_id: Some(input_id),
                sequence_no: 1,
                payload: TurnItemPayload::SteerMessage {
                    text: "deliver me".to_string(),
                },
            }],
        );
        delivered.active_turn_id = Some(turn_id);

        assert!(view.merge_contiguous(&delivered));
        assert!(view.pending_turn_inputs().is_empty());
        let rows = &view.stored_detail().transcript_rows;
        assert_eq!(
            rows.iter().filter(|row| row.body == "deliver me").count(),
            1
        );
        let expected_identity = input_id.to_string();
        assert_eq!(
            rows.iter()
                .find(|row| row.body == "deliver me")
                .and_then(|row| row.stable_history_identity.as_deref()),
            Some(expected_identity.as_str())
        );
    }

    #[test]
    fn canonical_session_usage_refreshes_and_survives_live_projection() {
        let session = session();
        let mut initial = canonical_read(&session, 0, 50, 0, Vec::new());
        initial.session_token_usage = crate::session::CanonicalSessionTokenUsage {
            terminal_turn_count: 1,
            measured_turn_count: 1,
            reasoning_measured_turn_count: 1,
            model_request_count: 1,
            reported_request_count: 1,
            reasoning_reported_request_count: 1,
            unrecorded_turn_count: 0,
            prompt_tokens: 80,
            completion_tokens: 20,
            total_tokens: 100,
            reasoning_tokens: Some(5),
        };
        let mut view = OpenSessionView::from_loaded(&initial);
        let mut incoming = canonical_read(&session, 0, 50, 0, Vec::new());
        incoming.session_token_usage = crate::session::CanonicalSessionTokenUsage {
            terminal_turn_count: 2,
            measured_turn_count: 2,
            reasoning_measured_turn_count: 2,
            model_request_count: 2,
            reported_request_count: 2,
            reasoning_reported_request_count: 2,
            unrecorded_turn_count: 0,
            prompt_tokens: 200,
            completion_tokens: 50,
            total_tokens: 250,
            reasoning_tokens: Some(15),
        };

        assert!(view.merge_contiguous(&incoming));
        assert_eq!(view.read.session_token_usage.total_tokens, 250);
        assert_eq!(view.stored_detail().session_usage_state, "complete");
        assert_eq!(
            view.stored_detail().session_usage_label,
            "このチャットの累計: 250 トークン"
        );

        let live = view.live_detail(&AppState::default(), None);
        assert_eq!(live.session_usage_state, "complete");
        assert_eq!(live.session_usage_label, "このチャットの累計: 250 トークン");
    }

    fn transcript_row(
        row_kind: DesktopTranscriptRowKind,
        title: &str,
        body: &str,
    ) -> DesktopTranscriptRow {
        DesktopTranscriptRow {
            row_kind,
            stable_history_identity: None,
            step: String::new(),
            title: title.to_string(),
            body: body.to_string(),
            file_changes: Vec::new(),
        }
    }

    #[test]
    fn stored_report_and_supplement_replace_a_live_view_missing_either() {
        use DesktopTranscriptRowKind::{Assistant, User};
        let detail = |answers: &[&str]| {
            let mut detail =
                build_session_detail_from_app_state_with_session(&AppState::default(), None);
            detail.transcript_rows = vec![transcript_row(User, "依頼", "check")];
            detail.transcript_rows.extend(
                answers
                    .iter()
                    .map(|body| transcript_row(Assistant, "応答", body)),
            );
            detail
        };
        let stored = detail(&["report", "short reply"]);
        for live in [
            &["report"][..],
            &["short reply"],
            &["report", "short reply"],
        ] {
            assert!(stored_transcript_covers_live_conversation(
                &stored,
                &detail(live),
                &[]
            ));
        }
        assert!(!stored_transcript_covers_live_conversation(
            &stored,
            &detail(&["report", "newer live answer"]),
            &[]
        ));

        let next = transcript_row(User, "依頼", "next");
        let mut live = stored.transcript_rows.clone();
        live.push(next.clone());
        let merged = merge_canonical_prefix_with_live_suffix(stored.transcript_rows, live);
        let bodies = merged.iter().map(|row| &*row.body).collect::<Vec<_>>();
        assert_eq!(bodies, ["check", "report", "short reply", "next"]);
    }

    #[test]
    fn artifact_fallback_does_not_replace_a_fresh_live_transcript() {
        let session = session();
        let mut stored_detail =
            build_session_detail_from_app_state_with_session(&AppState::default(), Some(&session));
        stored_detail.transcript_text = "stale transcript".to_string();
        stored_detail.transcript_rows = vec![DesktopTranscriptRow {
            row_kind: DesktopTranscriptRowKind::FileChanges,
            stable_history_identity: None,
            step: "1".to_string(),
            title: "old changes".to_string(),
            body: "stale transcript".to_string(),
            file_changes: Vec::new(),
        }];
        stored_detail.artifacts = vec![DesktopArtifactRow {
            label: "result.txt".to_string(),
            path: "result.txt".to_string(),
            kind: "file".to_string(),
            action: "update".to_string(),
        }];
        let view = OpenSessionView {
            read: canonical_read(&session, 0, 0, 0, Vec::new()),
            stored_detail,
            file_change_storage_root: None,
            file_change_display_root: None,
        };
        let mut live = AppState::default();
        live.transcript_entries = vec![TranscriptEntry {
            kind: TranscriptKind::Assistant,
            title: "Assistant".to_string(),
            body: "fresh terminal answer".to_string(),
            response_id: None,
            tool_call_id: None,
        }];

        let detail = view.live_detail(&live, None);

        assert!(detail.transcript_text.contains("fresh terminal answer"));
        assert!(!detail.transcript_text.contains("stale transcript"));
        assert!(detail.artifact_preview_available);
        assert_eq!(detail.artifacts.len(), 1);
    }

    #[test]
    fn running_detail_keeps_the_canonical_previous_turn_and_adds_only_the_live_suffix() {
        let session = session();
        let mut stored_detail =
            build_session_detail_from_app_state_with_session(&AppState::default(), Some(&session));
        stored_detail.thread_empty = false;
        stored_detail.transcript_rows = vec![
            transcript_row(
                DesktopTranscriptRowKind::User,
                "ユーザー依頼",
                "first request",
            ),
            transcript_row(
                DesktopTranscriptRowKind::SubAgentStarted,
                "/root/first_agent",
                "",
            ),
            transcript_row(
                DesktopTranscriptRowKind::SubAgentUpdated,
                "/root/first_agent",
                "done",
            ),
            transcript_row(
                DesktopTranscriptRowKind::WorkSummaryCompleted,
                "first history",
                "first work",
            ),
            transcript_row(DesktopTranscriptRowKind::Assistant, "応答", "first final"),
        ];
        let view = OpenSessionView {
            read: canonical_read(&session, 0, 0, 0, Vec::new()),
            stored_detail,
            file_change_storage_root: None,
            file_change_display_root: None,
        };
        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Running;
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "first request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "first final".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "second request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "second progress".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];

        let detail = view.live_detail(&live, None);
        let kinds = detail
            .transcript_rows
            .iter()
            .map(|row| row.row_kind)
            .collect::<Vec<_>>();
        assert_eq!(
            kinds
                .iter()
                .filter(|kind| **kind == DesktopTranscriptRowKind::WorkSummaryCompleted)
                .count(),
            1
        );
        assert_eq!(
            kinds
                .iter()
                .filter(|kind| **kind == DesktopTranscriptRowKind::WorkSummaryRunning)
                .count(),
            1
        );
        assert!(kinds.contains(&DesktopTranscriptRowKind::SubAgentStarted));
        let first_final = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "first final")
            .expect("stored final");
        let second_user = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "second request")
            .expect("live user");
        assert!(first_final < second_user);
    }

    #[test]
    fn a_committed_review_is_visible_before_the_live_event_reaches_the_renderer() {
        let mut session = session();
        session.status = SessionStatus::Running;
        session.completed_at_ms = None;
        let turn = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "依頼".into(),
                },
            ),
            turn_item(
                session.id,
                turn,
                2,
                TurnItemPayload::AgentMessage {
                    text: "報告".into(),
                },
            ),
            turn_item(
                session.id,
                turn,
                3,
                TurnItemPayload::DurableFeedback {
                    feedback: crate::session::DurableRuntimeFeedback::completion_review(),
                },
            ),
        ];
        let mut live = AppState::default();
        live.load_turn_items_with_active_turn(&session, &items[..2], Some(turn), None);
        let mut read = canonical_read(&session, 0, items.len(), items.len(), items);
        read.active_turn_id = Some(turn);
        let detail = OpenSessionView::from_loaded(&read).live_detail(&live, None);
        assert!(
            detail
                .transcript_rows
                .iter()
                .any(|row| row.title == super::super::query::REVIEW_TITLE)
        );
    }

    #[test]
    fn live_work_summary_identity_matches_terminal_canonical_owner() {
        let mut running_session = session();
        running_session.status = SessionStatus::Running;
        running_session.completed_at_ms = None;
        let turn_id = TurnId::new();
        let mut items = vec![
            turn_item(
                running_session.id,
                turn_id,
                1,
                TurnItemPayload::UserMessage {
                    text: "inspect".to_string(),
                },
            ),
            turn_item(
                running_session.id,
                turn_id,
                2,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Shell,
                    status: crate::protocol::ToolLifecycleStatus::Completed,
                    title: "inspect".to_string(),
                    summary: "done".to_string(),
                },
            ),
        ];
        let mut running_read =
            canonical_read(&running_session, 0, items.len(), items.len(), items.clone());
        running_read.active_turn_id = Some(turn_id);
        let mut view = OpenSessionView::from_loaded(&running_read);
        let mut live = AppState::default();
        live.load_turn_items_with_active_turn(&running_session, &items, Some(turn_id), None);

        let running_identity = view
            .live_detail(&live, None)
            .transcript_rows
            .into_iter()
            .find(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryRunning)
            .and_then(|row| row.stable_history_identity)
            .expect("live running work summary identity");
        assert_eq!(running_identity, turn_work_summary_stable_identity(turn_id));

        let terminal = crate::session::DurableTurnTerminal {
            outcome: TurnTerminalOutcome::Completed,
            final_response_id: None,
            tool_call_count: 1,
            failed_tool_count: 0,
            change_count: 0,
            metrics: Default::default(),
        };
        items.push(turn_item(
            running_session.id,
            turn_id,
            3,
            TurnItemPayload::Terminal {
                outcome: terminal.outcome.clone(),
            },
        ));
        let mut completed_session = running_session.clone();
        completed_session.status = SessionStatus::Completed;
        completed_session.updated_at_ms = completed_session.updated_at_ms.saturating_add(1);
        completed_session.completed_at_ms = Some(completed_session.updated_at_ms);
        let completed_read = canonical_read(
            &completed_session,
            0,
            items.len(),
            items.len(),
            items.clone(),
        );
        assert!(view.merge_contiguous(&completed_read));
        live.load_turn_items_with_active_turn(&completed_session, &items, None, None);
        live.apply_run_summary(crate::session::RunSummary::from_terminal(
            completed_session.id,
            turn_id,
            terminal,
        ));

        let completed_identity = view
            .live_detail(&live, None)
            .transcript_rows
            .into_iter()
            .find(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted)
            .and_then(|row| row.stable_history_identity)
            .expect("terminal canonical work summary identity");
        assert_eq!(completed_identity, running_identity);
    }

    #[test]
    fn running_goal_continuation_places_live_work_after_the_canonical_final() {
        let session = session();
        let mut stored_detail =
            build_session_detail_from_app_state_with_session(&AppState::default(), Some(&session));
        stored_detail.thread_empty = false;
        stored_detail.transcript_rows = vec![
            transcript_row(
                DesktopTranscriptRowKind::User,
                "ユーザー依頼",
                "first request",
            ),
            transcript_row(
                DesktopTranscriptRowKind::WorkSummaryCompleted,
                "first history",
                "first work",
            ),
            transcript_row(DesktopTranscriptRowKind::Assistant, "応答", "first final"),
        ];
        let view = OpenSessionView {
            read: canonical_read(&session, 0, 0, 0, Vec::new()),
            stored_detail,
            file_change_storage_root: None,
            file_change_display_root: None,
        };
        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Running;
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "first request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "first final".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "continuation progress".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];

        let detail = view.live_detail(&live, None);
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.body == "first final")
                .count(),
            1
        );
        let first_final = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "first final")
            .expect("stored final");
        let running = detail
            .transcript_rows
            .iter()
            .position(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryRunning)
            .expect("live work summary");
        let continuation = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "continuation progress")
            .expect("live continuation");
        assert!(first_final < running && running < continuation);
    }

    #[test]
    fn active_same_turn_prepend_projects_earlier_agent_history_with_the_live_suffix() {
        let mut session = session();
        session.status = SessionStatus::Running;
        session.completed_at_ms = None;
        let active_turn = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                active_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "active request".to_string(),
                },
            ),
            turn_item(
                session.id,
                active_turn,
                2,
                TurnItemPayload::SubAgentActivity {
                    activity_id: "spawn-reviewer".to_string(),
                    agent_session_id: SessionId::new(),
                    agent_path: "/root/reviewer".to_string(),
                    activity_kind: crate::protocol::SubAgentActivityKind::Started,
                },
            ),
        ];
        let mut suffix = canonical_read(&session, 1, 1, items.len(), items[1..].to_vec());
        suffix.active_turn_id = Some(active_turn);
        let mut earlier = canonical_read(&session, 0, items.len(), items.len(), items);
        earlier.active_turn_id = Some(active_turn);
        let mut view = OpenSessionView::from_loaded(&suffix);
        assert!(view.merge_contiguous(&earlier));

        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Running;
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "active request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "current progress".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];

        let detail = view.live_detail(&live, None);
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.body == "active request")
                .count(),
            1
        );
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.row_kind == DesktopTranscriptRowKind::SubAgentStarted)
                .count(),
            1
        );
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryRunning)
                .count(),
            1
        );
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.body == "current progress")
                .count(),
            1
        );
        let agent = detail
            .transcript_rows
            .iter()
            .position(|row| row.row_kind == DesktopTranscriptRowKind::SubAgentStarted)
            .expect("prepended Sub Agent history");
        let running = detail
            .transcript_rows
            .iter()
            .position(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryRunning)
            .expect("live work summary");
        let progress = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "current progress")
            .expect("live progress");
        assert!(agent < running && running < progress);
    }

    #[test]
    fn prepended_prior_turns_absent_from_live_state_do_not_hide_the_current_turn() {
        let mut session = session();
        session.status = SessionStatus::Running;
        session.completed_at_ms = None;
        let prior_turn = TurnId::new();
        let active_turn = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                prior_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "older request".to_string(),
                },
            ),
            turn_item(
                session.id,
                prior_turn,
                2,
                TurnItemPayload::AgentMessage {
                    text: "older final".to_string(),
                },
            ),
            turn_item(
                session.id,
                prior_turn,
                3,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
            turn_item(
                session.id,
                active_turn,
                4,
                TurnItemPayload::UserMessage {
                    text: "current request".to_string(),
                },
            ),
            turn_item(
                session.id,
                active_turn,
                5,
                TurnItemPayload::SubAgentActivity {
                    activity_id: "spawn-current".to_string(),
                    agent_session_id: SessionId::new(),
                    agent_path: "/root/current_reviewer".to_string(),
                    activity_kind: crate::protocol::SubAgentActivityKind::Started,
                },
            ),
        ];
        let mut read = canonical_read(&session, 0, items.len(), items.len(), items);
        read.active_turn_id = Some(active_turn);
        let view = OpenSessionView::from_loaded(&read);
        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Running;
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "current request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "current progress".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];

        let detail = view.live_detail(&live, None);
        for body in [
            "older request",
            "older final",
            "current request",
            "current progress",
        ] {
            assert_eq!(
                detail
                    .transcript_rows
                    .iter()
                    .filter(|row| row.body == body)
                    .count(),
                1,
                "{body} remains visible exactly once",
            );
        }
        let older_final = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "older final")
            .expect("older final");
        let current_user = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "current request")
            .expect("current user");
        let current_agent = detail
            .transcript_rows
            .iter()
            .position(|row| row.row_kind == DesktopTranscriptRowKind::SubAgentStarted)
            .expect("current Sub Agent history");
        let current_summary = detail
            .transcript_rows
            .iter()
            .position(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryRunning)
            .expect("current work summary");
        let current_progress = detail
            .transcript_rows
            .iter()
            .position(|row| row.body == "current progress")
            .expect("current progress");
        assert!(older_final < current_user);
        assert!(current_user < current_agent);
        assert!(current_agent < current_summary);
        assert!(current_summary < current_progress);
    }

    #[test]
    fn canonical_overlap_is_a_contiguous_suffix_prefix_and_keeps_intervening_live_rows() {
        let expected = vec![
            (DesktopTranscriptRowKind::User, "same request".to_string()),
            (
                DesktopTranscriptRowKind::Assistant,
                "same answer".to_string(),
            ),
        ];
        let live = vec![
            transcript_row(
                DesktopTranscriptRowKind::User,
                "ユーザー依頼",
                "same request",
            ),
            transcript_row(
                DesktopTranscriptRowKind::Error,
                "エラー",
                "intervening live error",
            ),
            transcript_row(DesktopTranscriptRowKind::Assistant, "応答", "same answer"),
        ];

        assert_eq!(canonical_suffix_boundary(&expected, &live), None);

        let repeated_turns = vec![
            (DesktopTranscriptRowKind::User, "same request".to_string()),
            (
                DesktopTranscriptRowKind::Assistant,
                "same answer".to_string(),
            ),
            (DesktopTranscriptRowKind::User, "same request".to_string()),
        ];
        assert_eq!(
            canonical_suffix_boundary(&repeated_turns, &live[..1]),
            Some(0)
        );
    }

    #[test]
    fn canonical_delivery_ahead_of_live_state_does_not_duplicate_the_prior_user_row() {
        let prefix = vec![
            transcript_row(
                DesktopTranscriptRowKind::User,
                "ユーザー依頼",
                "root request",
            ),
            transcript_row(
                DesktopTranscriptRowKind::User,
                "ユーザー依頼",
                "delivered steer",
            ),
        ];
        let live = vec![
            transcript_row(
                DesktopTranscriptRowKind::User,
                "ユーザー依頼",
                "root request",
            ),
            transcript_row(
                DesktopTranscriptRowKind::Assistant,
                "応答",
                "streaming response",
            ),
        ];

        let merged = merge_canonical_prefix_with_live_suffix(prefix, live);

        for body in ["root request", "delivered steer", "streaming response"] {
            assert_eq!(
                merged.iter().filter(|row| row.body == body).count(),
                1,
                "{body} appears once across canonical delivery and the live suffix"
            );
        }
    }

    #[test]
    fn running_detail_does_not_duplicate_users_when_prior_assistant_is_missing_from_live() {
        let mut session = session();
        session.status = SessionStatus::Running;
        session.completed_at_ms = None;
        let prior = TurnId::new();
        let active = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                prior,
                1,
                TurnItemPayload::UserMessage {
                    text: "first request".into(),
                },
            ),
            turn_item(
                session.id,
                prior,
                2,
                TurnItemPayload::AgentMessage {
                    text: "first final".into(),
                },
            ),
            turn_item(
                session.id,
                prior,
                3,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
            turn_item(
                session.id,
                active,
                1,
                TurnItemPayload::UserMessage {
                    text: "second request".into(),
                },
            ),
        ];
        let mut read = canonical_read(&session, 0, items.len(), items.len(), items);
        read.active_turn_id = Some(active);
        let view = OpenSessionView::from_loaded(&read);
        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Running;
        live.transcript_entries = ["first request", "second request"]
            .into_iter()
            .map(|body| TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".into(),
                body: body.into(),
                response_id: None,
                tool_call_id: None,
            })
            .collect();

        let detail = view.live_detail(&live, None);

        assert_eq!(
            primary_conversation_rows(&detail),
            vec![
                (DesktopTranscriptRowKind::User, "first request".into()),
                (DesktopTranscriptRowKind::Assistant, "first final".into()),
                (DesktopTranscriptRowKind::User, "second request".into()),
            ]
        );
    }

    #[test]
    fn active_reconciliation_keeps_unmatched_live_content_and_user_order() {
        use DesktopTranscriptRowKind::{Assistant, Error, User};
        let prefix = vec![
            transcript_row(User, "User", "first request"),
            transcript_row(Assistant, "Assistant", "first final"),
            transcript_row(User, "User", "second request"),
        ];
        for kind in [User, Assistant, Error] {
            let live = vec![
                transcript_row(User, "User", "first request"),
                transcript_row(kind, "Live", "unmatched live content"),
                transcript_row(User, "User", "second request"),
            ];
            let merged = merge_canonical_prefix_with_live_suffix(prefix.clone(), live);
            let unmatched = merged
                .iter()
                .position(|row| row.body == "unmatched live content")
                .unwrap();
            assert_eq!(
                merged
                    .iter()
                    .filter(|row| row.body == "unmatched live content")
                    .count(),
                1
            );
            assert!(
                merged[unmatched + 1..]
                    .iter()
                    .any(|row| row.row_kind == User && row.body == "second request")
            );
        }
        let reversed = vec![
            transcript_row(User, "User", "second request"),
            transcript_row(User, "User", "first request"),
        ];
        let merged = merge_canonical_prefix_with_live_suffix(prefix, reversed);
        assert!(primary_conversation_rows_from_rows(&merged).ends_with(&[
            (User, "second request".into()),
            (User, "first request".into()),
        ]));
    }

    #[test]
    fn active_reconciliation_preserves_repeated_user_submissions_and_current_streaming_text() {
        use DesktopTranscriptRowKind::{Assistant, Error, User};
        let prefix = vec![
            transcript_row(User, "User", "repeat this"),
            transcript_row(Error, "Error", "stored warning"),
            transcript_row(Assistant, "Assistant", "previous final"),
            transcript_row(User, "User", "repeat this"),
        ];
        let live = vec![
            transcript_row(User, "User", "repeat this"),
            transcript_row(User, "User", "repeat this"),
            transcript_row(User, "User", "repeat this"),
            transcript_row(Assistant, "Assistant", "current stream"),
        ];
        let merged = merge_canonical_prefix_with_live_suffix(prefix, live);
        assert_eq!(
            primary_conversation_rows_from_rows(&merged),
            vec![
                (User, "repeat this".into()),
                (Error, "stored warning".into()),
                (Assistant, "previous final".into()),
                (User, "repeat this".into()),
                (User, "repeat this".into()),
                (Assistant, "current stream".into()),
            ]
        );
    }

    #[test]
    fn terminal_live_detail_uses_canonical_turn_boundaries_when_the_read_is_fresh() {
        let session = session();
        let first_turn = TurnId::new();
        let second_turn = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                first_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "first request".to_string(),
                },
            ),
            turn_item(
                session.id,
                first_turn,
                2,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Shell,
                    status: crate::protocol::ToolLifecycleStatus::Completed,
                    title: "verify".to_string(),
                    summary: "passed".to_string(),
                },
            ),
            turn_item(
                session.id,
                first_turn,
                3,
                TurnItemPayload::AgentMessage {
                    text: "first final answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                first_turn,
                4,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
            turn_item(
                session.id,
                second_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "second request".to_string(),
                },
            ),
            turn_item(
                session.id,
                second_turn,
                2,
                TurnItemPayload::AgentMessage {
                    text: "second final answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                second_turn,
                3,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ];
        let view = OpenSessionView::from_loaded(&canonical_read(
            &session,
            0,
            items.len(),
            items.len(),
            items.clone(),
        ));
        let mut live = AppState::default();
        live.load_turn_items(&session, &items);

        let detail = view.live_detail(&live, None);
        let row_index = |body: &str| {
            detail
                .transcript_rows
                .iter()
                .position(|row| row.body == body)
                .expect("expected transcript row")
        };
        let work_summary_indices = detail
            .transcript_rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                (row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted).then_some(index)
            })
            .collect::<Vec<_>>();

        assert_eq!(work_summary_indices.len(), 2);
        assert!(row_index("first request") < work_summary_indices[0]);
        assert!(work_summary_indices[0] < row_index("first final answer"));
        assert!(row_index("first final answer") < row_index("second request"));
        assert!(row_index("second request") < work_summary_indices[1]);
        assert!(work_summary_indices[1] < row_index("second final answer"));
    }

    #[test]
    fn terminal_live_detail_reconciles_a_partial_final_past_a_runtime_only_notice() {
        let session = session();
        let turn_id = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                turn_id,
                1,
                TurnItemPayload::UserMessage {
                    text: "spawn a detached child".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                2,
                TurnItemPayload::AgentMessage {
                    text: "ROOT_SMOKE_COMPLETED".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                3,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ];
        let view = OpenSessionView::from_loaded(&canonical_read(
            &session,
            0,
            items.len(),
            items.len(),
            items,
        ));
        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Completed;
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "spawn a detached child".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::System,
                title: "Runtime notice".to_string(),
                body: "display-only advisory".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "ROOT_SMO".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];

        let detail = view.live_detail(&live, None);

        assert!(
            detail
                .transcript_rows
                .iter()
                .any(|row| row.body == "ROOT_SMOKE_COMPLETED")
        );
        assert!(
            !detail
                .transcript_rows
                .iter()
                .any(|row| row.body == "ROOT_SMO")
        );
        assert!(
            !detail
                .transcript_rows
                .iter()
                .any(|row| row.body == "display-only advisory")
        );
    }

    #[test]
    fn terminal_live_detail_reconciles_a_canonical_error_gap_and_partial_assistant() {
        let session = session();
        let turn_id = TurnId::new();
        let mut items = Vec::with_capacity(641);
        items.push(turn_item(
            session.id,
            turn_id,
            1,
            TurnItemPayload::UserMessage {
                text: "complete the long-running task".to_string(),
            },
        ));
        for sequence_no in 2..=638 {
            items.push(turn_item(
                session.id,
                turn_id,
                sequence_no,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Shell,
                    status: crate::protocol::ToolLifecycleStatus::Completed,
                    title: format!("completed step {sequence_no}"),
                    summary: "completed".to_string(),
                },
            ));
        }
        items.extend([
            turn_item(
                session.id,
                turn_id,
                639,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Write,
                    status: crate::protocol::ToolLifecycleStatus::Failed,
                    title: "Tool failed".to_string(),
                    summary: "tool edit error: no edit baseline exists".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                640,
                TurnItemPayload::AgentMessage {
                    text: "CANONICAL_COMPLETED_RESPONSE".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                641,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ]);
        assert_eq!(items.len(), 641);
        let view = OpenSessionView::from_loaded(&canonical_read(&session, 0, 80, 641, items));

        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "complete the long-running task".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "CANONICAL_COMPLETED_".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];
        live.apply_run_summary(crate::session::RunSummary::from_terminal(
            session.id,
            turn_id,
            crate::session::DurableTurnTerminal {
                outcome: TurnTerminalOutcome::Completed,
                final_response_id: None,
                tool_call_count: 638,
                failed_tool_count: 1,
                change_count: 0,
                metrics: Default::default(),
            },
        ));
        let uncorrected = build_session_detail_from_app_state_with_session(&live, Some(&session));
        assert_eq!(
            primary_conversation_rows(&uncorrected),
            vec![
                (
                    DesktopTranscriptRowKind::User,
                    "complete the long-running task".to_string(),
                ),
                (
                    DesktopTranscriptRowKind::Assistant,
                    "CANONICAL_COMPLETED_".to_string(),
                ),
            ]
        );

        let detail = view.live_detail(&live, None);

        assert_eq!(
            primary_conversation_rows(&detail),
            vec![
                (
                    DesktopTranscriptRowKind::User,
                    "complete the long-running task".to_string(),
                ),
                (
                    DesktopTranscriptRowKind::Error,
                    "tool edit error: no edit baseline exists".to_string(),
                ),
                (
                    DesktopTranscriptRowKind::Assistant,
                    "CANONICAL_COMPLETED_RESPONSE".to_string(),
                ),
            ]
        );
        assert!(!detail.transcript_text.contains("CANONICAL_COMPLETED_\n"));
        assert_eq!(detail.turn_page_offset, 0);
        assert_eq!(detail.turn_page_limit, 80);
        assert_eq!(detail.turn_page_total, 641);
        assert!(!detail.turn_page_has_more);
    }

    #[test]
    fn terminal_refresh_projects_a_canonical_final_missing_from_the_live_renderer_exactly_once() {
        let mut running_session = session();
        running_session.status = SessionStatus::Running;
        running_session.completed_at_ms = None;
        let turn_id = TurnId::new();
        let user = turn_item(
            running_session.id,
            turn_id,
            1,
            TurnItemPayload::UserMessage {
                text: "return only MAIN_OK".to_string(),
            },
        );
        let assistant = turn_item(
            running_session.id,
            turn_id,
            2,
            TurnItemPayload::AgentMessage {
                text: "MAIN_OK".to_string(),
            },
        );
        let terminal = turn_item(
            running_session.id,
            turn_id,
            3,
            TurnItemPayload::Terminal {
                outcome: TurnTerminalOutcome::Completed,
            },
        );
        let mut running_read = canonical_read(&running_session, 0, 1, 1, vec![user.clone()]);
        running_read.active_turn_id = Some(turn_id);
        let mut view = OpenSessionView::from_loaded(&running_read);

        let mut completed_session = running_session.clone();
        completed_session.status = SessionStatus::Completed;
        completed_session.updated_at_ms = completed_session.updated_at_ms.saturating_add(1);
        completed_session.completed_at_ms = Some(completed_session.updated_at_ms);
        let completed_read =
            canonical_read(&completed_session, 0, 3, 3, vec![user, assistant, terminal]);
        assert!(view.merge_contiguous(&completed_read));

        // This is the observed terminal race: durable history already owns the
        // final answer, while process-local transcript delivery stopped at the
        // user request and only the terminal summary reached live state.
        let durable_terminal = crate::session::DurableTurnTerminal {
            outcome: TurnTerminalOutcome::Completed,
            final_response_id: None,
            tool_call_count: 0,
            failed_tool_count: 0,
            change_count: 0,
            metrics: Default::default(),
        };
        let mut live = AppState::default();
        live.current_session_id = Some(completed_session.id);
        live.transcript_entries = vec![TranscriptEntry {
            kind: TranscriptKind::User,
            title: "User".to_string(),
            body: "return only MAIN_OK".to_string(),
            response_id: None,
            tool_call_id: None,
        }];
        live.apply_run_summary(crate::session::RunSummary::from_terminal(
            completed_session.id,
            turn_id,
            durable_terminal,
        ));

        let assert_terminal_projection = |view: &OpenSessionView| {
            let rows = view.live_detail(&live, None).transcript_rows;
            assert_eq!(
                rows.iter()
                    .filter(|row| row.row_kind == DesktopTranscriptRowKind::User)
                    .count(),
                1
            );
            assert_eq!(
                rows.iter()
                    .filter(|row| {
                        row.row_kind == DesktopTranscriptRowKind::Assistant && row.body == "MAIN_OK"
                    })
                    .count(),
                1
            );
            assert_eq!(
                rows.iter()
                    .filter(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted)
                    .count(),
                1
            );
        };

        assert_terminal_projection(&view);
        assert!(view.merge_contiguous(&completed_read));
        assert_terminal_projection(&view);

        let reopened = OpenSessionView::from_loaded(&completed_read);
        assert_terminal_projection(&reopened);
    }

    #[test]
    fn terminal_refresh_completes_a_prior_partial_assistant_before_a_cancelled_later_turn() {
        let mut cancelled_session = session();
        cancelled_session.status = SessionStatus::Cancelled;
        let first_turn = TurnId::new();
        let second_turn = TurnId::new();
        let items = vec![
            turn_item(
                cancelled_session.id,
                first_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "first request".to_string(),
                },
            ),
            turn_item(
                cancelled_session.id,
                first_turn,
                2,
                TurnItemPayload::AgentMessage {
                    text: "FIRST_OK".to_string(),
                },
            ),
            turn_item(
                cancelled_session.id,
                first_turn,
                3,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
            turn_item(
                cancelled_session.id,
                second_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "second request".to_string(),
                },
            ),
            turn_item(
                cancelled_session.id,
                second_turn,
                2,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Interrupted {
                        cause: crate::protocol::TurnInterruptionCause::UserStop,
                    },
                },
            ),
        ];
        let view = OpenSessionView::from_loaded(&canonical_read(
            &cancelled_session,
            0,
            items.len(),
            items.len(),
            items,
        ));

        // Observed terminal race: only a prefix of the first canonical response
        // reached process-local transcript state before the next User row was
        // appended.
        let mut live = AppState::default();
        live.current_session_id = Some(cancelled_session.id);
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "first request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "FIRST_".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "second request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];
        live.apply_run_summary(crate::session::RunSummary::from_terminal(
            cancelled_session.id,
            second_turn,
            crate::session::DurableTurnTerminal {
                outcome: TurnTerminalOutcome::Interrupted {
                    cause: crate::protocol::TurnInterruptionCause::UserStop,
                },
                final_response_id: None,
                tool_call_count: 0,
                failed_tool_count: 0,
                change_count: 0,
                metrics: Default::default(),
            },
        ));

        let detail = view.live_detail(&live, None);

        assert_eq!(
            primary_conversation_rows(&detail),
            vec![
                (DesktopTranscriptRowKind::User, "first request".to_string()),
                (DesktopTranscriptRowKind::Assistant, "FIRST_OK".to_string()),
                (DesktopTranscriptRowKind::User, "second request".to_string()),
            ]
        );
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryCancelled)
                .count(),
            1
        );
        assert_eq!(detail.transcript_text.matches("FIRST_OK").count(), 1);
        assert!(!detail.transcript_text.contains("FIRST_\n"));
    }

    #[test]
    fn terminal_refresh_recovers_only_durable_steers_missing_from_live_rows() {
        let session = session();
        let turn = TurnId::new();
        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Completed;
        live.transcript_entries = vec![TranscriptEntry {
            kind: TranscriptKind::User,
            title: "User".to_string(),
            body: "original request".to_string(),
            response_id: None,
            tool_call_id: None,
        }];
        let render = |payload, source| {
            let mut extra = turn_item(session.id, turn, 2, payload);
            extra.source_item_id = source;
            let items = vec![
                turn_item(
                    session.id,
                    turn,
                    1,
                    TurnItemPayload::UserMessage {
                        text: "original request".into(),
                    },
                ),
                extra,
                turn_item(
                    session.id,
                    turn,
                    3,
                    TurnItemPayload::AgentMessage {
                        text: "result".into(),
                    },
                ),
            ];
            let read = canonical_read(&session, 0, 3, 3, items);
            OpenSessionView::from_loaded(&read).live_detail(&live, None)
        };
        let steer = || TurnItemPayload::SteerMessage {
            text: "additional instruction".into(),
        };
        let id = Some(HistoryItemId::new());
        let detail = render(steer(), id);
        assert_eq!(
            detail
                .transcript_text
                .matches("additional instruction")
                .count(),
            1
        );
        assert!(detail.transcript_text.contains("result"));
        assert!(!render(steer(), None).transcript_text.contains("result"));
        let other = TurnItemPayload::UserMessage {
            text: "additional instruction".into(),
        };
        assert!(!render(other, id).transcript_text.contains("result"));
    }

    #[test]
    fn a_failed_turn_does_not_hide_the_saved_answer_after_resuming() {
        let session = session();
        let first = TurnId::new();
        let next = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                first,
                1,
                TurnItemPayload::UserMessage {
                    text: "start".into(),
                },
            ),
            turn_item(
                session.id,
                first,
                2,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Failed {
                        error: "connection lost".into(),
                    },
                },
            ),
            turn_item(
                session.id,
                next,
                1,
                TurnItemPayload::UserMessage {
                    text: "continue".into(),
                },
            ),
            turn_item(
                session.id,
                next,
                2,
                TurnItemPayload::AgentMessage {
                    text: "finished".into(),
                },
            ),
            turn_item(
                session.id,
                next,
                3,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ];
        let mut live = AppState::default();
        live.load_turn_items(&session, &items[..3]);
        let read = canonical_read(&session, 0, 80, items.len(), items);
        let view = OpenSessionView::from_loaded(&read);
        let detail = view.live_detail(&live, None);
        use DesktopTranscriptRowKind::{Assistant, Error, User};
        assert_eq!(
            primary_conversation_rows(&detail),
            vec![
                (User, "start".into()),
                (Error, "connection lost".into()),
                (User, "continue".into()),
                (Assistant, "finished".into()),
            ]
        );
    }

    #[test]
    fn terminal_reconciliation_rejects_divergent_primary_content() {
        let stored = vec![
            (DesktopTranscriptRowKind::User, "first request".to_string()),
            (DesktopTranscriptRowKind::Assistant, "FIRST_OK".to_string()),
            (DesktopTranscriptRowKind::User, "second request".to_string()),
            (
                DesktopTranscriptRowKind::Error,
                "canonical error".to_string(),
            ),
        ];

        assert!(canonical_suffix_covers_live_conversation(
            &stored,
            &[
                (DesktopTranscriptRowKind::User, "first request".to_string()),
                (DesktopTranscriptRowKind::Assistant, "FIRST_".to_string()),
                (DesktopTranscriptRowKind::User, "second request".to_string()),
                (
                    DesktopTranscriptRowKind::Error,
                    "canonical error".to_string()
                ),
            ],
            &[],
        ));
        assert!(!canonical_suffix_covers_live_conversation(
            &stored,
            &[
                (
                    DesktopTranscriptRowKind::User,
                    "different request".to_string()
                ),
                (DesktopTranscriptRowKind::Assistant, "FIRST_".to_string()),
                (DesktopTranscriptRowKind::User, "second request".to_string()),
                (
                    DesktopTranscriptRowKind::Error,
                    "canonical error".to_string()
                ),
            ],
            &[],
        ));
        assert!(!canonical_suffix_covers_live_conversation(
            &stored,
            &[
                (DesktopTranscriptRowKind::User, "first request".to_string()),
                (DesktopTranscriptRowKind::Assistant, "unrelated".to_string()),
                (DesktopTranscriptRowKind::User, "second request".to_string()),
                (
                    DesktopTranscriptRowKind::Error,
                    "canonical error".to_string()
                ),
            ],
            &[],
        ));
        assert!(!canonical_suffix_covers_live_conversation(
            &stored,
            &[
                (DesktopTranscriptRowKind::User, "first request".to_string()),
                (DesktopTranscriptRowKind::Assistant, "FIRST_".to_string()),
                (DesktopTranscriptRowKind::User, "second request".to_string()),
                (
                    DesktopTranscriptRowKind::Error,
                    "different error".to_string()
                ),
            ],
            &[],
        ));
    }

    #[test]
    fn terminal_reconciliation_keeps_all_turn_summaries_after_compaction_and_tool_failure() {
        let session = session();
        let first_turn = TurnId::new();
        let second_turn = TurnId::new();
        let third_turn = TurnId::new();
        let mut items = Vec::new();
        let mut append_busy_completed_turn = |turn_id: TurnId, request: &str, answer: &str| {
            items.push(turn_item(
                session.id,
                turn_id,
                1,
                TurnItemPayload::UserMessage {
                    text: request.to_string(),
                },
            ));
            for sequence_no in 2..=40 {
                items.push(turn_item(
                    session.id,
                    turn_id,
                    sequence_no,
                    TurnItemPayload::ToolStatus {
                        call_id: crate::session::ToolCallId::new(),
                        tool: crate::tool::ToolName::Shell,
                        status: crate::protocol::ToolLifecycleStatus::Completed,
                        title: format!("step {sequence_no}"),
                        summary: "completed".to_string(),
                    },
                ));
            }
            items.push(turn_item(
                session.id,
                turn_id,
                41,
                TurnItemPayload::AgentMessage {
                    text: answer.to_string(),
                },
            ));
            items.push(turn_item(
                session.id,
                turn_id,
                42,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ));
        };
        append_busy_completed_turn(first_turn, "first request", "first final answer");
        append_busy_completed_turn(second_turn, "second request", "second final answer");
        items.extend([
            turn_item(
                session.id,
                third_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "third request".to_string(),
                },
            ),
            turn_item(
                session.id,
                third_turn,
                2,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Write,
                    status: crate::protocol::ToolLifecycleStatus::Failed,
                    title: "Tool failed".to_string(),
                    summary: "tool edit error: no edit baseline exists".to_string(),
                },
            ),
            turn_item(
                session.id,
                third_turn,
                3,
                TurnItemPayload::ContextCompaction {
                    summary: "retained compact context".to_string(),
                },
            ),
            turn_item(
                session.id,
                third_turn,
                4,
                TurnItemPayload::Error {
                    message: "first compaction feedback".to_string(),
                },
            ),
            turn_item(
                session.id,
                third_turn,
                5,
                TurnItemPayload::ContextCompaction {
                    summary: "retained compact context again".to_string(),
                },
            ),
            turn_item(
                session.id,
                third_turn,
                6,
                TurnItemPayload::Error {
                    message: "second compaction feedback".to_string(),
                },
            ),
            turn_item(
                session.id,
                third_turn,
                7,
                TurnItemPayload::AgentMessage {
                    text: "third final answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                third_turn,
                8,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ]);
        assert!(items.len() > 80);
        let mut first_page = canonical_read(&session, 0, 80, items.len(), items[..80].to_vec());
        first_page.latest_turn_id = Some(third_turn);
        let mut latest_page = canonical_read(&session, 80, 80, items.len(), items[80..].to_vec());
        latest_page.latest_turn_id = Some(third_turn);
        let mut view = OpenSessionView::from_loaded(&first_page);
        assert!(view.merge_contiguous(&latest_page));
        assert_eq!(view.read.turns.offset, 0);
        assert_eq!(view.loaded_turn_end(), items.len());
        let mut live = AppState::default();
        live.load_turn_items(&session, &items);

        let detail = view.live_detail(&live, None);
        let summary_rows = detail
            .transcript_rows
            .iter()
            .filter(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted)
            .collect::<Vec<_>>();

        assert_eq!(summary_rows.len(), 3);
        assert_eq!(
            summary_rows
                .iter()
                .map(|row| row.stable_history_identity.clone())
                .collect::<Vec<_>>(),
            vec![
                Some(turn_work_summary_stable_identity(first_turn)),
                Some(turn_work_summary_stable_identity(second_turn)),
                Some(turn_work_summary_stable_identity(third_turn)),
            ]
        );
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.row_kind == DesktopTranscriptRowKind::Error)
                .count(),
            3
        );
        let failed_tool_error = detail
            .transcript_rows
            .iter()
            .find(|row| row.body == "tool edit error: no edit baseline exists")
            .expect("failed tool error row");
        assert_eq!(failed_tool_error.row_kind, DesktopTranscriptRowKind::Error);
        assert_eq!(failed_tool_error.title, "エラー - Tool write");
        for (summary, answer) in [
            (summary_rows[0], "first final answer"),
            (summary_rows[1], "second final answer"),
            (summary_rows[2], "third final answer"),
        ] {
            let summary_index = detail
                .transcript_rows
                .iter()
                .position(|row| std::ptr::eq(row, summary))
                .expect("summary row position");
            let answer_index = detail
                .transcript_rows
                .iter()
                .position(|row| row.body == answer)
                .expect("final assistant row");
            assert!(summary_index < answer_index);
        }
    }

    #[test]
    fn terminal_live_detail_folds_no_tool_intermediate_assistant_rows_after_reopen() {
        let session = session();
        let turn_id = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                turn_id,
                1,
                TurnItemPayload::UserMessage {
                    text: "request without tools".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                2,
                TurnItemPayload::AgentMessage {
                    text: "intermediate progress".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                3,
                TurnItemPayload::AgentMessage {
                    text: "final response".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                4,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ];
        let view = OpenSessionView::from_loaded(&canonical_read(
            &session,
            0,
            items.len(),
            items.len(),
            items.clone(),
        ));
        let mut live = AppState::default();
        live.load_turn_items(&session, &items);
        let uncorrected = build_session_detail_from_app_state_with_session(&live, Some(&session));
        assert!(
            uncorrected
                .transcript_rows
                .iter()
                .any(|row| row.body == "intermediate progress")
        );

        let detail = view.live_detail(&live, None);

        assert!(
            !detail
                .transcript_rows
                .iter()
                .any(|row| row.body == "intermediate progress")
        );
        assert!(
            detail
                .transcript_rows
                .iter()
                .any(|row| row.body == "final response")
        );
        assert_eq!(
            detail
                .transcript_rows
                .iter()
                .filter(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted)
                .count(),
            1
        );
    }

    #[test]
    fn terminal_live_detail_rejects_a_stale_running_canonical_lifecycle() {
        let mut running_session = session();
        running_session.status = SessionStatus::Running;
        running_session.completed_at_ms = None;
        let turn_id = TurnId::new();
        let items = vec![
            turn_item(
                running_session.id,
                turn_id,
                1,
                TurnItemPayload::UserMessage {
                    text: "request before stop".to_string(),
                },
            ),
            turn_item(
                running_session.id,
                turn_id,
                2,
                TurnItemPayload::AgentMessage {
                    text: "response before stop".to_string(),
                },
            ),
        ];
        let view = OpenSessionView::from_loaded(&canonical_read(
            &running_session,
            0,
            items.len(),
            items.len(),
            items.clone(),
        ));
        assert!(
            view.stored_detail()
                .transcript_rows
                .iter()
                .any(|row| { row.row_kind == DesktopTranscriptRowKind::WorkSummaryRunning })
        );
        let mut live = AppState::default();
        live.load_turn_items(&running_session, &items);
        live.run_status = RunStatus::Cancelled;

        let detail = view.live_detail(&live, None);

        assert!(
            !detail
                .transcript_rows
                .iter()
                .any(|row| { row.row_kind == DesktopTranscriptRowKind::WorkSummaryRunning })
        );
    }

    #[test]
    fn terminal_live_detail_keeps_live_rows_when_the_canonical_suffix_differs() {
        let session = session();
        let first_turn = TurnId::new();
        let second_turn = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                first_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "stored first request".to_string(),
                },
            ),
            turn_item(
                session.id,
                first_turn,
                2,
                TurnItemPayload::AgentMessage {
                    text: "shared first answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                second_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "shared last request".to_string(),
                },
            ),
            turn_item(
                session.id,
                second_turn,
                2,
                TurnItemPayload::AgentMessage {
                    text: "shared last answer".to_string(),
                },
            ),
        ];
        let view = OpenSessionView::from_loaded(&canonical_read(
            &session,
            0,
            items.len(),
            items.len(),
            items,
        ));
        let mut live = AppState::default();
        live.current_session_id = Some(session.id);
        live.run_status = RunStatus::Completed;
        live.transcript_entries = vec![
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "live different first request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "shared first answer".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::User,
                title: "User".to_string(),
                body: "shared last request".to_string(),
                response_id: None,
                tool_call_id: None,
            },
            TranscriptEntry {
                kind: TranscriptKind::Assistant,
                title: "Assistant".to_string(),
                body: "shared last answer".to_string(),
                response_id: None,
                tool_call_id: None,
            },
        ];

        let detail = view.live_detail(&live, None);

        assert!(
            detail
                .transcript_rows
                .iter()
                .any(|row| row.body == "live different first request")
        );
        assert!(
            !detail
                .transcript_rows
                .iter()
                .any(|row| row.body == "stored first request")
        );
    }

    #[test]
    fn earlier_chunk_reprojects_a_turn_split_across_the_page_boundary() {
        let session = session();
        let turn_id = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                turn_id,
                1,
                TurnItemPayload::UserMessage {
                    text: "old request".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                2,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Shell,
                    status: crate::protocol::ToolLifecycleStatus::Completed,
                    title: "inspect".to_string(),
                    summary: "earlier tool evidence".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                3,
                TurnItemPayload::AgentMessage {
                    text: "final answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                4,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ];
        let suffix = canonical_read(&session, 2, 2, 4, items[2..].to_vec());
        let earlier = canonical_read(&session, 0, 3, 4, items[..3].to_vec());
        let mut view = OpenSessionView::from_loaded(&suffix);
        let partial_summary = view
            .stored_detail()
            .transcript_rows
            .iter()
            .find(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted)
            .expect("partial turn work summary");
        let partial_identity = partial_summary
            .stable_history_identity
            .clone()
            .expect("partial summary stable identity");
        let partial_body = partial_summary.body.clone();
        assert_eq!(partial_identity, format!("turn:{turn_id}:work-summary"));

        assert!(view.merge_contiguous(&earlier));

        assert_eq!(view.read.turns.offset, 0);
        assert_eq!(view.read.turns.items.len(), 4);
        assert!(!view.read.turns.has_more);
        let rows = &view.stored_detail().transcript_rows;
        assert_eq!(
            rows.iter()
                .filter(|row| row.row_kind == DesktopTranscriptRowKind::User)
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row.row_kind == DesktopTranscriptRowKind::Assistant)
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|row| { row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted })
                .count(),
            1
        );
        assert!(rows.iter().any(|row| row.body.contains("old request")));
        assert!(rows.iter().any(|row| row.body.contains("final answer")));
        let full_summary = rows
            .iter()
            .find(|row| row.row_kind == DesktopTranscriptRowKind::WorkSummaryCompleted)
            .expect("completed split turn work summary");
        assert_ne!(full_summary.body, partial_body);
        assert_eq!(
            full_summary.stable_history_identity.as_deref(),
            Some(partial_identity.as_str()),
        );
    }

    #[test]
    fn same_turn_steer_segment_identities_survive_prepend_reprojection() {
        let session = session();
        let turn_id = TurnId::new();
        let first_steer_id = TurnItemId::new();
        let second_steer_id = TurnItemId::new();
        let items = vec![
            turn_item(
                session.id,
                turn_id,
                1,
                TurnItemPayload::UserMessage {
                    text: "initial request".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                2,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Shell,
                    status: crate::protocol::ToolLifecycleStatus::Completed,
                    title: "first".to_string(),
                    summary: "first evidence".to_string(),
                },
            ),
            TurnItem {
                id: first_steer_id,
                session_id: session.id,
                turn_id,
                source_item_id: None,
                sequence_no: 3,
                payload: TurnItemPayload::SteerMessage {
                    text: "first steer".to_string(),
                },
            },
            turn_item(
                session.id,
                turn_id,
                4,
                TurnItemPayload::ToolStatus {
                    call_id: crate::session::ToolCallId::new(),
                    tool: crate::tool::ToolName::Shell,
                    status: crate::protocol::ToolLifecycleStatus::Completed,
                    title: "second".to_string(),
                    summary: "second evidence".to_string(),
                },
            ),
            TurnItem {
                id: second_steer_id,
                session_id: session.id,
                turn_id,
                source_item_id: None,
                sequence_no: 5,
                payload: TurnItemPayload::SteerMessage {
                    text: "second steer".to_string(),
                },
            },
            turn_item(
                session.id,
                turn_id,
                6,
                TurnItemPayload::AgentMessage {
                    text: "final answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                turn_id,
                7,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ];
        let suffix = canonical_read(&session, 3, 4, 7, items[3..].to_vec());
        let earlier = canonical_read(&session, 0, 4, 7, items[..4].to_vec());
        let mut view = OpenSessionView::from_loaded(&suffix);
        let partial_identities = view
            .stored_detail()
            .transcript_rows
            .iter()
            .filter_map(|row| {
                is_work_summary_kind(row.row_kind)
                    .then(|| row.stable_history_identity.clone())
                    .flatten()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            partial_identities,
            vec![
                format!("turn:{turn_id}:before:{second_steer_id}:work-summary"),
                turn_work_summary_stable_identity(turn_id),
            ]
        );

        assert!(view.merge_contiguous(&earlier));

        let full_identities = view
            .stored_detail()
            .transcript_rows
            .iter()
            .filter_map(|row| {
                is_work_summary_kind(row.row_kind)
                    .then(|| row.stable_history_identity.clone())
                    .flatten()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            full_identities,
            vec![
                format!("turn:{turn_id}:before:{first_steer_id}:work-summary"),
                format!("turn:{turn_id}:before:{second_steer_id}:work-summary"),
                turn_work_summary_stable_identity(turn_id),
            ]
        );
        assert_eq!(&full_identities[1..], partial_identities.as_slice());
    }

    #[test]
    fn overlapping_latest_refresh_keeps_the_expanded_earlier_suffix() {
        let session = session();
        let first_turn = TurnId::new();
        let second_turn = TurnId::new();
        let items = vec![
            turn_item(
                session.id,
                first_turn,
                1,
                TurnItemPayload::UserMessage {
                    text: "retained old request".to_string(),
                },
            ),
            turn_item(
                session.id,
                first_turn,
                2,
                TurnItemPayload::AgentMessage {
                    text: "retained old answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                second_turn,
                3,
                TurnItemPayload::UserMessage {
                    text: "new request".to_string(),
                },
            ),
            turn_item(
                session.id,
                second_turn,
                4,
                TurnItemPayload::AgentMessage {
                    text: "new answer".to_string(),
                },
            ),
            turn_item(
                session.id,
                second_turn,
                5,
                TurnItemPayload::Terminal {
                    outcome: TurnTerminalOutcome::Completed,
                },
            ),
        ];
        let expanded = canonical_read(&session, 0, 2, 4, items[..4].to_vec());
        let latest = canonical_read(&session, 3, 2, 5, items[3..].to_vec());
        let mut view = OpenSessionView::from_loaded(&expanded);

        assert!(view.merge_contiguous(&latest));

        assert_eq!(view.read.turns.offset, 0);
        assert_eq!(view.read.turns.total, 5);
        assert_eq!(view.read.turns.items.len(), 5);
        assert_eq!(view.read.turns.items[0].id, items[0].id);
        assert_eq!(view.read.turns.items[4].id, items[4].id);
        let rows = &view.stored_detail().transcript_rows;
        assert!(
            rows.iter()
                .any(|row| row.body.contains("retained old request"))
        );
        assert!(rows.iter().any(|row| row.body.contains("new answer")));
    }

    #[test]
    fn stale_prepend_total_merges_by_overlap_without_shrinking_the_live_total() {
        let session = session();
        let turn_id = TurnId::new();
        let items = (0..5)
            .map(|index| {
                turn_item(
                    session.id,
                    turn_id,
                    index + 1,
                    TurnItemPayload::AgentMessage {
                        text: format!("item {index}"),
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut view =
            OpenSessionView::from_loaded(&canonical_read(&session, 2, 3, 5, items[2..].to_vec()));
        let stale_prepend = canonical_read(&session, 0, 4, 4, items[..4].to_vec());

        assert!(view.merge_contiguous(&stale_prepend));
        assert_eq!(view.read.turns.offset, 0);
        assert_eq!(view.read.turns.items.len(), 5);
        assert_eq!(view.read.turns.total, 5);
        assert!(!view.read.turns.has_more);
    }

    #[test]
    fn noncontiguous_live_refresh_preserves_the_loaded_canonical_prefix() {
        let session = session();
        let turn_id = TurnId::new();
        let prefix_items = vec![turn_item(
            session.id,
            turn_id,
            1,
            TurnItemPayload::UserMessage {
                text: "retained prefix".to_string(),
            },
        )];
        let suffix_items = vec![turn_item(
            session.id,
            turn_id,
            82,
            TurnItemPayload::AgentMessage {
                text: "noncontiguous suffix".to_string(),
            },
        )];
        let mut view = OpenSessionView::from_loaded(&canonical_read(
            &session,
            0,
            80,
            81,
            prefix_items.clone(),
        ));
        let suffix = canonical_read(&session, 81, 80, 82, suffix_items);

        assert!(!view.merge_contiguous(&suffix));
        assert!(view.refresh_metadata_preserving_loaded_history(&suffix));
        assert_eq!(view.read.turns.offset, 0);
        assert_eq!(view.read.turns.items[0].id, prefix_items[0].id);
        assert_eq!(view.read.turns.total, 82);
        assert!(view.read.turns.has_more);
        assert!(
            view.stored_detail()
                .transcript_rows
                .iter()
                .any(|row| row.body.contains("retained prefix"))
        );
        assert!(
            !view
                .stored_detail()
                .transcript_rows
                .iter()
                .any(|row| row.body.contains("noncontiguous suffix"))
        );
    }

    #[test]
    fn stale_running_prepend_cannot_regress_newer_terminal_session_metadata() {
        let completed = session();
        let turn_id = TurnId::new();
        let items = vec![turn_item(
            completed.id,
            turn_id,
            1,
            TurnItemPayload::Terminal {
                outcome: TurnTerminalOutcome::Completed,
            },
        )];
        let mut current = canonical_read(&completed, 0, 1, 1, items.clone());
        current.latest_turn_id = Some(turn_id);
        current.session_token_usage.total_tokens = 42;
        current.session_token_usage.terminal_turn_count = 1;
        let mut stale_running_session = completed.clone();
        stale_running_session.status = SessionStatus::Running;
        stale_running_session.updated_at_ms = completed.updated_at_ms.saturating_sub(1);
        stale_running_session.completed_at_ms = None;
        let mut stale = canonical_read(&stale_running_session, 0, 1, 1, items);
        stale.active_turn_id = Some(turn_id);
        stale.pending_turn_inputs = vec![pending_input(HistoryItemId::new(), turn_id, "discarded")];
        stale.session_token_usage.total_tokens = 12;
        let mut view = OpenSessionView::from_loaded(&current);

        assert!(view.merge_contiguous(&stale));
        assert_eq!(view.read.session.status, SessionStatus::Completed);
        assert_eq!(view.read.active_turn_id, None);
        assert_eq!(view.read.turns.session.status, SessionStatus::Completed);
        assert!(view.pending_turn_inputs().is_empty());
        assert_eq!(view.read.session_token_usage, current.session_token_usage);
    }

    #[test]
    fn equal_metadata_page_keeps_fresh_queue_delivery_and_usage() {
        let mut session = session();
        session.status = SessionStatus::Running;
        session.completed_at_ms = None;
        let turn_id = TurnId::new();
        let mut current = canonical_read(&session, 0, 1, 0, Vec::new());
        current.active_turn_id = Some(turn_id);
        current.active_turn_sequence_no = Some(2);
        current.pending_turn_inputs = vec![pending_input(HistoryItemId::new(), turn_id, "queued")];
        let mut fresh = current.clone();
        fresh.pending_turn_inputs.clear();
        fresh.session_token_usage.total_tokens = 42;
        let mut view = OpenSessionView::from_loaded(&current);

        assert!(view.merge_contiguous(&fresh));
        assert!(view.pending_turn_inputs().is_empty());
        assert_eq!(view.read.session_token_usage, fresh.session_token_usage);
    }
}
