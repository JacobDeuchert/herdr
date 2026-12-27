//! fork: thread search dialog (FORK.md 0005).
//!
//! `[ui.threads] search_key` opens a modal dialog that searches the messages
//! and titles of all t3code threads (`GET <url>/api/search?q=…`). Results
//! follow the typing: a pause in it sends the query from a background thread,
//! one request at a time, and the client timer picks up the answer.
//! Up/down (also ctrl+n/ctrl+p) move, Enter opens the thread like its sidebar
//! row does, Esc closes.
//!
//! A hit carries its whole session, because the sidebar's thread list is
//! capped and search is mostly for threads that are old.
//!
//! Like the ticket picker, the dialog lives in a process-wide cell and is
//! hooked in through the picker's hooks, so upstream code stays untouched.

use super::fork_threads::{self, OpenPlan, OpenTarget};
use super::fork_threads_feed::{fetch_search, HttpUrl, ThreadRow};
use super::text_editor::TextEditor;
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Typing pause before a query is sent.
const DEBOUNCE: Duration = Duration::from_millis(150);
/// t3code rejects shorter queries.
const MIN_QUERY_CHARS: usize = 2;
/// t3code's own limit.
const MAX_QUERY_CHARS: usize = 200;

/// Who wrote the message a hit matched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchSource {
    User,
    Agent,
}

/// One thread that matches, sanitized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchHit {
    pub(crate) row: ThreadRow,
    /// The matching message's excerpt; `None` when only the title, branch or
    /// ticket matches.
    pub(crate) excerpt: Option<(MatchSource, String)>,
    /// When the matching message was written, Unix ms.
    pub(crate) message_at: Option<i64>,
}

/// The lower-cased terms of a query; a "quoted phrase" is one term.
pub(crate) fn query_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for (index, part) in query.split('"').enumerate() {
        if index % 2 == 1 {
            terms.push(part.trim().to_lowercase());
        } else {
            terms.extend(part.split_whitespace().map(str::to_lowercase));
        }
    }
    terms.retain(|term| !term.is_empty());
    terms
}

/// Splits `text` into runs, each with whether it matches one of `terms`
/// (case-insensitively).
pub(crate) fn highlight(text: &str, terms: &[String]) -> Vec<(String, bool)> {
    let fold = |character: char| character.to_lowercase().next().unwrap_or(character);
    let characters = text.chars().collect::<Vec<_>>();
    let folded = characters.iter().copied().map(fold).collect::<Vec<_>>();
    let mut marked = vec![false; characters.len()];
    for term in terms {
        let term = term.chars().map(fold).collect::<Vec<_>>();
        if term.is_empty() {
            continue;
        }
        for start in 0..(folded.len() + 1).saturating_sub(term.len()) {
            if folded[start..start + term.len()] == term[..] {
                marked[start..start + term.len()].fill(true);
            }
        }
    }
    let mut runs: Vec<(String, bool)> = Vec::new();
    for (character, mark) in characters.into_iter().zip(marked) {
        match runs.last_mut() {
            Some((run, last)) if *last == mark => run.push(character),
            _ => runs.push((character.to_string(), mark)),
        }
    }
    runs
}

#[derive(Debug, Default)]
struct SearchDialog {
    /// Tells an answer for this dialog from one for an earlier one.
    id: u64,
    query: TextEditor,
    selected: usize,
    /// When to send the query; `None` when nothing changed since.
    due: Option<Instant>,
    in_flight: bool,
    /// The query `hits` and `error` answer.
    answered: Option<String>,
    hits: Arc<Vec<SearchHit>>,
    error: Option<String>,
    /// An answer arrived since the last client tick.
    arrived: bool,
}

impl SearchDialog {
    /// The query as it is sent, or `None` while it is too short.
    fn wanted(&self) -> Option<String> {
        let query = self
            .query
            .trim()
            .chars()
            .take(MAX_QUERY_CHARS)
            .collect::<String>();
        (query.chars().count() >= MIN_QUERY_CHARS).then_some(query)
    }

    fn edited(&mut self) {
        self.selected = 0;
        self.due = Some(Instant::now() + DEBOUNCE);
    }

    /// The hits belong to what is typed now, not to an earlier query.
    fn current(&self) -> bool {
        self.answered == self.wanted()
    }

    /// The query to send now, if any. Returns whether the dialog changed too.
    fn take_due(&mut self, now: Instant) -> (Option<String>, bool) {
        // One request at a time: t3code's search blocks its database.
        if self.in_flight || self.due.is_none_or(|due| due > now) {
            return (None, false);
        }
        self.due = None;
        if self.current() {
            return (None, false);
        }
        let Some(query) = self.wanted() else {
            self.answered = None;
            self.hits = Arc::default();
            self.error = None;
            return (None, true);
        };
        self.in_flight = true;
        (Some(query), false)
    }

