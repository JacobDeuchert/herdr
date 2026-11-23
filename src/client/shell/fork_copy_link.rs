//! fork: FORK.md 0006 — Enter in copy mode opens the link under the cursor.
//!
//! Reuses upstream's ctrl+click path: `pane.link.activate` resolves OSC 8
//! targets and plain-text URLs on the server, runs plugin link handlers, and
//! the client opens whatever safe web URL comes back.
use super::*;

impl ClientShellState {
    /// Called from copy mode's Enter arm before upstream exits. Only acts when
    /// Enter would copy nothing (no selection, no current search match), so
    /// Enter-to-copy is unchanged. Upstream's exit runs afterwards either way;
    /// its scroll-back request is queued behind this one, so the server reads
    /// the link at the copy-mode viewport.
    pub(super) fn fork_copy_link_enter(&mut self, outcome: &mut ClientShellInput) {
        let Some(copy_mode) = self.copy_mode.as_ref() else {
            return;
        };
        if copy_mode.selection.is_some()
            || copy_mode.search_current.is_some()
            || self
                .selection
                .as_ref()
                .is_some_and(crate::selection::Selection::is_visible)
        {
            return;
        }
        let viewport_top = copy_mode
            .max_offset_from_bottom
            .saturating_sub(copy_mode.offset_from_bottom)
            .min(u32::MAX as usize) as u32;
        let Some(viewport_row) = copy_mode
            .cursor
            .row
            .checked_sub(viewport_top)
            .and_then(|row| u16::try_from(row).ok())
            .filter(|row| *row < copy_mode.geometry.1)
        else {
            return;
        };
        let params = crate::api::schema::PaneLinkActivateParams {
            pane_id: copy_mode.pane_id.clone(),
            viewport_row,
            col: copy_mode.cursor.col,
            // Agent panes repaint constantly; pinning the revision would make
            // Enter fail as stale most of the time. The viewport offset check
            // still guards against reading the wrong rows.
            content_revision: None,
            offset_from_bottom: Some(copy_mode.offset_from_bottom as u64),
        };
        self.push_endpoint_method_with_kind(
            crate::api::schema::Method::PaneLinkActivate(params),
            PendingEndpointKind::ForkCopyLinkActivate,
            outcome,
        );
    }

    pub(super) fn fork_complete_copy_link(
        &mut self,
        result: Result<crate::api::schema::ResponseResult, ClientShellEndpointError>,
    ) -> (bool, Vec<ClientShellAction>) {
        match result {
            Ok(crate::api::schema::ResponseResult::PaneLinkActivated {
                url: Some(url),
                handled: false,
            }) if crate::app::actions::safe_web_url(&url).is_some() => {
                (false, vec![ClientShellAction::OpenSafeWebUrl(url)])
            }
            // No link, a plugin handled it, or stale/failed (noticed upstream).
            _ => (false, Vec::new()),
        }
    }
}
