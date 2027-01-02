//! fork: FORK.md 0005, ticket picker (a new thread for a ticket).
use super::fork_threads::{sample_threads, thread, threads_config};
use super::*;
use crate::client::endpoint::{ClientEndpointStatus, ProfileId, SavedSshEndpoint};
use crate::client::shell::fork_threads::{self, OpenPlan, OpenTarget};
use crate::client::shell::fork_threads_feed::RowStatus;
use crate::client::shell::fork_tickets::{
    self, filter_projects, filter_tickets, parse_projects, parse_tickets, picker_items,
    picker_lines, plan_ticket_open, project_command, ticket_command, valid_ticket_label,
    PickerItem, PickerLine, ProjectRow, TicketList, TicketRow,
};
use std::sync::Arc;

const NEW_COMMAND: &str = r#"d="$(tk dir {ticket})" && cd "$d" && exec t3t"#;

/// The live shape of tkd's `/api/tickets` (trimmed), plus closed and
/// malformed items.
const TICKETS_JSON: &str = r#"[
  {"label":"t6","id":6,"title":"Accept IANA timezones","kind":"c","status":"in-progress",
   "brief":"…","branch":"jd/c-3745","dir":"/home/dev/work/t6-iana","extRef":"redmine:3745",
   "createdAt":"2026-11-09T11:28:04.115Z","updatedAt":"2026-11-13T11:58:28.924Z","activeSessions":10},
  {"label":"t11","id":11,"title":"Historian layering","kind":"c","status":"in-review",
   "dir":"/home/dev/work/t11","extRef":"redmine:3763"},
  {"label":"t13","id":13,"title":"Configurator \u001b[31mmigrate\u202e","kind":"c","status":"todo",
   "branch":null,"dir":null,"extRef":null},
  {"label":"t14","id":14,"title":"Draft idea","status":"draft","dir":"relative/dir"},
  {"label":"t9","id":9,"title":"Blocked thing","status":"blocked","dir":null},
  {"label":"t1","id":1,"title":"Old","status":"done","dir":null},
  {"label":"t2","id":2,"title":"Dropped","status":"dropped","dir":null},
  {"label":"t3; rm -rf ~","id":3,"title":"Evil","status":"todo"},
  {"label":"T4","id":4,"title":"Upper","status":"todo"},
  {"label":"t6","id":66,"title":"Duplicate","status":"todo"},
  42
]"#;

/// tkd's `/api/projects` shape plus unsafe and malformed items.
const PROJECTS_JSON: &str = r#"[
  {"id":"p-nixos","title":"nixos-work","root":"/home/dev/src/github/nixos-work","activity_at":"2026-11-17T10:00:00.000Z"},
  {"id":"p-nvim","title":"","root":"/home/dev/src/github/nvim/","activity_at":null},
  {"id":"p-quote","title":"Evil","root":"/tmp/it's"},
  {"id":"p-rel","title":"Relative","root":"src/x"},
  {"id":"p-nixos","title":"Duplicate","root":"/x"},
  {"title":"No id","root":"/y"},
  7
]"#;

fn projects() -> Vec<ProjectRow> {
    parse_projects(PROJECTS_JSON.as_bytes()).unwrap()
}

fn tickets() -> Vec<TicketRow> {
    parse_tickets(TICKETS_JSON.as_bytes()).unwrap()
}

fn labels(tickets: &[TicketRow], indices: &[usize]) -> Vec<String> {
    indices
        .iter()
        .map(|index| tickets[*index].label.clone())
        .collect()
}

fn list() -> TicketList {
    TicketList {
        tickets: Arc::new(tickets()),
        projects: Arc::new(projects()),
        ..TicketList::default()
    }
}

fn set_tickets() {
    fork_tickets::set_tickets_for_test(list());
}

fn picker_config(machine: &str) -> ClientShellConfig {
    let config: Config = toml::from_str(&format!(
        "[ui.threads]\nurl = \"http://127.0.0.1:9\"\nmachine = \"{machine}\"\nnew_key = \"prefix+t\"\n"
    ))
    .unwrap();
    ClientShellConfig::from_config(&config)
}