    fn answer(&mut self, query: String, result: Result<Vec<SearchHit>, String>) {
        self.in_flight = false;
        self.arrived = true;
        self.answered = Some(query);
        self.selected = 0;
        match result {
            Ok(hits) => {
                self.hits = Arc::new(hits);
                self.error = None;
            }
            Err(error) => {
                self.hits = Arc::default();
                self.error = Some(error);
            }
        }
    }
}

static DIALOG: Mutex<Option<SearchDialog>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub(super) fn close_search() {
    if let Ok(mut dialog) = DIALOG.lock() {
        *dialog = None;
    }
}

pub(super) fn search_open() -> bool {
    DIALOG.lock().is_ok_and(|dialog| dialog.is_some())
}

/// Text-commit and paste hook. Returns false when the dialog is closed.
pub(super) fn insert_search_text(text: &str) -> bool {
    let Ok(mut guard) = DIALOG.lock() else {
        return false;
    };
    let Some(dialog) = guard.as_mut() else {
        return false;
    };
    if dialog.query.insert(text) {
        dialog.edited();
    }
    true
}

fn deliver(id: u64, query: String, result: Result<Vec<SearchHit>, String>) {
    if let Ok(mut guard) = DIALOG.lock() {
        if let Some(dialog) = guard.as_mut().filter(|dialog| dialog.id == id) {
            dialog.answer(query, result);
        }
    }
}

/// Test seam: answers what is typed now, as the service would.
#[cfg(test)]
pub(super) fn answer_for_test(result: Result<Vec<SearchHit>, String>) {
    let mut guard = DIALOG.lock().unwrap();
    let dialog = guard.as_mut().expect("search dialog open");
    dialog.due = None;
    let query = dialog.wanted().expect("a query long enough to send");
    dialog.answer(query, result);
}

/// Everything the overlay draws.
pub(super) struct SearchView {
    pub(super) query: TextEditor,
    pub(super) hits: Arc<Vec<SearchHit>>,
    pub(super) selected: usize,
    /// Terms of the query the hits answer.
    pub(super) terms: Vec<String>,
    /// The query is long enough to search.
    pub(super) searchable: bool,
    /// An answer to what is typed now is still coming.
    pub(super) searching: bool,
    pub(super) error: Option<String>,
    /// What Enter does for the selected hit, in words.
    pub(super) action: Option<String>,
    pub(super) now: i64,
}

impl ClientShellState {
    /// Opens the dialog when `key` is `search_key`. Returns true when it was.
    pub(super) fn fork_search_key(
        &mut self,
        key: &crate::input::TerminalKey,
        dispatch: crate::input::KeybindDispatch,
        outcome: &mut ClientShellInput,
    ) -> bool {
        let Some(keys) = self.config.threads.search_key.as_ref() else {
            return false;
        };
        let matched = match dispatch {
            crate::input::KeybindDispatch::Direct => keys.matches_direct_key(key),
            crate::input::KeybindDispatch::Prefix => keys.matches_prefix_key(key),
        };
        if matched && self.overlay.is_none() {
            if let Ok(mut dialog) = DIALOG.lock() {
                *dialog = Some(SearchDialog {
                    id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                    ..SearchDialog::default()
                });
            }
            outcome.repaint = true;
        }
        matched
    }

