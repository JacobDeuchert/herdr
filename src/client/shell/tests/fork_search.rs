//! fork: FORK.md 0005, thread search dialog.
use super::fork_threads::{agent, sample_threads, thread};
use super::*;
use crate::client::shell::fork_search::{
    self, answer_for_test, highlight, query_terms, search_open, MatchSource, SearchHit,
};
use crate::client::shell::fork_threads::{self, OpenTarget};
use crate::client::shell::fork_threads_feed::{fetch_search, parse_search, HttpUrl, RowStatus};
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

/// tkd's `/api/search` shape, plus unsafe and malformed items.
const SEARCH_JSON: &str = r#"[
  {"id":"th-title","ticket":{"id":13,"label":"t13","title":"x"},"status":"idle","agent":"codex","model":"gpt-5",
   "title":"Quokka import","branch":"jd/quokka","cwd":"/work/a","inbox":{"listed":true,"project_title":"ui"},
   "match":{"source":null,"snippet":null,"message_at":null}},
  {"id":"th-old","ticket":null,"status":"done","agent":"claudeAgent","model":"opus","title":"Unrelated",
   "branch":null,"cwd":"/work/old","inbox":{"listed":true,"settled":true},
   "match":{"source":"user","snippet":"feed\nthe \u001b[31mQuokka\u202e now","message_at":"1970-01-01T00:00:01Z"}},
  {"id":"th-old","title":"Repeat","match":{}},
  {"id":"x; reboot","title":"Evil","match":{"source":"user","snippet":"quokka"}},
  7
]"#;

fn hits() -> Vec<SearchHit> {
    parse_search(SEARCH_JSON.as_bytes()).unwrap()
}

fn config_for(url: &str, machine: &str) -> ClientShellConfig {
    let config: Config = toml::from_str(&format!(
        "[ui.threads]\nurl = \"{url}\"\nmachine = \"{machine}\"\nsearch_key = \"prefix+s\"\n"
    ))
    .unwrap();
    ClientShellConfig::from_config(&config)
}

fn state_for(url: &str) -> ClientShellState {
    fork_threads::set_view_for_test(sample_threads(), false);
    let mut state = ClientShellState::new(config_for(url, ""));
    state.config.palette = Palette::terminal();
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.compose(120, 36).unwrap();
    state
}

