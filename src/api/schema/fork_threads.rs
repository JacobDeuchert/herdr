//! fork: `pane.run_command` (FORK.md 0005).

use serde::{Deserialize, Serialize};

/// Runs a shell command line in a fresh pane, which is placed by the first
/// target that is set:
///
/// - `replace_pane_id`: takes that pane's place (split next to it, then close
///   it), so a long-running program restarts in place on new arguments;
/// - `workspace_id`: split off that workspace's focused pane;
/// - neither: a new workspace with `cwd` and `label`.
///
/// The new pane runs the command under `sh -c` instead of an interactive
/// shell, so no prompt or echoed command line shows above the program, and
/// the pane closes when the command ends (on a non-zero exit only after
/// Enter, so the error stays readable). Answers with the new pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PaneRunCommandParams {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub focus: bool,
    /// Do not tag a workspace this call creates as a thread draft (`fork.draft`):
    /// the command is no thread (an editor), so the workspace stays listed
    /// and the next new thread does not close it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_draft: bool,
}