fn t3t_agent(pane: &str, workspace: &str, resume: &str, focused: bool) -> ClientShellAgent {
    ClientShellAgent {
        pane_id: pane.into(),
        workspace_id: workspace.into(),
        tab_id: format!("tab_{workspace}"),
        name: None,
        display_agent: None,
        agent: Some("t3code".into()),
        title: None,
        terminal_title: None,
        terminal_title_stripped: None,
        agent_status: AgentStatus::Idle,
        state_change_seq: 1,
        state_labels: Vec::new(),
        tokens: vec![(crate::app::FORK_RESUME_TOKEN.to_owned(), resume.to_owned())],
        focused,
    }
}

/// ws_1 plain; ws_2 owns thread th6 of t6 and has two t3t panes (pane_b
/// focused); ws_3 owns thread th11 of t11 but has no t3t pane.
fn ticket_snapshot() -> ClientShellSnapshot {
    let mut projected = snapshot();
    let base = projected.workspaces[0].clone();
    projected.workspaces = (1..=3)
        .map(|number| {
            let mut workspace = base.clone();
            workspace.workspace_id = format!("ws_{number}");
            workspace.number = number;
            workspace.label = format!("space {number}");
            workspace.focused = number == 1;
            workspace.tokens = match number {
                2 => vec![(
                    crate::app::FORK_SESSIONS_TOKEN.to_owned(),
                    "t3t -r th6".to_owned(),
                )],
                3 => vec![(
                    crate::app::FORK_SESSIONS_TOKEN.to_owned(),
                    "t3t -r th11".to_owned(),
                )],
                _ => Vec::new(),
            };
            workspace
        })
        .collect();
    projected.agents = vec![
        t3t_agent("pane_a", "ws_2", "t3t -r th6", false),
        t3t_agent("pane_b", "ws_2", "t3t -r other", true),
        t3t_agent("pane_c", "ws_3", "claude --resume x", false),
    ];
    projected
}

fn ticket_threads() -> Vec<crate::client::shell::fork_threads_feed::ThreadRow> {
    let mut rows = sample_threads();
    rows.push(thread("th6", Some("t6"), RowStatus::Ready));
    rows.push(thread("th11", Some("t11"), RowStatus::Ready));
    rows
}

