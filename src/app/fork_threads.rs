//! fork: server half of the sidebar thread list (FORK.md 0005).
//!
//! A thread belongs to the workspace it was started in. The client learns
//! which thread a pane shows from the resume command the pane reported
//! (`pane.report_agent` with `resume_argv`), and which threads a workspace
//! ever showed from a history the server keeps here:
//!
//! - every accepted resume command is appended to the workspace's metadata
//!   token `fork.sessions` (one command per line, newest last, capped), so the
//!   mapping outlives the pane and dies with the workspace;
//! - the client-shell projection adds the pane's current resume command as
//!   the agent token `fork.resume`.
//!
//! - a workspace `pane.run_command` creates carries the token `fork.draft`
//!   (its label) until a pane in it reports a resume command: a fresh t3t is
//!   a draft that reports its thread only after the first prompt, and the
//!   client hides the workspace from the start and shows a draft row for it
//!   once a pane in it carries the pane token `draft_prompt` (t3t sets it
//!   while its prompt editor holds text). A draft without it is untouched:
//!   the next `pane.run_command` closes it (workflow-hub D41 amendment
//!   2026-11-27).
//!
//! All three keys contain a dot, which `*.report_metadata` rejects, so API callers
//! can neither forge nor clear them. The history is in-memory only, like all
//! metadata tokens: after a server restart (or live handoff) it is reseeded
//! from the resume commands the restored panes saved, so a thread workspace
//! stays hidden even when its agent cannot start yet (t3t before `t3 serve`).
//!
//! `pane.run_command` opens a thread: it composes `workspace.create`,
//! `pane.close` and `pane.focus` through the regular API dispatcher. The one
//! step the API has no method for is a split whose pane runs a command instead
//! of a shell; `fork_split_command` does that with the workspace call plugin
//! panes use, so the command is never typed into (and echoed by) a shell.

use crate::api::schema::{
    EventData, EventEnvelope, EventKind, Method, PaneInfo, PaneRunCommandParams, PaneTarget,
    Request, ResponseResult, SuccessResponse, WorkspaceCloseParams,
    WorkspaceCreateParams,
};

/// Workspace token: resume commands reported in the workspace, one per line.
pub(crate) const SESSIONS_TOKEN: &str = "fork.sessions";
/// Agent token in the client-shell projection: the pane's resume command.
pub(crate) const RESUME_TOKEN: &str = "fork.resume";
/// Workspace token: set (to the workspace label) on a workspace created by
/// `pane.run_command`, removed once a pane in it reports a resume command.
pub(crate) const DRAFT_TOKEN: &str = "fork.draft";
/// Pane token (agent metadata, set over the API by t3t while its prompt
/// editor holds text): the draft has something worth keeping. No dot, so
/// `pane.report_metadata` accepts it.
pub(crate) const DRAFT_PROMPT_TOKEN: &str = "draft_prompt";
/// Pane token (set over the API by t3t after Shift+Enter sent a prompt, with
/// a short TTL): asks the client to focus the topmost inbox thread. Every new
/// value is one request.
pub(crate) const FOCUS_NEXT_TOKEN: &str = "focus_next";
const MAX_SESSIONS: usize = 64;
const MAX_COMMAND_BYTES: usize = 4096;

fn resume_line(argv: &[String]) -> Option<String> {
    let line = argv.join(" ");
    (!line.trim().is_empty() && !line.chars().any(char::is_control)).then_some(line)
}

/// `history` with `line` moved or appended to the end, oldest dropped.
pub(crate) fn push_session_line(history: Option<&str>, line: &str) -> String {
    let mut lines = history
        .unwrap_or_default()
        .lines()
        .filter(|existing| *existing != line && !existing.is_empty())
        .collect::<Vec<_>>();
    lines.push(line);
    let skip = lines.len().saturating_sub(MAX_SESSIONS);
    lines[skip..].join("\n")
}