    /// Input hook while the dialog is open: takes every key. Returns false
    /// when it is closed.
    pub(super) fn fork_search_dialog_key(
        &mut self,
        key: &crate::input::TerminalKey,
        outcome: &mut ClientShellInput,
    ) -> bool {
        use crossterm::event::{KeyEventKind, KeyModifiers};
        if !search_open() {
            return false;
        }
        if self.config.threads.search_key.is_none() || self.overlay.is_some() {
            close_search();
            outcome.repaint = true;
            return false;
        }
        if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)) {
            return true;
        }
        let Ok(mut guard) = DIALOG.lock() else {
            return true;
        };
        let Some(dialog) = guard.as_mut() else {
            return true;
        };
        outcome.repaint = true;
        let (code, modifiers) = crate::config::normalize_key_combo((key.code, key.modifiers));
        let ctrl = modifiers == KeyModifiers::CONTROL;
        let plain = modifiers.is_empty();
        match code {
            KeyCode::Esc => *guard = None,
            KeyCode::Char('c') if ctrl => *guard = None,
            KeyCode::Up if plain => dialog.selected = dialog.selected.saturating_sub(1),
            KeyCode::Char('p') if ctrl => dialog.selected = dialog.selected.saturating_sub(1),
            KeyCode::Down if plain => {
                dialog.selected = (dialog.selected + 1).min(dialog.hits.len().saturating_sub(1))
            }
            KeyCode::Char('n') if ctrl => {
                dialog.selected = (dialog.selected + 1).min(dialog.hits.len().saturating_sub(1))
            }
            // Enter retries a failed search, and never opens a hit of an
            // earlier query.
            KeyCode::Enter if plain && dialog.error.is_some() => {
                dialog.answered = None;
                dialog.error = None;
                dialog.due = Some(Instant::now());
            }
            KeyCode::Enter if plain => {
                let hit = dialog
                    .current()
                    .then(|| dialog.hits.get(dialog.selected).cloned())
                    .flatten();
                if let Some(hit) = hit {
                    *guard = None;
                    drop(guard);
                    self.fork_search_open(hit.row, outcome);
                }
            }
            _ => {
                if dialog.query.handle_key(key) == Some(true) {
                    dialog.edited();
                }
            }
        }
        true
    }

    /// Mouse hook: modal like the ticket picker; a click closes it. Returns
    /// false when the dialog is closed.
    pub(super) fn fork_search_mouse(
        &mut self,
        mouse: &crossterm::event::MouseEvent,
        outcome: &mut ClientShellInput,
    ) -> bool {
        if !search_open() {
            return false;
        }
        if matches!(mouse.kind, crossterm::event::MouseEventKind::Down(_)) {
            close_search();
            outcome.repaint = true;
        }
        true
    }

    /// Client timer hook: sends the query once typing pauses and repaints
    /// when an answer arrived.
    pub(super) fn fork_search_tick(&mut self, outcome: &mut ClientShellInput) {
        let Ok(mut guard) = DIALOG.lock() else {
            return;
        };
        let Some(dialog) = guard.as_mut() else {
            return;
        };
        outcome.repaint |= std::mem::take(&mut dialog.arrived);
        let (query, changed) = dialog.take_due(Instant::now());
        outcome.repaint |= changed;
        let Some(query) = query else {
            return;
        };
        let id = dialog.id;
        let url = self.config.threads.url.clone();
        let sent = query.clone();
        let spawned = crate::thread_spawn::spawn_named("herdr-search", move || {
            let result = HttpUrl::parse(&url).and_then(|url| fetch_search(&url, &sent));
            deliver(id, sent, result);
        });
        if let Err(error) = spawned {
            dialog.answer(query, Err(format!("could not start search: {error}")));
        }
    }

    /// The listed threads plus `row`, which the capped list may lack.
    fn fork_search_rows(row: &ThreadRow) -> Vec<ThreadRow> {
        let mut rows = fork_threads::view().rows.to_vec();
        if !rows.iter().any(|listed| listed.id == row.id) {
            rows.push(row.clone());
        }
        rows
    }

    /// Opens a found thread on the thread machine, like its sidebar row.
    pub(super) fn fork_search_open(&mut self, row: ThreadRow, outcome: &mut ClientShellInput) {
        let rows = Self::fork_search_rows(&row);
        let thread_id = row.id.clone();
        self.fork_threads_open_from(
            &rows,
            &thread_id,
            OpenTarget::SearchHit(Box::new(row)),
            outcome,
        );
    }

    fn fork_search_action(&self, row: &ThreadRow) -> String {
        let threads = &self.config.threads;
        let Some(endpoint_id) =
            fork_threads::machine_endpoint_id(&threads.machine, &self.endpoints)
        else {
            return format!("no saved machine labelled \"{}\"", threads.machine);
        };
        let Some(snapshot) = self.fork_threads_snapshot(&endpoint_id) else {
            return "thread machine not connected".into();
        };
        let rows = Self::fork_search_rows(row);
        match fork_threads::plan_open(snapshot, &threads.template, &rows, &row.id) {
            Some(OpenPlan::FocusPane(_)) => "go to its open pane".into(),
            Some(OpenPlan::AddTo(_)) => "open in its workspace".into(),
            Some(OpenPlan::Create { label, .. }) => format!("open in new workspace {label}"),
            None => String::new(),
        }
    }

    /// The dialog as the overlay draws it, `None` when closed.
    pub(super) fn fork_search_view(&self) -> Option<SearchView> {
        let guard = DIALOG.lock().ok()?;
        let dialog = guard.as_ref()?;
        let selected = dialog.selected.min(dialog.hits.len().saturating_sub(1));
        let searchable = dialog.wanted().is_some();
        Some(SearchView {
            query: dialog.query.clone(),
            selected,
            terms: query_terms(dialog.answered.as_deref().unwrap_or_default()),
            searchable,
            searching: searchable && !dialog.current(),
            error: dialog.error.clone(),
            action: dialog
                .hits
                .get(selected)
                .map(|hit| self.fork_search_action(&hit.row)),
            hits: Arc::clone(&dialog.hits),
            now: super::fork_threads_inbox::now_millis(),
        })
    }

    /// Composition hook: draws the dialog over everything else.
    pub(super) fn fork_search_compose(
        &self,
        frame: &mut FrameData,
        occlusion: &mut crate::kitty_graphics::surface::Occlusion,
    ) {
        if self.overlay.is_some() {
            return;
        }
        let Some(view) = self.fork_search_view() else {
            return;
        };
        let Some(mut buffer) = frame.to_ratatui_buffer() else {
            return;
        };
        if let Some((area, cursor)) =
            render::fork_render_search(&mut buffer, &view, &self.config.palette)
        {
            occlusion.cover(area);
            frame.replace_from_ratatui_buffer_preserving_effects(&buffer, cursor);
        }
    }
}