fn run_command(outcome: &ClientShellInput) -> crate::api::schema::PaneRunCommandParams {
    outcome
        .actions
        .iter()
        .find_map(|action| match action {
            ClientShellAction::Endpoint { request, .. } => match &request.method {
                crate::api::schema::Method::PaneRunCommand(params) => Some(params.clone()),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected pane.run_command, got {:?}", outcome.actions))
}

fn press(state: &mut ClientShellState, code: KeyCode, modifiers: KeyModifiers) -> ClientShellInput {
    state.handle_raw_events(vec![crate::raw_input::RawInputEvent::Key(
        crate::input::TerminalKey::new(code, modifiers),
    )])
}

fn type_text(state: &mut ClientShellState, text: &str) {
    for character in text.chars() {
        press(state, KeyCode::Char(character), KeyModifiers::NONE);
    }
}

fn open_picker(state: &mut ClientShellState) {
    state.handle_input_bytes(&[0x02]);
    let outcome = state.handle_input_bytes(b"t");
    assert!(outcome.actions.is_empty(), "{:?}", outcome.actions);
    assert!(fork_tickets::picker_open());
}

fn local_state() -> ClientShellState {
    fork_threads::set_view_for_test(ticket_threads(), false);
    set_tickets();
    let mut state = ClientShellState::new(picker_config(""));
    state.config.palette = Palette::terminal();
    state.set_snapshot(Box::new(ticket_snapshot()));
    state.set_pane_surface(surface());
    state.compose(100, 30).unwrap();
    state
}

#[test]
fn tickets_decode_the_service_shape_and_drop_closed_and_unsafe_items() {
    let tickets = tickets();
    let all = (0..tickets.len()).collect::<Vec<_>>();
    // Started first (in progress/review by number desc, then other
    // statuses), then parked (todo, then draft).
    assert_eq!(labels(&tickets, &all), ["t11", "t6", "t9", "t13", "t14"]);
    let t6 = &tickets[1];
    assert_eq!(t6.title, "Accept IANA timezones");
    assert_eq!(t6.status, "in-progress");
    assert_eq!(t6.ext_ref.as_deref(), Some("redmine:3745"));
    assert_eq!(t6.dir.as_deref(), Some("/home/dev/work/t6-iana"));
    let t13 = &tickets[3];
    assert_eq!(
        t13.title, "Configurator [31mmigrate",
        "control/bidi stripped"
    );
    assert_eq!((t13.ext_ref.as_deref(), t13.dir.as_deref()), (None, None));
    assert_eq!(tickets[4].dir, None, "relative dirs are dropped");
    assert!(parse_tickets(b"{}").is_err());
}

#[test]
fn tickets_tell_reviews_of_others_from_own_work_in_review() {
    let tickets = parse_tickets(
        br#"[
          {"label":"t5","title":"a","kind":"r","status":"in-progress"},
          {"label":"t4","title":"a","kind":"r","status":"in-review"},
          {"label":"t3","title":"a","kind":"f","status":"in-review"},
          {"label":"t2","title":"a","status":"in-progress"},
          {"label":"t1","title":"a","kind":"r","status":"todo"}
        ]"#,
    )
    .unwrap();
    let texts = tickets
        .iter()
        .map(TicketRow::status_text)
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        ["reviewing", "reviewing", "in-review", "in-progress", "todo"]
    );
}

#[test]
fn tickets_park_ready_and_planning_above_todo() {
    let list = TicketList {
        tickets: parse_tickets(
            br#"[
              {"label":"t1","title":"a","status":"draft"},
              {"label":"t2","title":"a","status":"ready"},
              {"label":"t3","title":"a","status":"todo"},
              {"label":"t4","title":"a","status":"planning","dir":"/w/t4"},
              {"label":"t5","title":"a","status":"in-progress"}
            ]"#,
        )
        .unwrap()
        .into(),
        ..list()
    };
    let items = picker_items(&list, "a");
    let tickets = filter_tickets(&list.tickets, "");
    assert_eq!(
        labels(&list.tickets, &tickets),
        ["t5", "t2", "t4", "t3", "t1"]
    );
    assert_eq!(
        picker_lines(&list, &items)[..3],
        [
            PickerLine::Item(0),
            PickerLine::ParkedHeader,
            PickerLine::Item(1)
        ]
    );
}

#[test]
fn tickets_filter_on_label_title_and_ref() {
    let tickets = tickets();
    assert_eq!(labels(&tickets, &filter_tickets(&tickets, "")).len(), 5);
    assert_eq!(labels(&tickets, &filter_tickets(&tickets, "T13")), ["t13"]);
    assert_eq!(
        labels(&tickets, &filter_tickets(&tickets, "redmine")),
        ["t11", "t6"]
    );
    assert_eq!(labels(&tickets, &filter_tickets(&tickets, "3745")), ["t6"]);
    assert_eq!(
        labels(&tickets, &filter_tickets(&tickets, "iana time")),
        ["t6"]
    );
    assert!(filter_tickets(&tickets, "nothing").is_empty());
}

