//! Settle a T3 thread through the configured helper, and close what showed it
//! only after the helper acknowledges the settlement.
//!
//! Two entry points: the close-pane dialog (`s settle & close`), and `s` on a
//! thread row in navigate mode, which settles the row's thread and closes its
//! workspace (asking first when the workspace holds other panes too).
use super::*;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The workspace `s` on a thread row will close after settling, with its panes
/// at that moment: a pane added or removed meanwhile cancels the close.
#[derive(Debug)]
pub(crate) struct SettleWorkspace {
    pub(super) target: WorkspaceNavigationTarget,
    pub(super) panes: Vec<String>,
}

/// What to close once the helper confirms.
#[derive(Debug)]
pub(super) enum SettleClose {
    /// Settle only: no pane shows the thread.
    Nothing,
    Pane(ClientTabCloseConfirmation),
    Workspace(SettleWorkspace),
}

pub(crate) struct Settling {
    pub(super) thread: String,
    pub(super) close: SettleClose,
    pub(super) child: std::process::Child,
    pub(super) deadline: Instant,
}

/// The pane of `snapshot` that shows `thread` in a live T3 agent targeting the
/// helper's server (no `--server` override), with its workspace.
fn thread_pane(
    snapshot: &ClientShellSnapshot,
    template: &super::fork_threads::CommandTemplate,
    thread: &str,
) -> Option<(String, String)> {
    snapshot
        .agents
        .iter()
        .find(|agent| {
            super::fork_threads::settle_thread_of(agent, template).as_deref() == Some(thread)
        })
        .map(|agent| (agent.pane_id.clone(), agent.workspace_id.clone()))
}

fn workspace_panes(snapshot: &ClientShellSnapshot, workspace_id: &str) -> Vec<String> {
    let mut panes = snapshot
        .panes
        .iter()
        .filter(|pane| pane.workspace_id == workspace_id)
        .map(|pane| pane.pane_id.clone())
        .collect::<Vec<_>>();
    panes.sort();
    panes
}

impl ClientShellState {
    fn settle_notice(&mut self, message: impl Into<String>) {
        self.push_endpoint_notice(
            ClientEndpointNoticeKind::Rejected,
            "thread_settle",
            "Thread settle",
            message,
        );
    }

    fn settle_target_valid(&self, target: &ClientTabCloseConfirmation, thread: &str) -> bool {
        target.workspace.endpoint_id == self.active_endpoint_id
            && self.navigation_target_valid(&target.workspace)
            && target.pane_id.as_deref().is_some_and(|id| {
                self.settle_thread_for_pane(id).as_deref() == Some(thread)
                    && self.snapshot.as_deref().is_some_and(|s| {
                        s.panes.iter().any(|p| {
                            p.pane_id == id
                                && p.tab_id == target.tab_id
                                && p.workspace_id == target.workspace.workspace_id
                        })
                    })
            })
    }

    /// The workspace is on the shown machine, has the panes it had when it was
    /// chosen, and still shows the thread.
    fn settle_workspace_valid(&self, target: &SettleWorkspace, thread: &str) -> bool {
        let workspace = &target.target;
        workspace.endpoint_id == self.active_endpoint_id
            && self.navigation_target_valid(workspace)
            && self.snapshot.as_deref().is_some_and(|snapshot| {
                workspace_panes(snapshot, &workspace.workspace_id) == target.panes
                    && thread_pane(snapshot, &self.config.threads.template, thread)
                        .is_some_and(|(_, ws)| ws == workspace.workspace_id)
            })
    }

