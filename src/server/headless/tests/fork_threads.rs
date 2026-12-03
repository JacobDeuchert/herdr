//! fork: FORK.md 0005, server half of the sidebar thread list.
use super::*;

fn report_resume(server: &mut HeadlessServer, pane_id: &str, seq: u64, thread: &str) {
    completion_guard_api_report(
        server,
        api::schema::Method::PaneReportAgent(api::schema::PaneReportAgentParams {
            pane_id: pane_id.into(),
            source: "t3code-tui".into(),
            agent: "t3code".into(),
            state: api::schema::PaneAgentState::Idle,
            message: None,
            seq: Some(seq),
            agent_session_id: None,
            agent_session_path: None,
            resume_argv: Some(vec!["t3t".into(), "-r".into(), thread.into()]),
        }),
    );
}

fn report_draft_prompt(server: &mut HeadlessServer, pane_id: &str, seq: u64) {
    completion_guard_api_report(
        server,
        api::schema::Method::PaneReportMetadata(api::schema::PaneReportMetadataParams {
            pane_id: pane_id.into(),
            source: "t3code-tui".into(),
            agent: None,
            applies_to_source: None,
            title: None,
            display_agent: None,
            state_labels: Default::default(),
            tokens: [(crate::app::FORK_DRAFT_PROMPT_TOKEN.to_owned(), Some("1".into()))].into(),
            clear_title: false,
            clear_display_agent: false,
            clear_state_labels: false,
            seq: Some(seq),
            ttl_ms: None,
        }),
    );
}

fn run_new(server: &mut HeadlessServer, label: &str) -> serde_json::Value {
    run_with(server, label, false)
}

fn run_with(server: &mut HeadlessServer, label: &str, no_draft: bool) -> serde_json::Value {
    call(
        server,
        api::schema::Method::PaneRunCommand(api::schema::PaneRunCommandParams {
            command: "sleep 30".into(),
            replace_pane_id: None,
            workspace_id: None,
            cwd: None,
            label: Some(label.into()),
            focus: true,
            no_draft,
        }),
    )
}

