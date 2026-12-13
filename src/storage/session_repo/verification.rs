use super::SqliteSessionRepository;
use crate::error::StorageError;
use crate::protocol::TurnId;
use crate::session::SessionId;
use crate::tool::verification::{Evidence, HistoricalCheck, MAX_RECENT, ReadVersion};
use rusqlite::params;

impl SqliteSessionRepository {
    /// These are versions actually read, not a claim that the interpretation
    /// follows from them. Never open a file based on a model annotation.
    pub(crate) fn verification_reads(
        &self,
        session: SessionId,
        turn: TurnId,
    ) -> Result<Vec<ReadVersion>, StorageError> {
        let db = self.connection.lock().expect("sqlite mutex poisoned");
        let mut stmt = db.prepare(
            "SELECT h.id, json_extract(h.payload_json,'$.metadata.tool_metadata.path'),
                    json_extract(h.payload_json,'$.metadata.tool_metadata.content_sha256')
             FROM protocol_item_append_order a
             JOIN protocol_history_items h ON h.id=a.source_id AND h.session_id=a.session_id
             WHERE a.source_kind='history_item' AND a.session_id=?1 AND h.turn_id=?2
             AND json_extract(h.payload_json,'$.kind')='tool_output'
             AND json_extract(h.payload_json,'$.status')='completed'
             AND json_extract(h.payload_json,'$.success')=1
             AND json_type(h.payload_json,'$.metadata.tool_metadata.content_sha256')='text'
             AND json_type(h.payload_json,'$.metadata.tool_metadata.path')='text'
             AND EXISTS (SELECT 1 FROM protocol_history_items c
                WHERE c.session_id=h.session_id AND c.turn_id=h.turn_id
                AND json_extract(c.payload_json,'$.kind')='tool_call'
                AND json_extract(c.payload_json,'$.tool_name')='read'
                AND json_extract(c.payload_json,'$.call_id')=json_extract(h.payload_json,'$.call_id'))
             ORDER BY a.append_position DESC LIMIT 8")?;
        let mut rows = stmt.query(params![session.to_string(), turn.to_string()])?;
        let mut reads = vec![];
        while let Some(row) = rows.next()? {
            reads.push(ReadVersion {
                item_id: row
                    .get::<_, String>(0)?
                    .parse()
                    .map_err(|_| StorageError::Message("invalid read ID".into()))?,
                path: row.get(1)?,
                sha256: row.get(2)?,
            });
        }
        Ok(reads)
    }

    /// Rebuild the bounded projection once at the active history fence on
    /// reopen. No checkpoint, shell output, provider text or plan is evidence.
    pub(crate) fn recent_verifications(
        &self,
        session: SessionId,
        fence: i64,
    ) -> Result<Vec<HistoricalCheck>, StorageError> {
        let db = self.connection.lock().expect("sqlite mutex poisoned");
        let mut stmt = db.prepare(
            "SELECT h.id, json_extract(h.payload_json,'$.call_id'),
                    json_extract(h.payload_json,'$.metadata.tool_metadata.evidence'),
                    (SELECT json_extract(c.payload_json,'$.tool_name')
                     FROM protocol_history_items c JOIN protocol_item_append_order ca
                        ON ca.session_id=c.session_id AND ca.source_id=c.id AND ca.source_kind='history_item'
                     WHERE c.session_id=h.session_id AND c.turn_id=h.turn_id
                        AND ca.append_position<a.append_position
                        AND json_extract(c.payload_json,'$.kind')='tool_call'
                        AND json_extract(c.payload_json,'$.call_id')=json_extract(h.payload_json,'$.call_id'))
             FROM protocol_item_append_order a
             JOIN protocol_history_items h ON h.id=a.source_id AND h.session_id=a.session_id
             WHERE a.source_kind='history_item' AND a.session_id=?1 AND a.append_position<=?2
             AND h.scope_kind='turn' AND json_extract(h.payload_json,'$.kind')='tool_output'
             AND json_extract(h.payload_json,'$.status')='completed'
             AND json_type(h.payload_json,'$.metadata.tool_metadata.evidence.findings')='array'
             ORDER BY a.append_position DESC LIMIT ?3")?;
        let mut rows = stmt.query(params![session.to_string(), fence, MAX_RECENT])?;
        let mut results = vec![];
        while let Some(row) = rows.next()? {
            let Some(name) = row.get::<_, Option<String>>(3)? else {
                continue;
            };
            if let Ok(evidence) = serde_json::from_str::<Evidence>(&row.get::<_, String>(2)?)
                && evidence.matches_tool(&name)
            {
                results.push(HistoricalCheck {
                    item_id: row
                        .get::<_, String>(0)?
                        .parse()
                        .map_err(|_| StorageError::Message("invalid check ID".into()))?,
                    call_id: row
                        .get::<_, String>(1)?
                        .parse()
                        .map_err(|_| StorageError::Message("invalid call ID".into()))?,
                    evidence,
                });
            }
        }
        results.reverse();
        Ok(results)
    }
}