    /// Starts the helper for `thread`; `close` runs once it exits zero.
    fn start_settle(&mut self, thread: String, close: SettleClose) {
        if self.settling.is_some() {
            self.settle_notice("A thread settlement is already in progress");
            return;
        }
        let Some((program, args)) = self.config.threads.settle_command.split_first() else {
            self.settle_notice("[ui.threads] settle_command is not set");
            return;
        };
        let mut command = Command::new(program);
        crate::platform::configure_background_command(&mut command);
        match command
            .args(args)
            .arg(&thread)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                self.settling = Some(Settling {
                    thread,
                    close,
                    child,
                    deadline: Instant::now() + Duration::from_secs(25),
                })
            }
            Err(e) => self.settle_notice(format!("Could not start settle command: {e}")),
        }
    }

    /// `s` (or its button) in a close dialog that carries a thread.
    pub(super) fn accept_settle_close(&mut self, outcome: &mut ClientShellInput) {
        if !matches!(&self.overlay, Some(ClientShellOverlay::ConfirmClose(c)) if c.thread.is_some())
        {
            return;
        }
        let Some(ClientShellOverlay::ConfirmClose(c)) = self.overlay.take() else {
            return;
        };
        outcome.repaint = true;
        let Some(thread) = c.thread else {
            return;
        };
        if let Some(workspace) = c.settle_workspace {
            if !self.settle_workspace_valid(&workspace, &thread) {
                self.settle_notice("Workspace changed; press s on the thread again");
                return;
            }
            self.start_settle(thread, SettleClose::Workspace(workspace));
            return;
        }
        let Some(target) = c.tab_target else {
            return;
        };
        if !self.settle_target_valid(&target, &thread) {
            self.settle_notice("Thread or pane changed; try closing it again");
            return;
        }
        self.start_settle(thread, SettleClose::Pane(target));
    }

    /// `s` on a thread row: settle the thread and close the workspace whose
    /// pane shows it. A workspace with other panes is shown first and closes
    /// only after a confirmation; no pane showing it means settle only.
    pub(super) fn fork_threads_settle_row(&mut self, thread: &str, outcome: &mut ClientShellInput) {
        outcome.repaint = true;
        if self.config.threads.settle_command.is_empty() {
            self.settle_notice("[ui.threads] settle_command is not set");
            return;
        }
        if self.settling.is_some() {
            self.settle_notice("A thread settlement is already in progress");
            return;
        }
        let Some(endpoint_id) = self.fork_threads_machine(outcome) else {
            return;
        };
        let template = self.config.threads.template.clone();
        let found = self
            .fork_threads_snapshot(&endpoint_id)
            .and_then(|snapshot| {
                let (_, workspace_id) = thread_pane(snapshot, &template, thread)?;
                let label = snapshot
                    .workspaces
                    .iter()
                    .find(|ws| ws.workspace_id == workspace_id)
                    .map(|ws| super::fork_threads_feed::sanitize_text(&ws.label))
                    .unwrap_or_default();
                Some((
                    workspace_panes(snapshot, &workspace_id),
                    workspace_id,
                    label,
                ))
            });
        let Some((panes, workspace_id, label)) = found else {
            self.start_settle(thread.to_owned(), SettleClose::Nothing);
            return;
        };
        let Some(target) = self.navigation_target(&endpoint_id, &workspace_id) else {
            self.start_settle(thread.to_owned(), SettleClose::Nothing);
            return;
        };
        let workspace = SettleWorkspace { target, panes };
        if workspace.panes.len() <= 1 {
            // The close goes to the shown machine: show it while the helper runs.
            if endpoint_id != self.active_endpoint_id {
                self.focus_or_activate(
                    endpoint_id,
                    ClientEndpointFocusTarget::Workspace(workspace_id),
                    outcome,
                );
            }
            self.start_settle(thread.to_owned(), SettleClose::Workspace(workspace));
            return;
        }
        let count = workspace.panes.len();
        self.focus_or_activate(
            endpoint_id,
            ClientEndpointFocusTarget::Workspace(workspace_id.clone()),
            outcome,
        );
        self.overlay = Some(ClientShellOverlay::ConfirmClose(
            ClientConfirmCloseOverlay {
                thread: Some(thread.to_owned()),
                settle_workspace: Some(workspace),
                workspace_id,
                close_group: false,
                tab_target: None,
                title: "Settle thread and close workspace?".into(),
                detail: format!("{label} — {count} panes, all close"),
            },
        ));
    }

    pub(super) fn poll_settle_close(&mut self, outcome: &mut ClientShellInput) {
        let Some(settling) = &mut self.settling else {
            return;
        };
        let success = match settling.child.try_wait() {
            Ok(None) if Instant::now() < settling.deadline => return,
            Ok(Some(status)) => status.success(),
            _ => {
                let _ = settling.child.kill();
                let _ = settling.child.wait();
                false
            }
        };
        let Some(Settling { thread, close, .. }) = self.settling.take() else {
            return;
        };
        outcome.repaint = true;
        if !success {
            let what = match close {
                SettleClose::Nothing => "",
                SettleClose::Pane(_) => "; pane left open",
                SettleClose::Workspace(_) => "; workspace left open",
            };
            self.settle_notice(format!("Settlement not confirmed{what}"));
            return;
        }
        match close {
            SettleClose::Nothing => {}
            SettleClose::Pane(target) => {
                if !self.settle_target_valid(&target, &thread) {
                    self.settle_notice("Thread settled; close target changed");
                } else if let Some(pane_id) = target.pane_id {
                    self.push_endpoint_method(
                        crate::api::schema::Method::PaneClose(crate::api::schema::PaneTarget {
                            pane_id,
                        }),
                        outcome,
                    );
                }
            }
            SettleClose::Workspace(workspace) => {
                if !self.settle_workspace_valid(&workspace, &thread) {
                    self.settle_notice("Thread settled; workspace changed, left open");
                } else {
                    self.push_endpoint_method(
                        crate::api::schema::Method::WorkspaceClose(
                            crate::api::schema::WorkspaceCloseParams {
                                workspace_id: workspace.target.workspace_id,
                                close_group: false,
                            },
                        ),
                        outcome,
                    );
                }
            }
        }
    }
}
