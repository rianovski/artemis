use super::*;
use crate::{
    model::EventKind,
    symbols::{ErrorPosition, ErrorSymbolication, SymbolFrameSet, SymbolStore},
};

impl Engine {
    /// Load one exact stored error and its session under the erasure gate.
    pub fn symbolicate_error(
        &self,
        symbols: &SymbolStore,
        scope: &Scope,
        session_id: &str,
        position: &ErrorPosition,
    ) -> Result<ErrorSymbolication> {
        let _guard = self.gate()?;
        validate_scope(scope)?;
        if !crate::model::valid_id(session_id)
            || !crate::model::valid_id(&position.stream_id)
            || !crate::model::valid_id(&position.event_id)
        {
            return Err(StoreError::Invalid("error position"));
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let table = tx.open_table(ROWS).map_err(storage)?;
        let key = session_key(scope, session_id);
        if table
            .get(format!("t:{key}").as_str())
            .map_err(storage)?
            .is_some()
        {
            return Err(StoreError::NotFound);
        }
        let session: Session = decode(
            table
                .get(format!("s:{key}").as_str())
                .map_err(storage)?
                .ok_or(StoreError::NotFound)?
                .value(),
        )?;
        session.validate().map_err(StoreError::Invalid)?;
        if session.scope != *scope || session.id != session_id {
            return Err(StoreError::Storage);
        }
        let event_key = format!(
            "e:{key}{}:{:020}:{:020}",
            hex(&position.stream_id),
            position.epoch,
            position.sequence
        );
        let event: Event = decode(
            table
                .get(event_key.as_str())
                .map_err(storage)?
                .ok_or(StoreError::NotFound)?
                .value(),
        )?;
        event.validate().map_err(StoreError::Invalid)?;
        if event.id != position.event_id || !matches!(event.kind, EventKind::Error) {
            return Err(StoreError::NotFound);
        }
        let frame_metadata = if event.error_frames.is_some() {
            "present"
        } else {
            "missing"
        };
        let frames = SymbolFrameSet::new(event.error_frames.unwrap_or_default())
            .map_err(|_| StoreError::Storage)?;
        let resolved = symbols
            .resolve_frames(&session.public(), &frames)
            .map_err(|_| StoreError::Storage)?;
        Ok(ErrorSymbolication {
            event_id: event.id,
            format: matches!(
                session.start.platform,
                crate::model::Platform::Web | crate::model::Platform::ReactNative
            )
            .then_some("javascript_source_map_v3"),
            frame_metadata,
            frames: resolved,
        })
    }
}