#[test]
fn tickets_group_parked_ones_and_projects_below_headers() {
    let list = list();
    let all = picker_items(&list, "");
    assert_eq!(
        picker_lines(&list, &all),
        [
            PickerLine::Item(0),
            PickerLine::Item(1),
            PickerLine::Item(2),
            PickerLine::ParkedHeader,
            PickerLine::Item(3),
            PickerLine::Item(4),
            PickerLine::ProjectsHeader,
            PickerLine::Item(5),
            PickerLine::Item(6),
        ]
    );
    assert_eq!(all[5], PickerItem::Project(0));
    // No parked match: no header. Only parked matches: header first.
    let started = picker_items(&list, "redmine");
    let lines = picker_lines(&list, &started);
    assert!(!lines.contains(&PickerLine::ParkedHeader));
    assert!(!lines.contains(&PickerLine::ProjectsHeader));
    let parked = picker_items(&list, "draft");
    assert_eq!(
        picker_lines(&list, &parked),
        [PickerLine::ParkedHeader, PickerLine::Item(0)]
    );
    let nvim = picker_items(&list, "nvim");
    assert_eq!(nvim, [PickerItem::Project(1)]);
    assert_eq!(
        picker_lines(&list, &nvim),
        [PickerLine::ProjectsHeader, PickerLine::Item(0)]
    );

    // In the overlay the cursor starts on the first started ticket and
    // steps over the header.
    let mut state = local_state();
    open_picker(&mut state);
    let rows = frame_rows(&state.compose(100, 30).unwrap());
    let line = |text: &str| {
        rows.iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("{text:?} not in {rows:#?}"))
    };
    assert!(line("t9 ") < line(" parked"));
    assert!(line(" parked") < line("t13"));
    assert!(line("t13") < line("t14"));
    for _ in 0..3 {
        press(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    let view = state.fork_tickets_view().unwrap();
    assert_eq!(view.items[view.selected], PickerItem::Ticket(3));
    assert_eq!(view.list.tickets[3].label, "t13");
    // The group header, not the count on the filter line.
    let projects = rows
        .iter()
        .position(|row| row.contains(" projects") && !row.contains("tickets"))
        .expect("projects header");
    assert!(line("t14") < projects);
    assert!(projects < line("nixos-work"));
}

#[test]
fn projects_decode_filter_and_quote_the_root() {
    let projects = projects();
    let ids = projects.iter().map(|p| p.id.as_str()).collect::<Vec<_>>();
    // Service order kept; unsafe roots, missing ids, repeats dropped.
    assert_eq!(ids, ["p-nixos", "p-nvim"]);
    assert_eq!(
        projects[1].title, "nvim",
        "empty title: last path component"
    );
    assert!(parse_projects(b"{}").is_err());
    assert_eq!(filter_projects(&projects, "github"), [0, 1]);
    assert_eq!(filter_projects(&projects, "NIXOS"), [0]);
    assert!(filter_projects(&projects, "t6").is_empty());
    assert_eq!(
        project_command("cd {dir} && exec t3t", "/home/dev/src/github/nvim").as_deref(),
        Some("cd '/home/dev/src/github/nvim' && exec t3t")
    );
    assert_eq!(project_command("cd {dir} && exec t3t", "/tmp/it's"), None);
    assert_eq!(project_command("cd {dir} && exec t3t", "rel"), None);
    assert_eq!(project_command("", "/x"), None);
}

#[test]
fn projects_enter_creates_a_workspace_in_the_root() {
    let mut state = local_state();
    open_picker(&mut state);
    type_text(&mut state, "nixos");
    let rows = frame_rows(&state.compose(100, 30).unwrap());
    assert!(
        rows.iter()
            .any(|row| row.contains("new workspace nixos-work in /home/dev/src/github/nixos-work")),
        "{rows:#?}"
    );
    let params = run_command(&press(&mut state, KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        params.command,
        "cd '/home/dev/src/github/nixos-work' && exec t3t"
    );
    assert_eq!(params.label.as_deref(), Some("nixos-work"));
    assert_eq!(
        params.cwd.as_deref(),
        Some("/home/dev/src/github/nixos-work")
    );
    assert_eq!((params.replace_pane_id, params.workspace_id), (None, None));
    assert!(!params.no_draft);
}

#[test]
fn projects_shift_enter_opens_the_editor_in_a_non_draft_workspace() {
    let mut state = local_state();
    open_picker(&mut state);
    type_text(&mut state, "nixos");
    let rows = frame_rows(&state.compose(100, 30).unwrap());
    assert!(
        rows.iter().any(|row| row.contains("shift+↵ editor")),
        "{rows:#?}"
    );
    let params = run_command(&press(&mut state, KeyCode::Enter, KeyModifiers::SHIFT));
    assert!(!fork_tickets::picker_open());
    assert_eq!(
        params.command,
        "cd '/home/dev/src/github/nixos-work' && exec nvim"
    );
    assert_eq!(params.label.as_deref(), Some("nixos-work"));
    assert_eq!(
        params.cwd.as_deref(),
        Some("/home/dev/src/github/nixos-work")
    );
    assert!(params.no_draft);

    // Tickets have no editor: shift+enter on one does nothing.
    let mut state = local_state();
    open_picker(&mut state);
    let outcome = press(&mut state, KeyCode::Enter, KeyModifiers::SHIFT);
    assert!(outcome.actions.is_empty());
    assert!(fork_tickets::picker_open());
}

#[test]
fn tickets_labels_are_validated_before_substitution() {
    assert!(valid_ticket_label("t13"));
    for bad in [
        "",
        "t",
        "T13",
        "t1a",
        "t-1",
        "t13 ",
        "13",
        "t1234567890",
        "t$(x)",
    ] {
        assert!(!valid_ticket_label(bad), "{bad:?}");
    }
    assert_eq!(
        ticket_command(NEW_COMMAND, "t13").as_deref(),
        Some(r#"d="$(tk dir t13)" && cd "$d" && exec t3t"#)
    );
    assert_eq!(ticket_command(NEW_COMMAND, "t13;reboot"), None);
    assert_eq!(ticket_command("", "t13"), None);
}

#[test]
fn tickets_plan_always_creates_a_workspace() {
    let tickets = tickets();
    let ticket = |label: &str| tickets.iter().find(|t| t.label == label).unwrap();
    // t6 already has a workspace with t3t panes: still a new one, in its dir.
    assert_eq!(
        plan_ticket_open(ticket("t6")),
        OpenPlan::Create {
            cwd: Some("/home/dev/work/t6-iana".into()),
            label: "t6".into()
        }
    );
    // t11's workspace has no t3t pane: a new workspace all the same.
    assert_eq!(
        plan_ticket_open(ticket("t11")),
        OpenPlan::Create {
            cwd: Some("/home/dev/work/t11".into()),
            label: "t11".into()
        }
    );
    // t13 has no dir.
    assert_eq!(
        plan_ticket_open(ticket("t13")),
        OpenPlan::Create {
            cwd: None,
            label: "t13".into()
        }
    );
}

#[test]
fn tickets_picker_filters_and_enter_runs_the_new_command() {
    let mut state = local_state();
    open_picker(&mut state);
    let rows = frame_rows(&state.compose(100, 30).unwrap());
    assert!(rows.iter().any(|row| row.contains("new thread")));
    assert!(rows
        .iter()
        .any(|row| row.contains("5 tickets · 2 projects")));
    assert!(rows.iter().any(|row| row.contains("redmine:3745")));
    // The selected ticket (t11) has a workspace, but gets a new one.
    assert!(
        rows.iter()
            .any(|row| row.contains("new workspace t11 in /home/dev/work/t11")),
        "{rows:#?}"
    );
    type_text(&mut state, "iana");
    let view = state.fork_tickets_view().unwrap();
    assert_eq!(view.items.len(), 1);
    let outcome = press(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!fork_tickets::picker_open());
    let params = run_command(&outcome);
    assert_eq!(params.command, r#"d="$(tk dir t6)" && cd "$d" && exec t3t"#);
    assert_eq!((params.replace_pane_id, params.workspace_id), (None, None));
    assert_eq!(params.label.as_deref(), Some("t6"));

    // ctrl+n moves, Enter on a parked ticket creates its workspace.
    let mut state = local_state();
    open_picker(&mut state);
    for _ in 0..3 {
        press(&mut state, KeyCode::Char('n'), KeyModifiers::CONTROL);
    }
    press(&mut state, KeyCode::Char('p'), KeyModifiers::CONTROL);
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);
    let params = run_command(&press(&mut state, KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        params.command,
        r#"d="$(tk dir t13)" && cd "$d" && exec t3t"#
    );
    assert_eq!(params.label.as_deref(), Some("t13"));
    assert_eq!(params.cwd, None);

    // Esc closes without doing anything; keys reach the pane again.
    let mut state = local_state();
    open_picker(&mut state);
    let outcome = press(&mut state, KeyCode::Esc, KeyModifiers::NONE);
    assert!(outcome.actions.is_empty());
    assert!(!fork_tickets::picker_open());
}

#[test]
fn tickets_picker_shows_loading_and_offline() {
    let mut state = local_state();
    fork_tickets::set_tickets_for_test(TicketList {
        loading: true,
        ..TicketList::default()
    });
    open_picker(&mut state);
    let rows = frame_rows(&state.compose(100, 30).unwrap());
    assert!(rows.iter().any(|row| row.contains("loading tickets")));
    fork_tickets::set_tickets_for_test(TicketList {
        offline: true,
        error: Some("connection refused".into()),
        ..TicketList::default()
    });
    let rows = frame_rows(&state.compose(100, 30).unwrap());
    assert!(rows
        .iter()
        .any(|row| row.contains("tickets unavailable: connection refused")));
    // Enter with nothing to pick keeps the picker open.
    let outcome = press(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    assert!(outcome.actions.is_empty());
    assert!(fork_tickets::picker_open());
}

#[test]
fn tickets_key_is_off_unless_configured() {
    fork_threads::set_view_for_test(ticket_threads(), false);
    set_tickets();
    let mut state = ClientShellState::new(threads_config(""));
    state.set_snapshot(Box::new(ticket_snapshot()));
    state.set_pane_surface(surface());
    state.compose(100, 30).unwrap();
    state.handle_input_bytes(&[0x02]);
    state.handle_input_bytes(b"t");
    assert!(!fork_tickets::picker_open());
}

#[test]
fn tickets_open_on_another_machine_waits_for_it() {
    fork_threads::set_view_for_test(ticket_threads(), false);
    set_tickets();
    let mut state = ClientShellState::new(picker_config("devvm"));
    let profile = SavedSshEndpoint {
        id: ProfileId::parse("0123456789abcdef0123456789abcdef").unwrap(),
        label: "devvm".into(),
        target: "dev@devvm".into(),
        session: "default".into(),
        enabled: true,
    };
    let remote = ClientEndpointId::Ssh(profile.id.clone());
    state.set_endpoint_catalog(&[profile]);
    state.set_endpoint_status(&remote, ClientEndpointStatus::Online);
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    let mut vm = ticket_snapshot();
    vm.boot_id = "vm-boot".into();
    state.set_endpoint_snapshot(&remote, Box::new(vm));
    state.compose(100, 30).unwrap();

    open_picker(&mut state);
    type_text(&mut state, "t6");
    let outcome = press(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    // The local machine is shown: switch to the VM first.
    assert!(
        matches!(outcome.actions.as_slice(), [ClientShellAction::ActivateEndpoint {
            endpoint_id,
            target: None,
        }] if *endpoint_id == remote),
        "{:?}",
        outcome.actions
    );
    assert_eq!(
        fork_threads::pending_open_for_test(),
        Some((remote.clone(), OpenTarget::NewForTicket("t6".into())))
    );

    // Not ready yet: the tick does nothing.
    let mut outcome = ClientShellInput::default();
    state.fork_threads_tick(true, &mut outcome);
    assert!(outcome.actions.is_empty());
    assert!(fork_threads::pending_open_for_test().is_some());

    // The VM is shown and its surface is up.
    assert!(state.activate_endpoint_projection(&remote));
    let mut vm_surface = surface();
    vm_surface.boot_id = "vm-boot".into();
    state.set_pane_surface(vm_surface);
    set_tickets();
    // Shown, but the input fence is still closed: the open stays pending.
    let mut outcome = ClientShellInput::default();
    state.fork_threads_tick(false, &mut outcome);
    assert!(outcome.actions.is_empty(), "{:?}", outcome.actions);
    assert!(fork_threads::pending_open_for_test().is_some());

    // The fence opened: the tick finishes the open.
    let mut outcome = ClientShellInput::default();
    state.fork_threads_tick(true, &mut outcome);
    let params = run_command(&outcome);
    assert_eq!(params.command, r#"d="$(tk dir t6)" && cd "$d" && exec t3t"#);
    assert_eq!((params.replace_pane_id, params.workspace_id), (None, None));
    assert_eq!(params.label.as_deref(), Some("t6"));
    assert_eq!(fork_threads::pending_open_for_test(), None);
}