fn labels(server: &HeadlessServer) -> Vec<String> {
    server
        .app
        .state
        .workspaces
        .iter()
        .map(|workspace| workspace.custom_name.clone().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn threads_run_command_closes_untouched_drafts_only() {
    let (writer, _control_rx, _render_rx) = test_client_writer();
    let (mut server, _) = completion_guard_server(writer);
    server.app.state.default_shell = "/bin/sh".into();

    // Opened by mistake: untouched, closed by the next one.
    run_new(&mut server, "wrong");
    let typed = run_new(&mut server, "typed");
    assert_eq!(labels(&server)[2..], ["typed"]);
    assert_eq!(server.app.state.active, Some(2));

    // A draft with a prompt typed survives the next one.
    let typed_pane = typed["result"]["pane"]["pane_id"].as_str().unwrap().to_owned();
    report_draft_prompt(&mut server, &typed_pane, 1);
    let thread = run_new(&mut server, "thread");
    assert_eq!(labels(&server)[2..], ["typed", "thread"]);

    // So does a workspace whose draft became a thread.
    let thread_pane = thread["result"]["pane"]["pane_id"].as_str().unwrap().to_owned();
    report_resume(&mut server, &thread_pane, 2, "fresh");
    run_new(&mut server, "last");
    assert_eq!(labels(&server)[2..], ["typed", "thread", "last"]);
    let focused = server.app.state.active.unwrap();
    assert_eq!(labels(&server)[focused], "last");
}

#[tokio::test]
async fn threads_run_command_no_draft_workspace_is_kept() {
    let (writer, _control_rx, _render_rx) = test_client_writer();
    let (mut server, _) = completion_guard_server(writer);
    server.app.state.default_shell = "/bin/sh".into();

    // An editor workspace is no draft: untagged, and the next thread keeps it.
    run_with(&mut server, "editor", true);
    let editor = server.app.state.workspaces.last().unwrap();
    assert!(!editor
        .metadata_tokens
        .values()
        .contains_key(crate::app::FORK_DRAFT_TOKEN));
    run_new(&mut server, "thread");
    assert_eq!(labels(&server)[2..], ["editor", "thread"]);
}

fn call(server: &mut HeadlessServer, method: api::schema::Method) -> serde_json::Value {
    let (respond_to, response_rx) = std::sync::mpsc::channel();
    server.handle_api_request_with_shutdown_check(api::ApiRequestMessage {
        request: api::schema::Request {
            id: "fork-threads".into(),
            method,
        },
        respond_to,
        response_write_complete: None,
    });
    let response = response_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    serde_json::from_str(&response).unwrap()
}

fn token<'a>(tokens: &'a [(String, String)], key: &str) -> Option<&'a str> {
    tokens
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

#[test]
fn threads_resume_reports_build_a_workspace_history_and_pane_token() {
    let (writer, _control_rx, _render_rx) = test_client_writer();
    let (mut server, pane_id) = completion_guard_server(writer);
    let public_pane_id = server.app.public_pane_id(0, pane_id).unwrap();

    report_resume(&mut server, &public_pane_id, 1, "first");
    report_resume(&mut server, &public_pane_id, 2, "second");
    // Repeating a thread moves it to the end instead of duplicating it.
    report_resume(&mut server, &public_pane_id, 3, "first");

    let snapshot = crate::server::client_shell::snapshot(&server.app, "boot", 1, None, None);
    let workspace = &snapshot.workspaces[0];
    assert_eq!(
        token(&workspace.tokens, crate::app::FORK_SESSIONS_TOKEN),
        Some("t3t -r second\nt3t -r first")
    );
    assert_eq!(
        token(
            &snapshot.workspaces[1].tokens,
            crate::app::FORK_SESSIONS_TOKEN
        ),
        None
    );
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.pane_id == public_pane_id)
        .expect("reported pane is an agent");
    assert_eq!(
        token(&agent.tokens, crate::app::FORK_RESUME_TOKEN),
        Some("t3t -r first")
    );
}

#[test]
fn threads_history_keys_cannot_be_written_through_the_api() {
    let (writer, _control_rx, _render_rx) = test_client_writer();
    let (mut server, _) = completion_guard_server(writer);
    let workspace_id = server.app.public_workspace_id(0);
    let response = call(
        &mut server,
        api::schema::Method::WorkspaceReportMetadata(api::schema::WorkspaceReportMetadataParams {
            workspace_id,
            source: "spoof".into(),
            tokens: [(
                crate::app::FORK_SESSIONS_TOKEN.to_owned(),
                Some("t3t -r x".into()),
            )]
            .into(),
            seq: None,
            ttl_ms: None,
        }),
    );
    assert!(response.get("error").is_some(), "{response}");
}

#[tokio::test]
async fn threads_run_command_restarts_a_pane_in_place() {
    let (writer, _control_rx, _render_rx) = test_client_writer();
    let (mut server, pane_id) = completion_guard_server(writer);
    server.app.state.default_shell = "/bin/sh".into();
    let old_pane = server.app.public_pane_id(0, pane_id).unwrap();

    let response = call(
        &mut server,
        api::schema::Method::PaneRunCommand(api::schema::PaneRunCommandParams {
            command: "sleep 30".into(),
            replace_pane_id: Some(old_pane.clone()),
            workspace_id: None,
            cwd: None,
            label: None,
            focus: true,
            no_draft: false,
        }),
    );
    let pane = &response["result"]["pane"];
    let new_pane = pane["pane_id"].as_str().expect("new pane").to_owned();
    assert_ne!(new_pane, old_pane);
    let workspace = &server.app.state.workspaces[0];
    assert_eq!(
        workspace.tabs[0].layout.pane_ids().len(),
        1,
        "old pane closed"
    );
    assert!(server.app.parse_pane_id(&old_pane).is_none());
    assert_eq!(
        server.app.state.active,
        Some(0),
        "focus moved to the thread"
    );
    assert_eq!(
        server
            .app
            .public_pane_id(0, workspace.focused_pane_id().unwrap()),
        Some(new_pane)
    );
    // The command is the pane process, not keystrokes typed into a shell.
    let terminal_id = &workspace
        .pane_state(workspace.focused_pane_id().unwrap())
        .unwrap()
        .attached_terminal_id;
    let argv = server.app.state.terminals[terminal_id]
        .launch_argv
        .clone()
        .expect("command pane");
    assert_eq!(argv[..2], ["/bin/sh".to_owned(), "-c".to_owned()]);
    assert!(argv[2].starts_with("sleep 30\n"), "{argv:?}");
}