impl crate::app::AppState {
    /// Hook after a resume report: records the pane's current resume command
    /// in its workspace's history.
    pub(crate) fn fork_record_session_command(&mut self, pane_id: crate::layout::PaneId) {
        let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.pane_state(pane_id).is_some())
        else {
            return;
        };
        let Some(line) = workspace
            .pane_state(pane_id)
            .and_then(|pane| self.terminals.get(&pane.attached_terminal_id))
            .and_then(|terminal| terminal.reported_resume())
            .and_then(|resume| resume_line(&resume.argv))
        else {
            return;
        };
        let values = workspace.metadata_tokens.values();
        let history = push_session_line(values.get(SESSIONS_TOKEN).map(String::as_str), &line);
        let mut patch = std::collections::HashMap::new();
        if values.get(SESSIONS_TOKEN) != Some(&history) {
            patch.insert(SESSIONS_TOKEN.to_owned(), Some(history));
        }
        if values.contains_key(DRAFT_TOKEN) {
            patch.insert(DRAFT_TOKEN.to_owned(), None);
        }
        if !patch.is_empty() {
            workspace
                .metadata_tokens
                .patch(patch, None, std::time::Instant::now());
        }
    }

    /// Hook after a session restore: seeds every workspace's history from
    /// the resume commands its restored panes carry, before any of them runs.
    pub(crate) fn fork_seed_restored_sessions(&mut self) {
        let panes = self
            .workspaces
            .iter()
            .flat_map(|workspace| workspace.tabs.iter())
            .flat_map(|tab| tab.layout.pane_ids())
            .collect::<Vec<_>>();
        for pane_id in panes {
            self.fork_record_session_command(pane_id);
        }
    }
}

impl crate::app::App {
    /// The pane's current resume command, for the client-shell projection.
    pub(crate) fn fork_pane_resume_line(&self, public_pane_id: &str) -> Option<String> {
        let (ws_idx, pane_id) = self.parse_pane_id(public_pane_id)?;
        let pane = self.state.workspaces.get(ws_idx)?.pane_state(pane_id)?;
        let terminal = self.state.terminals.get(&pane.attached_terminal_id)?;
        resume_line(&terminal.reported_resume()?.argv)
    }

    /// Tags a workspace `pane.run_command` created as a draft, with the
    /// requested label (empty: the client falls back to the workspace's).
    fn fork_mark_draft(&mut self, public_workspace_id: &str, label: Option<&str>) {
        let Some(workspace) = self
            .parse_workspace_id(public_workspace_id)
            .and_then(|index| self.state.workspaces.get_mut(index))
        else {
            return;
        };
        let label = label
            .unwrap_or_default()
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>();
        workspace.metadata_tokens.patch(
            [(DRAFT_TOKEN.to_owned(), Some(label))].into(),
            None,
            std::time::Instant::now(),
        );
    }

    /// Draft workspaces no pane has typed into (no `draft_prompt`), except
    /// `keep`: the ones `pane.run_command` closes once the new thread runs.
    fn fork_untouched_drafts(&self, keep: &[usize]) -> Vec<String> {
        self.state
            .workspaces
            .iter()
            .enumerate()
            .filter(|(index, workspace)| {
                !keep.contains(index)
                    && workspace.metadata_tokens.values().contains_key(DRAFT_TOKEN)
                    && !workspace
                        .tabs
                        .iter()
                        .flat_map(|tab| tab.panes.values())
                        .filter_map(|pane| self.state.terminals.get(&pane.attached_terminal_id))
                        .any(|terminal| {
                            terminal
                                .metadata_tokens
                                .values()
                                .contains_key(DRAFT_PROMPT_TOKEN)
                        })
            })
            .map(|(_, workspace)| workspace.id.clone())
            .collect()
    }