fn local_state() -> ClientShellState {
    // Port 9 (discard) on loopback: nothing answers.
    state_for("http://127.0.0.1:9")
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

fn open_search(state: &mut ClientShellState) {
    state.handle_input_bytes(&[0x02]);
    let outcome = state.handle_input_bytes(b"s");
    assert!(outcome.actions.is_empty(), "{:?}", outcome.actions);
    assert!(search_open());
    assert!(state.overlay.is_none(), "not the settings");
}

fn screen(state: &mut ClientShellState) -> String {
    frame_rows(&state.compose(120, 36).unwrap()).join("\n")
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

#[test]
fn search_decodes_hits_and_drops_unsafe_ones() {
    let hits = hits();
    let ids = hits.iter().map(|h| h.row.id.as_str()).collect::<Vec<_>>();
    assert_eq!(ids, ["th-title", "th-old"], "rank order kept");
    assert_eq!(hits[0].excerpt, None);
    assert_eq!(hits[0].row.inbox.project_title, "ui");
    assert_eq!(
        hits[1].excerpt,
        Some((MatchSource::User, "feed the [31mQuokka now".into())),
        "one line, control and bidi characters stripped"
    );
    assert_eq!(hits[1].message_at, Some(1_000));
    assert_eq!(hits[1].row.cwd, "/work/old");
    assert!(parse_search(b"{}").is_err());
}

#[test]
fn search_highlights_the_terms() {
    assert_eq!(query_terms(r#"Foo "Bar  baz" x"#), ["foo", "bar  baz", "x"]);
    assert_eq!(query_terms(r#"open "quote"#), ["open", "quote"]);
    let run = |text: &str, mark| (text.to_owned(), mark);
    assert_eq!(
        highlight("Größe größer", &["größe".into()]),
        [
            run("Größe", true),
            run(" ", false),
            run("größe", true),
            run("r", false)
        ]
    );
    assert_eq!(highlight("ab", &["abc".into()]), [run("ab", false)]);
    assert!(highlight("", &["a".into()]).is_empty());
}

#[test]
fn search_shows_hits_and_enter_opens_a_thread_the_list_lacks() {
    let mut state = local_state();
    open_search(&mut state);
    assert!(screen(&mut state).contains("search threads"));
    type_text(&mut state, "quokka");
    assert!(screen(&mut state).contains("searching…"));
    // No answer yet: Enter does nothing.
    assert!(press(&mut state, KeyCode::Enter, KeyModifiers::NONE)
        .actions
        .is_empty());
    answer_for_test(Ok(hits()));
    let shown = screen(&mut state);
    for text in [
        "2 threads",
        "t13 Quokka import",
        "codex · jd/quokka",
        "you: feed the",
        "open in new workspace t13",
    ] {
        assert!(shown.contains(text), "{text:?} not in\n{shown}");
    }
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press(&mut state, KeyCode::Down, KeyModifiers::NONE);
    let params = run_command(&press(&mut state, KeyCode::Enter, KeyModifiers::NONE));
    assert!(!search_open());
    assert_eq!(params.command, "t3t -r th-old");
    assert_eq!(params.label.as_deref(), Some("Unrelated"));
    assert_eq!(params.cwd.as_deref(), Some("/work/old"));
}

#[test]
fn search_enter_focuses_the_pane_that_shows_the_thread() {
    let mut state = local_state();
    let mut projected = snapshot();
    let workspace = projected.workspaces[0].workspace_id.clone();
    projected.workspaces[0].tokens = vec![(
        crate::app::FORK_SESSIONS_TOKEN.to_owned(),
        "t3t -r th-old".to_owned(),
    )];
    projected.agents = vec![agent("pane_x", &workspace, Some("t3t -r th-old"), true)];
    state.set_snapshot(Box::new(projected));
    open_search(&mut state);
    type_text(&mut state, "quokka");
    answer_for_test(Ok(hits()));
    press(&mut state, KeyCode::Char('n'), KeyModifiers::CONTROL);
    assert!(screen(&mut state).contains("go to its open pane"));
    let outcome = press(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    let actions = format!("{:?}", outcome.actions);
    assert!(
        actions.contains("pane_x") && !actions.contains("PaneRunCommand"),
        "{actions}"
    );
}

#[test]
fn search_never_opens_a_hit_of_an_earlier_query() {
    let mut state = local_state();
    open_search(&mut state);
    type_text(&mut state, "quokka");
    answer_for_test(Ok(hits()));
    type_text(&mut state, "s");
    let shown = screen(&mut state);
    assert!(shown.contains("searching…") && shown.contains("Quokka import"));
    assert!(press(&mut state, KeyCode::Enter, KeyModifiers::NONE)
        .actions
        .is_empty());
    assert!(search_open());
    answer_for_test(Ok(Vec::new()));
    assert!(screen(&mut state).contains("nothing matches"));
    let outcome = press(&mut state, KeyCode::Esc, KeyModifiers::NONE);
    assert!(outcome.actions.is_empty());
    assert!(!search_open());
}

#[test]
fn search_key_is_off_unless_configured() {
    let mut state = ClientShellState::new(super::fork_threads::threads_config(""));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.compose(100, 30).unwrap();
    state.handle_input_bytes(&[0x02]);
    state.handle_input_bytes(b"s");
    assert!(!search_open());
    assert!(state.overlay.is_some(), "upstream's settings");
}

#[test]
fn search_open_waits_for_another_machine() {
    let mut state = ClientShellState::new(config_for("http://127.0.0.1:9", "devvm"));
    let profile = crate::client::endpoint::SavedSshEndpoint {
        id: crate::client::endpoint::ProfileId::parse("0123456789abcdef0123456789abcdef").unwrap(),
        label: "devvm".into(),
        target: "dev@devvm".into(),
        session: "default".into(),
        enabled: true,
    };
    let remote = ClientEndpointId::Ssh(profile.id.clone());
    state.set_endpoint_catalog(&[profile]);
    state.set_endpoint_status(
        &remote,
        crate::client::endpoint::ClientEndpointStatus::Online,
    );
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    let mut vm = snapshot();
    vm.boot_id = "vm-boot".into();
    state.set_endpoint_snapshot(&remote, Box::new(vm));
    let row = thread("far", None, RowStatus::Ready);
    state.fork_search_open(row.clone(), &mut ClientShellInput::default());
    assert_eq!(
        fork_threads::pending_open_for_test(),
        Some((remote.clone(), OpenTarget::SearchHit(Box::new(row))))
    );
    assert!(state.activate_endpoint_projection(&remote));
    let mut vm_surface = surface();
    vm_surface.boot_id = "vm-boot".into();
    state.set_pane_surface(vm_surface);
    let mut outcome = ClientShellInput::default();
    state.fork_threads_tick(true, &mut outcome);
    assert_eq!(run_command(&outcome).command, "t3t -r far");
}

/// Answers each request with `status` and the search JSON; returns the URL
/// and the request lines as they come.
fn stub(status: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (send, requests) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().unwrap().unwrap();
            for line in lines {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            // The thread list reader asks for /api/events.
            if first.contains("/api/search") && send.send(first).is_err() {
                return;
            }
            let _ = write!(stream, "HTTP/1.0 {status}\r\n\r\n{SEARCH_JSON}");
        }
    });
    (url, requests)
}

#[test]
fn search_sends_the_query_after_a_typing_pause() {
    let (url, requests) = stub("200 OK");
    let mut state = state_for(&url);
    open_search(&mut state);
    type_text(&mut state, "a b&ü");
    // Still typing: nothing is sent.
    state.fork_threads_tick(true, &mut ClientShellInput::default());
    assert!(requests.try_recv().is_err());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !screen(&mut state).contains("2 threads") {
        assert!(Instant::now() < deadline, "no answer");
        std::thread::sleep(Duration::from_millis(20));
        state.fork_threads_tick(true, &mut ClientShellInput::default());
    }
    assert_eq!(
        requests.try_recv().unwrap(),
        "GET /api/search?q=a%20b%26%C3%BC HTTP/1.0"
    );
    assert!(requests.try_recv().is_err(), "one request");
}

#[test]
fn search_reports_a_failing_service_without_the_query() {
    let (url, _requests) = stub("503 Service Unavailable");
    let error = fetch_search(&HttpUrl::parse(&url).unwrap(), "quokka").unwrap_err();
    assert_eq!(error, "HTTP 503");
    let mut state = local_state();
    open_search(&mut state);
    type_text(&mut state, "quokka");
    answer_for_test(Err(error));
    assert!(screen(&mut state).contains("search failed: HTTP 503"));
    // Enter asks again.
    press(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    assert!(screen(&mut state).contains("searching…"));
    fork_search::close_search();
}
