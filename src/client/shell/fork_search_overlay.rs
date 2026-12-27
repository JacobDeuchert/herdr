//! fork: thread search overlay (FORK.md 0005). Drawn with the same panel,
//! search line and selection as the ticket picker; each hit takes two lines,
//! the thread and the excerpt that matched.

use super::*;
use crate::client::shell::fork_search::{highlight, MatchSource, SearchHit, SearchView};
use crate::client::shell::fork_threads_inbox::relative_time;

const HIT_LINES: usize = 2;

/// Draws `text` with the matching parts in `marked`, cut at `width`.
fn put_highlighted(
    b: &mut Buffer,
    (x, y, width): (u16, u16, u16),
    text: &str,
    terms: &[String],
    style: Style,
    marked: Style,
) {
    let end = x + width;
    let mut x = x;
    for (run, mark) in highlight(text, terms) {
        if x >= end {
            break;
        }
        put_text(b, x, y, end - x, &run, if mark { marked } else { style });
        x = x.saturating_add(display_width(&run));
    }
}

/// `project · 3d` on the right of a hit.
fn hit_meta(hit: &SearchHit, now: i64) -> String {
    let at = hit.message_at.or(hit.row.inbox.activity_at);
    [
        hit.row.inbox.project_title.clone(),
        at.map(|at| relative_time(at, now)).unwrap_or_default(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

fn render_hit(
    b: &mut Buffer,
    rect: Rect,
    hit: &SearchHit,
    view: &SearchView,
    selected: bool,
    p: &Palette,
) {
    let base = Style::default().bg(p.panel_bg);
    let (title, meta, excerpt, marked) = if selected {
        let style = Style::default().fg(contrast(p)).bg(p.accent);
        (
            style.add_modifier(Modifier::BOLD),
            style,
            style,
            style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
    } else {
        (
            base.fg(p.text),
            base.fg(p.overlay0),
            base.fg(p.subtext0),
            base.fg(p.accent).add_modifier(Modifier::BOLD),
        )
    };
    b.set_style(rect, title);
    let right = hit_meta(hit, view.now);
    let right_width = (display_width(&right) + 2).min(rect.width / 2);
    let mut x = rect.x + 1;
    if let Some(ticket) = &hit.row.ticket {
        put_text(b, x, rect.y, rect.width / 4, &ticket.label, meta);
        x += (display_width(&ticket.label) + 1).min(rect.width / 4);
    }
    put_highlighted(
        b,
        (
            x,
            rect.y,
            rect.right().saturating_sub(x).saturating_sub(right_width),
        ),
        hit.row.display_title(),
        &view.terms,
        title,
        marked,
    );
    put_right_text(
        b,
        Rect::new(
            rect.right().saturating_sub(right_width),
            rect.y,
            right_width.saturating_sub(1),
            1,
        ),
        rect.y,
        &right,
        meta,
    );
    if rect.height < 2 {
        return;
    }
    let y = rect.y + 1;
    let (x, width) = (rect.x + 3, rect.width.saturating_sub(4));
    let Some((source, text)) = &hit.excerpt else {
        let branch = &hit.row.branch;
        let about = if branch.is_empty() {
            hit.row.agent.clone()
        } else {
            format!("{} · {branch}", hit.row.agent)
        };
        put_highlighted(b, (x, y, width), &about, &view.terms, meta, marked);
        return;
    };
    let (who, color) = match source {
        MatchSource::User => ("you: ", p.teal),
        MatchSource::Agent => ("agent: ", p.overlay0),
    };
    let who_style = if selected { meta } else { base.fg(color) };
    put_text(b, x, y, width, who, who_style);
    let who_width = display_width(who);
    put_highlighted(
        b,
        (x + who_width, y, width.saturating_sub(who_width)),
        text,
        &view.terms,
        excerpt,
        marked,
    );
}

/// Draws the dialog centred over `b`. Returns the popup area and the text
/// cursor of the search line.
pub(crate) fn fork_render_search(
    b: &mut Buffer,
    view: &SearchView,
    p: &Palette,
) -> Option<(Rect, Option<crate::protocol::CursorState>)> {
    for y in b.area.y..b.area.bottom() {
        for x in b.area.x..b.area.right() {
            let c = &mut b[(x, y)];
            c.set_style(c.style().add_modifier(Modifier::DIM));
        }
    }
    // A fixed size: the dialog must not jump while results come and go.
    let popup = popup(b.area, 110, 32)?;
    let inner = panel(b, popup, p.accent, p.panel_bg)?;
    let base = Style::default().bg(p.panel_bg);
    put_text(
        b,
        inner.x,
        inner.y,
        inner.width,
        "search threads",
        base.fg(p.text).add_modifier(Modifier::BOLD),
    );
    let search = Rect::new(inner.x, inner.y + 1, inner.width, 1);
    let count = if view.searching {
        "searching…".to_owned()
    } else if !view.searchable || view.error.is_some() {
        String::new()
    } else if view.hits.len() == 1 {
        "1 thread".to_owned()
    } else {
        format!("{} threads", view.hits.len())
    };
    put_text(b, search.x, search.y, search.width, " / ", base.fg(p.text));
    let query_width = search.width.saturating_sub(4 + display_width(&count));
    let cursor = text_editor::render(
        b,
        Rect::new(search.x + 3, search.y, query_width, 1),
        &view.query,
        base.fg(p.text),
    );
    if view.query.is_empty() {
        put_text(
            b,
            search.x + 4,
            search.y,
            query_width.saturating_sub(1),
            "words in messages or titles, \"exact phrase\"",
            base.fg(p.overlay0),
        );
    }
    put_right_text(b, search, search.y, &count, base.fg(p.overlay0));
    put_text(
        b,
        inner.x,
        inner.y + 2,
        inner.width,
        &"─".repeat(inner.width as usize),
        base.fg(p.surface1),
    );
    let body = Rect::new(
        inner.x,
        inner.y + 3,
        inner.width,
        inner.height.saturating_sub(5),
    );
    let visible = (body.height as usize / HIT_LINES).max(1);
    let start = view.selected.saturating_sub(visible - 1);
    for (slot, (index, hit)) in view
        .hits
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        let rect = Rect::new(
            body.x,
            body.y + (slot * HIT_LINES) as u16,
            body.width,
            HIT_LINES as u16,
        )
        .intersection(body);
        if !rect.is_empty() {
            render_hit(b, rect, hit, view, index == view.selected, p);
        }
    }
    let message = if let Some(error) = view.error.as_deref().filter(|_| !view.searching) {
        Some(format!(" search failed: {error} · enter retries"))
    } else if view.searchable && !view.searching && view.hits.is_empty() {
        Some(" nothing matches".to_owned())
    } else {
        None
    };
    if let Some(message) = message {
        put_text(b, body.x, body.y, body.width, &message, base.fg(p.overlay0));
    }
    if let Some(action) = view
        .action
        .as_deref()
        .filter(|action| !action.is_empty() && !view.searching)
    {
        put_text(
            b,
            inner.x,
            inner.bottom().saturating_sub(2),
            inner.width,
            &format!(" ↵ {action}"),
            base.fg(p.subtext0),
        );
    }
    put_text(
        b,
        inner.x,
        inner.bottom().saturating_sub(1),
        inner.width,
        " type to search · ↑↓/ctrl+n/p move · enter open · esc close",
        base.fg(p.overlay0),
    );
    Some((popup, cursor))
}