#[tokio::test]
async fn threads_run_command_creates_a_labelled_workspace() {
    let (writer, _control_rx, _render_rx) = test_client_writer();
    let (mut server, _) = completion_guard_server(writer);
    server.app.state.default_shell = "/bin/sh".into();
    let cwd = std::env::temp_dir().display().to_string();

    let response = call(
        &mut server,
        api::schema::Method::PaneRunCommand(api::schema::PaneRunCommandParams {
            command: "sleep 30".into(),
            replace_pane_id: None,
            workspace_id: None,
            cwd: Some(cwd),
            label: Some("PROJ-7\u{1b}".into()),
            focus: true,
            no_draft: false,
        }),
    );
    assert!(
        response["result"]["pane"]["pane_id"].is_string(),
        "{response}"
    );
    assert_eq!(server.app.state.workspaces.len(), 3);
    assert_eq!(
        server.app.state.workspaces[2].custom_name.as_deref(),
        Some("PROJ-7")
    );
    assert_eq!(server.app.state.active, Some(2));
    // The new workspace is a draft until a pane in it reports a resume.
    let draft = |server: &HeadlessServer| {
        let snapshot = crate::server::client_shell::snapshot(&server.app, "boot", 1, None, None);
        token(&snapshot.workspaces[2].tokens, crate::app::FORK_DRAFT_TOKEN).map(str::to_owned)
    };
    assert_eq!(draft(&server).as_deref(), Some("PROJ-7"));
    let pane_id = response["result"]["pane"]["pane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    report_resume(&mut server, &pane_id, 1, "fresh");
    assert_eq!(draft(&server), None);

    let rejected = call(
        &mut server,
        api::schema::Method::PaneRunCommand(api::schema::PaneRunCommandParams {
            command: "echo a\necho b".into(),
            replace_pane_id: None,
            workspace_id: None,
            cwd: None,
            label: None,
            focus: false,
            no_draft: false,
        }),
    );
    assert_eq!(rejected["error"]["code"], "pane_run_failed");
    assert_eq!(server.app.state.workspaces.len(), 3);
}

#[test]
fn threads_restored_resume_commands_seed_the_history_without_a_report() {
    let (writer, _control_rx, _render_rx) = test_client_writer();
    let (mut server, pane_id) = completion_guard_server(writer);
    // What persist::restore leaves on a pane whose snapshot saved `agent_resume`.
    let terminal_id = server.app.state.workspaces[0]
        .pane_state(pane_id)
        .unwrap()
        .attached_terminal_id
        .clone();
    server
        .app
        .state
        .terminals
        .get_mut(&terminal_id)
        .unwrap()
        .restore_reported_resume(crate::agent_resume::ReportedAgentResume {
            source: "t3code-tui".into(),
            agent: "t3code".into(),
            argv: vec!["t3t".into(), "-r".into(), "restored".into()],
        });

    server.app.state.fork_seed_restored_sessions();

    let snapshot = crate::server::client_shell::snapshot(&server.app, "boot", 1, None, None);
    assert_eq!(
        token(
            &snapshot.workspaces[0].tokens,
            crate::app::FORK_SESSIONS_TOKEN
        ),
        Some("t3t -r restored")
    );
    assert_eq!(
        token(
            &snapshot.workspaces[1].tokens,
            crate::app::FORK_SESSIONS_TOKEN
        ),
        None
    );
}