    fn fork_call(&mut self, method: Method) -> Result<ResponseResult, String> {
        let response = self.handle_api_request_after_internal_events_drained(Request {
            id: "fork:pane.run_command".into(),
            method,
        });
        match serde_json::from_str::<SuccessResponse>(&response) {
            Ok(success) => Ok(success.result),
            Err(_) => Err(serde_json::from_str::<serde_json::Value>(&response)
                .ok()
                .and_then(|value| {
                    value
                        .pointer("/error/message")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or(response)),
        }
    }

    pub(crate) fn fork_handle_pane_run_command(
        &mut self,
        id: String,
        params: PaneRunCommandParams,
    ) -> String {
        match self.fork_run_command(params) {
            Ok(pane) => serde_json::to_string(&SuccessResponse {
                id,
                result: ResponseResult::PaneInfo { pane },
            }),
            Err(message) => serde_json::to_string(&crate::api::schema::ErrorResponse {
                id,
                error: crate::api::schema::ErrorBody {
                    code: "pane_run_failed".into(),
                    message,
                },
            }),
        }
        .unwrap_or_else(|_| "{}".into())
    }

    fn fork_run_command(&mut self, params: PaneRunCommandParams) -> Result<PaneInfo, String> {
        let command = params.command.trim();
        if command.is_empty()
            || command.len() > MAX_COMMAND_BYTES
            || command.chars().any(char::is_control)
        {
            return Err("command must be one non-empty line".into());
        }
        let argv = command_argv(command);
        let cwd = params
            .cwd
            .clone()
            .filter(|cwd| std::path::Path::new(cwd).is_dir());
        // An untouched draft is a thread opened by mistake: it goes once the
        // next one runs. The workspace this call reuses stays.
        let keep = [
            params
                .workspace_id
                .as_deref()
                .and_then(|id| self.parse_workspace_id(id)),
            params
                .replace_pane_id
                .as_deref()
                .and_then(|id| self.parse_pane_id(id))
                .map(|(index, _)| index),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let untouched = self.fork_untouched_drafts(&keep);
        let pane = if let Some(replace) = params.replace_pane_id.clone() {
            let pane = self.fork_split_command(&replace, &argv, None, params.focus)?;
            self.fork_call(Method::PaneClose(PaneTarget { pane_id: replace }))?;
            pane
        } else if let Some(workspace_id) = params.workspace_id.clone() {
            let target = self
                .parse_workspace_id(&workspace_id)
                .and_then(|ws_idx| {
                    let pane_id = self.state.workspaces.get(ws_idx)?.focused_pane_id()?;
                    self.public_pane_id(ws_idx, pane_id)
                })
                .ok_or_else(|| format!("workspace {workspace_id} not found"))?;
            self.fork_split_command(&target, &argv, None, params.focus)?
        } else {
            let ResponseResult::WorkspaceCreated { root_pane, .. } =
                self.fork_call(Method::WorkspaceCreate(WorkspaceCreateParams {
                    source_workspace_id: None,
                    cwd: cwd.clone(),
                    focus: params.focus,
                    label: params
                        .label
                        .clone()
                        .map(|label| label.chars().filter(|ch| !ch.is_control()).collect())
                        .filter(|label: &String| !label.trim().is_empty()),
                    env: Default::default(),
                }))?
            else {
                return Err("workspace.create answered unexpectedly".into());
            };
            if !params.no_draft {
                self.fork_mark_draft(&root_pane.workspace_id, params.label.as_deref());
            }
            // workspace.create always starts a shell; the command pane takes its place.
            let pane = self.fork_split_command(&root_pane.pane_id, &argv, cwd, params.focus)?;
            self.fork_call(Method::PaneClose(PaneTarget {
                pane_id: root_pane.pane_id,
            }))?;
            pane
        };
        if params.focus {
            self.fork_call(Method::PaneFocus(PaneTarget {
                pane_id: pane.pane_id.clone(),
            }))?;
        }
        for workspace_id in untouched {
            // Best effort: the new thread already runs.
            let _ = self.fork_call(Method::WorkspaceClose(WorkspaceCloseParams {
                workspace_id,
                close_group: false,
            }));
        }
        // Closing the pane it replaced can renumber it; answer with the current info.
        Ok(self
            .parse_pane_id(&pane.pane_id)
            .and_then(|(ws_idx, pane_id)| self.pane_info(ws_idx, pane_id))
            .unwrap_or(pane))
    }

    /// Splits `target` (a public pane id) to the right with a pane whose
    /// process is `argv` itself, the way plugin panes start. There is no
    /// interactive shell in it, so no prompt and no echoed command line.
    fn fork_split_command(
        &mut self,
        target: &str,
        argv: &[String],
        cwd: Option<String>,
        focus: bool,
    ) -> Result<PaneInfo, String> {
        let not_found = || format!("pane {target} not found");
        let (ws_idx, target_pane) = self.parse_pane_id(target).ok_or_else(not_found)?;
        let direction = ratatui::layout::Direction::Horizontal;
        let (rows, cols) = self
            .state
            .new_pane_size(crate::ui::NewPanePlacement::Split {
                ws_idx,
                target: target_pane,
                direction,
                ratio: 0.5,
            });
        let cwd = cwd.map(std::path::PathBuf::from).unwrap_or_else(|| {
            let follow_cwd = self.launch_cwd_for_pane_in_workspace(ws_idx, target_pane);
            self.resolve_new_terminal_cwd(follow_cwd)
        });
        let scrollback_limit_bytes = self.state.pane_scrollback_limit_bytes;
        let host_terminal_theme = self.state.host_terminal_theme;
        let host_terminal_appearance = self.pane_host_terminal_appearance();
        let previous_focus = self.state.current_pane_focus_target();
        let ws = self.state.workspaces.get_mut(ws_idx).ok_or_else(not_found)?;
        let (tab_idx, new_pane) = ws
            .split_pane_argv_command(
                target_pane,
                direction,
                rows,
                cols,
                Some(cwd),
                argv,
                Vec::new(),
                scrollback_limit_bytes,
                host_terminal_theme,
                host_terminal_appearance,
                focus,
            )
            .ok_or_else(not_found)?
            .map_err(|err| err.to_string())?;
        if focus {
            self.state.switch_workspace_tab(ws_idx, tab_idx);
            self.state
                .record_pane_focus_change(previous_focus, ws_idx, new_pane.pane_id);
            self.state.mode = crate::app::Mode::Terminal;
        }
        let new_pane_id = new_pane.pane_id;
        self.terminal_runtimes
            .insert(new_pane.terminal.id.clone(), new_pane.runtime);
        self.state.remove_alias_shadowed_by_new_pane(new_pane_id);
        self.state
            .terminals
            .insert(new_pane.terminal.id.clone(), new_pane.terminal);
        self.schedule_session_save();
        let pane = self
            .pane_info(ws_idx, new_pane_id)
            .ok_or_else(|| "new pane vanished".to_owned())?;
        self.emit_event(EventEnvelope {
            event: EventKind::PaneCreated,
            data: EventData::PaneCreated { pane: pane.clone() },
        });
        self.emit_layout_updated_event(ws_idx, tab_idx);
        Ok(pane)
    }
}

/// The argv a `pane.run_command` pane starts with: `command` under `sh -c`.
/// A failing command (`tk dir` on an unknown ticket, say) holds the pane open
/// until Enter, so its error stays readable; on success, or after `exec`,
/// the pane closes with the program.
fn command_argv(command: &str) -> Vec<String> {
    let script = format!(
        "{command}\n\
         s=$?\n\
         [ \"$s\" -eq 0 ] || {{ printf '\\n[exit %s] press Enter to close' \"$s\"; read -r _; }}\n\
         exit \"$s\""
    );
    vec!["/bin/sh".into(), "-c".into(), script]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_session_history_moves_repeats_to_the_end_and_caps() {
        assert_eq!(push_session_line(None, "t3t -r a"), "t3t -r a");
        let history = push_session_line(Some("t3t -r a\nt3t -r b"), "t3t -r a");
        assert_eq!(history, "t3t -r b\nt3t -r a");
        let mut history = String::new();
        for index in 0..100 {
            history = push_session_line(Some(&history), &format!("t3t -r {index}"));
        }
        let lines = history.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), MAX_SESSIONS);
        assert_eq!(lines.last(), Some(&"t3t -r 99"));
    }
}
