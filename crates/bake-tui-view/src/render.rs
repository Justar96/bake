//! Draws [`State`] into a Ratatui frame. Rows from the top: body, gap, notice,
//! the approval panel while a request waits, the bar while the tray's scope
//! names itself there, the composer box (top edge, draft rows, bottom edge),
//! the tasks' standing row (subagents and background shells,
//! [`crate::tasks`]), the tray, where their list, one agent, or one shell
//! opens while it holds the keyboard, and the status line, last, in the
//! heights [`crate::layout::plan`] grants them. The body always draws the
//! transcript. The activity, what runs or how the last turn ended, is on the
//! box's top edge, so it takes no row of its own and stays in sight while the
//! transcript is scrolled.

use ratatui_core::buffer::Buffer;
use ratatui_core::layout::{Position, Rect};
use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::terminal::Frame;
use ratatui_core::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::activity::{self, Hue, Tones};
use crate::agents;
use crate::cards;
use crate::completion;
use crate::composer::{self, Edge};
use crate::copy;
use crate::dialog::{
    Dialog, DialogKeys, DialogKind, InfoLine, ListLine, QuestionDialog, SearchOrder,
};
use crate::editor::{self, display};
use crate::frame::{FrameStyle, Glyphs};
use crate::jobs;
use crate::layout::{self, Needs};
use crate::mention::PathKind;
use crate::mode::{self, HINT_MIN_COLUMNS};
use crate::palette::Token;
use crate::runtime::{Approval, Target};
use crate::selection::line_columns;
use crate::state::{
    ActivityKind, ApprovalChoice, Area, DraftSpot, FileMenu, Focus, Notice, Outcome, ScrollTrack,
    Spot, State, approval_choices,
};
use crate::status::{self, Tone};
use crate::tasks;
use crate::transcript::{self, Look};

/// Cells between the terminal's edges and rows drawn outside the box, so
/// they align with the box's contents.
const INSET: u16 = 2;
/// Transcript rows retained in the inline live region before the controls.
const INLINE_BODY_ROWS: u16 = 8;

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

fn accent() -> Style {
    Style::new().fg(Color::Cyan)
}

/// Draws one frame, records its interaction geometry, and follows the draft
/// caret within the composer rows this frame grants it.
pub fn render(app: &mut State, frame: &mut Frame) {
    render_region(app, frame, None, frame.area().height);
}

/// Draws the existing preview components in an inline held region. Settled
/// rows already in terminal scrollback are excluded while following output.
pub fn render_inline(app: &mut State, frame: &mut Frame, published: usize, terminal_height: u16) {
    render_region(app, frame, Some(published), terminal_height);
}

fn needs(app: &State, width: u16, height: u16) -> Needs {
    let geometry = composer::geometry(width);
    let draft = editor::layout(app.draft.text(), app.draft.caret(), geometry.wrap_width);
    Needs {
        draft_rows: u16::try_from(draft.rows.len()).unwrap_or(u16::MAX),
        // Only the opened task/crew views have a breadcrumb bar above the
        // composer; the tasks list keeps its key hints inside the tray.
        bar: app.focus.in_tray() && app.focus != Focus::Tasks,
        status: true,
        readings: status::has_readings(&app.status),
        // The row shows the tasks while the runtime reports any, and stays
        // over the tray while it is open.
        standing: app.tasks_row() || app.focus.in_tray(),
        // The open tray lists the running tasks itself.
        running: if app.focus.in_tray() {
            0
        } else {
            tasks::wanted_rows(app.running_tasks().len(), usize::from(width)) as u16
        },
        notice: u16::from(app.notice.is_some() || app.quitting()),
        pending: panel_rows(app.pending.len()),
        panel: panel_rows(app.attachments.len()),
        menu: menu_rows(app),
        crew: crate::crew::rows(&app.crew),
        approval: approval_rows(app, inner_width(width)).max(dialog_rows(
            app,
            inner_width(width),
            height,
        )),
        tray: tray_rows(app, width, height),
    }
}

/// The most rows the tray asks for at `height`: a list as many as a sheet
/// does ([`sheet_body_cap`]), and one agent or shell, which is read rather
/// than scanned, half the terminal, each of the rows the status line under
/// it leaves.
fn tray_cap(focus: Focus, height: u16) -> u16 {
    let height = height.saturating_sub(STATUS_ROWS);
    match focus {
        Focus::Composer => 0,
        Focus::Tasks => u16::try_from(sheet_body_cap(height)).unwrap_or(0),
        Focus::Inspect | Focus::Shell | Focus::Crew => (height / 2).max(3),
    }
}

/// Rows the status line takes under the tray.
const STATUS_ROWS: u16 = 1;

/// Rows the tray wants: its contents, the blank rows it keeps under
/// them, and its pinned footer when present, up to [`tray_cap`].
fn tray_rows(app: &State, width: u16, height: u16) -> u16 {
    let cap = tray_cap(app.focus, height);
    if cap == 0 {
        return 0;
    }
    let tray = tray(app, usize::from(width), usize::from(cap));
    u16::try_from(tray.lines.len() + tray.reserve + usize::from(tray.footer.is_some()))
        .unwrap_or(u16::MAX)
        .min(cap)
}

/// What the tray draws: its lines, the lines to keep in view, the blank
/// rows to keep under them, for one shell the most its output can scroll,
/// for the list the line of each task's row (so its counts of what is out
/// of view count tasks rather than lines), and an optional pinned footer.
struct Tray {
    lines: Vec<Line<'static>>,
    selected: Option<std::ops::Range<usize>>,
    reserve: usize,
    most: Option<usize>,
    counted: Option<Vec<usize>>,
    footer: Option<Line<'static>>,
}

/// How the tasks draw. Bake: a running task's mark is a running call's,
/// held lit; only the transcript's running call pulses, so a row of tasks
/// never shows a blank cell for a state or several marks blinking at once.
fn task_look(app: &State) -> Look {
    Look {
        tones: app.tones,
        classic: app.frame == FrameStyle::Classic,
        lit: true,
        mermaid: app.mermaid,
    }
}

/// The tray's contents for the focus, `rows` rows tall at most.
fn tray(app: &State, width: usize, rows: usize) -> Tray {
    let look = task_look(app);
    let mut counted = None;
    let mut footer = None;
    let (lines, selected, reserve, most) = match app.focus {
        Focus::Composer => (Vec::new(), None, 0, None),
        Focus::Tasks => {
            let listed = tasks::list(
                &app.tasks(),
                app.selected.as_ref(),
                app.task_clock(),
                width,
                look,
                app.live,
            );
            counted = Some(listed.rows);
            footer = tasks::list_footer(width);
            (listed.lines, listed.selected, listed.reserve, None)
        }
        Focus::Inspect => (
            app.selected_agent()
                .map_or_else(Vec::new, |agent| agents::ledger(agent, width, look)),
            None,
            0,
            None,
        ),
        Focus::Shell => match app.selected_job() {
            Some(job) => {
                let (lines, most) = jobs::shell(
                    job,
                    app.jobs_at,
                    app.now,
                    width,
                    rows,
                    app.shell_scroll,
                    look,
                );
                (lines, None, 0, Some(most))
            }
            None => (Vec::new(), None, 0, None),
        },
        Focus::Crew => match app
            .crew_viewed
            .and_then(|id| app.crew.iter().find(|member| member.id == id))
        {
            Some(member) => {
                let (lines, most) = crate::crew::transcript(
                    member,
                    app.crew_log.as_deref(),
                    width,
                    rows,
                    app.crew_scroll,
                    app.now,
                    look,
                );
                (lines, None, 0, Some(most))
            }
            None => (Vec::new(), None, 0, None),
        },
    };
    Tray {
        lines,
        selected,
        reserve,
        most,
        counted,
        footer,
    }
}

/// Widest a sheet or the approval panel grows: wide enough for most
/// commands and paths on one row, and past it rows are harder to scan than
/// to scroll.
pub const SHEET_WIDTH: u16 = 100;

/// The fewest columns a framed sheet or approval panel takes; a narrower
/// one is drawn without its frame.
const SHEET_FRAME_COLUMNS: u16 = 12;

/// Cells of a frame's edge its text leaves: on each side the corner, one
/// rule cell, and a space.
const EDGE_CELLS: usize = 6;

/// Cells between a title and the count in one edge, at least: a space, one
/// rule cell, and a space.
const EDGE_COUNT_GAP: usize = 3;

/// The cells the top edge of a frame `width` columns wide has for a title,
/// beside a count of up to `count` cells, zero without one.
fn edge_title_room(width: u16, count: usize) -> usize {
    let count = if count > 0 { count + EDGE_COUNT_GAP } else { 0 };
    usize::from(width).saturating_sub(EDGE_CELLS + count)
}

/// One horizontal edge of a frame: `text` after its left corner, `count`
/// dim before its right one, the rule dim between them. Both already fit,
/// and `text` is styled by its spans.
fn sheet_edge(
    buf: &mut Buffer,
    area: Rect,
    (left, rule, right): (&'static str, &'static str, &'static str),
    text: Option<Line<'static>>,
    count: Option<&str>,
) {
    let mut spans = vec![Span::styled(format!("{left}{rule}"), dim())];
    if let Some(text) = text.filter(|text| text.width() > 0) {
        spans.push(Span::raw(" "));
        spans.extend(text.spans);
        spans.push(Span::raw(" "));
    }
    let count = count.map_or_else(String::new, |count| format!(" {count} "));
    let used: usize = spans.iter().map(Span::width).sum();
    let fill = usize::from(area.width).saturating_sub(used + count.width() + 2);
    spans.push(Span::styled(
        format!("{}{count}{rule}", rule.repeat(fill)),
        dim(),
    ));
    line(
        buf,
        Rect::new(area.x, area.y, area.width - 1, 1),
        Line::from(spans),
    );
    line(
        buf,
        Rect::new(area.right() - 1, area.y, 1, 1),
        Line::styled(right, dim()),
    );
}

/// The frame every sheet and the approval panel share, dim: `title` in its
/// top edge, unless it is a row of the contents, with the first of `counts`
/// that fits beside it at the right, and `keys` in its bottom edge.
fn sheet_frame(
    buf: &mut Buffer,
    area: Rect,
    glyphs: &Glyphs,
    title: Option<Line<'static>>,
    counts: &[String],
    keys: Line<'static>,
) {
    let taken = match title.as_ref().map_or(0, Line::width) {
        0 => 0,
        cells => cells + EDGE_COUNT_GAP,
    };
    let count = counts
        .iter()
        .find(|count| taken + count.width() + EDGE_CELLS <= usize::from(area.width));
    sheet_edge(
        buf,
        Rect::new(area.x, area.y, area.width, 1),
        (glyphs.top_left, glyphs.horizontal, glyphs.top_right),
        title,
        count.map(String::as_str),
    );
    for y in area.y + 1..area.bottom() - 1 {
        for x in [area.x, area.right() - 1] {
            line(
                buf,
                Rect::new(x, y, 1, 1),
                Line::styled(glyphs.vertical, dim()),
            );
        }
    }
    sheet_edge(
        buf,
        Rect::new(area.x, area.bottom() - 1, area.width, 1),
        (glyphs.bottom_left, glyphs.horizontal, glyphs.bottom_right),
        Some(keys),
        None,
    );
}

/// The contents' place inside [`sheet_frame`]'s frame.
fn sheet_inner(area: Rect) -> Rect {
    Rect::new(area.x + 2, area.y + 1, area.width - 4, area.height - 2)
}

/// The title row of a sheet drawn without its frame, `w` cells wide: the
/// first of `counts` that fits beside the title goes dim at its right.
fn sheet_title_row(mut title: Line<'static>, counts: &[String], w: usize) -> Line<'static> {
    let used = title.width();
    if let Some(count) = counts
        .iter()
        .find(|count| used + SHEET_GAP + count.width() <= w)
    {
        title
            .spans
            .push(Span::raw(" ".repeat(w - used - count.width())));
        title.spans.push(Span::styled(count.clone(), dim()));
    }
    title
}

/// The words a sheet draws around its data, in ASCII for the classic frame.
fn sheet_words(text: &str, classic: bool) -> String {
    if !classic {
        return text.to_owned();
    }
    text.replace("↑↓", "Up/Down")
        .replace('↑', "^")
        .replace('↓', "v")
        .replace('…', "...")
        .replace(copy::STATUS_SEP, ", ")
}

/// The keys of a sheet or the approval panel, `width` cells at most and
/// dim: the longest of [`DialogKeys::forms`] that fits. While keys wait on
/// something, the first of `states` that fits says what before them.
fn sheet_keys(states: &[&str], keys: &DialogKeys, classic: bool, width: usize) -> Line<'static> {
    let forms = keys.forms();
    let text = states
        .iter()
        .flat_map(|state| {
            forms
                .iter()
                .map(move |form| format!("{state}{}{form}", copy::STATUS_SEP))
        })
        .chain(forms.iter().cloned())
        .map(|text| sheet_words(&text, classic))
        .find(|text| text.width() <= width)
        .unwrap_or_else(|| fit(keys.cancel.0, width));
    Line::from(Span::styled(text, dim()))
}

/// A sheet's or the approval panel's accent: the selection and the mark
/// before typed text.
fn sheet_accent(tones: Tones) -> Style {
    let style = Style::new().add_modifier(Modifier::BOLD);
    match tones {
        Tones::None => style,
        Tones::TrueColor | Tones::Ansi => style.patch(accent()),
    }
}

/// Why an answer was not taken or a query cannot match, in every sheet.
fn sheet_error(tones: Tones) -> Style {
    Token::Danger.style(tones)
}

/// The mark before a selectable row, blank unless it is the selected one.
fn sheet_pointer(selected: bool, classic: bool, tones: Tones) -> Span<'static> {
    let mark = match (selected, classic) {
        (false, _) => "  ",
        (true, false) => "▸ ",
        (true, true) => "> ",
    };
    Span::styled(mark, sheet_accent(tones))
}

/// A selectable row's label: the accent and bold while it is selected.
fn sheet_label(selected: bool, tones: Tones) -> Style {
    if selected {
        sheet_accent(tones)
    } else {
        Style::new()
    }
}

/// A row of typed text, its end in view, with the caret after it while it
/// takes keys.
fn sheet_input(text: &str, caret: bool, tones: Tones, w: usize) -> Vec<Span<'static>> {
    let room = w.saturating_sub(2 + usize::from(caret)).max(1);
    let mut spans = vec![
        Span::styled("> ", sheet_accent(tones)),
        Span::raw(fit_start(text, room)),
    ];
    if caret {
        spans.push(Span::styled(
            " ",
            Style::new().add_modifier(Modifier::REVERSED),
        ));
    }
    spans
}

/// Columns between a sheet's columns.
const SHEET_GAP: usize = 2;

/// Body rows a sheet asks for at most at `height`: half the terminal, at
/// least 3 and at most 14, so a list worth scanning takes up to half the
/// screen.
fn sheet_body_cap(height: u16) -> usize {
    usize::from(height / 2).clamp(3, 14)
}

/// The most rows a list's note or a field's prompt wraps to; past them,
/// the last row ends in `…`.
const SHEET_TEXT_ROWS: usize = 6;

/// A list's note or a field's prompt as a sheet `width` columns wide shows
/// it: each line wrapped to the framed sheet's inner width, so a notice the
/// person must read, such as what an upload sends, is shown whole rather
/// than cut at the edge, and at most [`SHEET_TEXT_ROWS`] rows.
fn sheet_text(text: &str, width: u16) -> Vec<String> {
    let room = usize::from(width.min(SHEET_WIDTH)).saturating_sub(4).max(1);
    let mut rows: Vec<String> = text
        .split('\n')
        .flat_map(|line| transcript::wrap(&editor::sanitize(line).replace(['\r', '\t'], " "), room))
        .collect();
    if rows.len() > SHEET_TEXT_ROWS {
        rows.truncate(SHEET_TEXT_ROWS);
        if let Some(last) = rows.last_mut() {
            *last = fit(&format!("{last}…"), room);
        }
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

/// The rows a dialog draws around its body at `width` columns, its frame,
/// title, and keys excluded: a list's note, search state, filter, and
/// selected row's description; a field's prompt, field, error, and hint; a
/// question's text and the blank row under it.
fn sheet_chrome(dialog: &Dialog, width: u16) -> usize {
    match &dialog.request.kind {
        DialogKind::List(list) => {
            list.note
                .as_deref()
                .map_or(0, |note| sheet_text(note, width).len())
                + usize::from(list.search.is_some())
                + usize::from(list.filterable)
                + usize::from(list.items.iter().any(|item| item.about.is_some()))
        }
        DialogKind::Field(field) => {
            1 + sheet_text(&field.prompt, width).len()
                + field
                    .error
                    .as_deref()
                    .map_or(0, |error| sheet_text(error, width).len())
                + field
                    .hint
                    .as_deref()
                    .map_or(0, |hint| sheet_text(hint, width).len())
        }
        DialogKind::Info(_) => 0,
        DialogKind::Question(q) => {
            let inner = usize::from(width.min(SHEET_WIDTH)).saturating_sub(4).max(1);
            1 + question_text_lines(&q.question, inner).len()
        }
    }
}

/// A dialog's title, bold, cut to `w` cells.
fn dialog_title(dialog: &Dialog, w: usize) -> Line<'static> {
    let title = match &dialog.request.kind {
        DialogKind::List(list) => &list.title,
        DialogKind::Field(field) => &field.title,
        DialogKind::Info(info) => &info.title,
        DialogKind::Question(q) => return question_title(q, w),
    };
    let title = editor::sanitize(title).replace(['\n', '\t'], " ");
    let bold = Style::new().add_modifier(Modifier::BOLD);
    Line::from(Span::styled(fit(&title, w), bold))
}

/// The most cells the short form of a dialog's count takes at `width`
/// columns, whatever is selected, typed, or scrolled: a list's position,
/// an information sheet's rows, a field's step, or a question's place.
fn dialog_count_cells(dialog: &Dialog, width: u16) -> usize {
    let digits = |count: usize| count.to_string().len();
    let pair = |place: Option<(usize, usize)>| {
        place.map_or(0, |(index, count)| digits(index) + 1 + digits(count))
    };
    match &dialog.request.kind {
        DialogKind::List(list) => pair(Some((list.items.len(), list.items.len()))),
        DialogKind::Field(field) => pair(field.step),
        DialogKind::Info(info) => {
            let inner = usize::from(width.min(SHEET_WIDTH)).saturating_sub(4);
            3 * digits(info_rows(info, inner).len()) + 2
        }
        DialogKind::Question(q) => pair(q.progress.filter(|&(_, count)| count > 1)),
    }
}

/// Whether a framed dialog's title goes in its top edge: whole, beside the
/// widest its count gets, so neither a key nor a scroll moves it. A longer
/// title takes the first row inside the frame instead.
fn title_in_edge(dialog: &Dialog, width: u16) -> bool {
    let width = width.min(SHEET_WIDTH);
    dialog_title(dialog, usize::MAX).width()
        <= edge_title_room(width, dialog_count_cells(dialog, width))
}

/// The rows a dialog's title, keys, and frame take: framed, its two edges
/// and a title row when the title does not fit in the top one; otherwise a
/// title row and a keys row.
fn sheet_outside(dialog: &Dialog, width: u16, framed: bool) -> usize {
    2 + usize::from(framed && !title_in_edge(dialog, width))
}

/// The body lines a dialog has: a list's unfiltered lines, so typing a
/// filter never changes the sheet's height, or an information sheet's
/// rows wrapped to a framed sheet's width at `width` columns.
fn sheet_body(dialog: &Dialog, width: u16, frame: FrameStyle, tones: Tones) -> usize {
    match &dialog.request.kind {
        DialogKind::List(_) => dialog.all_lines().len().max(1),
        DialogKind::Field(_) => 0,
        DialogKind::Info(info) => {
            let inner = usize::from(width.min(SHEET_WIDTH)).saturating_sub(4);
            info_rows(info, inner).len().max(1)
        }
        DialogKind::Question(q) => {
            let inner = usize::from(width.min(SHEET_WIDTH)).saturating_sub(4).max(1);
            question_body_lines(q, &dialog.ticked, dialog.selected, inner, frame, tones)
                .0
                .len()
                .max(1)
        }
    }
}

/// The rows the open dialog wants at `width` columns and `height` rows
/// while no approval waits: its frame, title, and keys, its chrome, and as
/// many body lines as fit [`sheet_body_cap`].
fn dialog_rows(app: &State, width: u16, height: u16) -> u16 {
    let Some(dialog) = app.dialog.as_ref().filter(|_| app.approval().is_none()) else {
        return 0;
    };
    let rows = sheet_outside(dialog, width, width >= SHEET_FRAME_COLUMNS)
        + sheet_chrome(dialog, width)
        + sheet_body(dialog, width, app.frame, app.tones).min(sheet_body_cap(height));
    let rows = if matches!(dialog.request.kind, DialogKind::Question(_)) && height >= 8 {
        rows.min(usize::from(height).saturating_sub(5).max(8))
    } else {
        rows
    };
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// The fewest cells a sheet's rows need to show a selection, a field, or
/// a value legibly; a narrower sheet is not handed the keyboard.
const SHEET_MIN_INNER: usize = 10;

/// An information sheet's rows at `width` cells: each value wrapped under its
/// own column, its wrapped rows hanging past the label, so a long path or id
/// is shown whole.
fn info_rows(info: &crate::dialog::InfoDialog, width: usize) -> Vec<Line<'static>> {
    let clean = |text: &str| editor::sanitize(text).replace(['\n', '\t'], " ");
    let width = width.max(1);
    let label_w = info
        .lines
        .iter()
        .filter_map(|l| match l {
            InfoLine::Field { label, .. } => Some(clean(label).width()),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        .min(width / 3);
    let gap = SHEET_GAP.min(width.saturating_sub(label_w));
    let room = width.saturating_sub(label_w + gap).max(1);
    let mut rows = Vec::new();
    for info_line in &info.lines {
        match info_line {
            InfoLine::Heading(text) => rows.push(Line::styled(
                fit(&clean(text), width),
                Style::new().add_modifier(Modifier::BOLD),
            )),
            InfoLine::Field { label, value } => {
                let value = clean(value);
                let wrapped = transcript::wrap(&value, room);
                for (index, part) in wrapped.into_iter().enumerate() {
                    let label = if index == 0 {
                        clean(label)
                    } else {
                        String::new()
                    };
                    rows.push(Line::from(vec![
                        Span::styled(pad(&label, label_w), dim()),
                        Span::raw(" ".repeat(gap)),
                        Span::raw(part),
                    ]));
                }
            }
            InfoLine::Blank => rows.push(Line::raw("")),
        }
    }
    rows
}

/// `text` cut to `width` cells from its middle, keeping its start and its
/// end, so two routes or ids that share a long prefix stay told apart.
fn fit_middle(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width < 5 {
        return fit(text, width);
    }
    let head = (width - 1) / 3;
    let tail = width - 1 - head;
    let start = fit(text, head + 1);
    let start = start.trim_end_matches('…');
    let end = fit_start(text, tail + 1);
    format!("{start}…{}", end.trim_start_matches('…'))
}

/// `text` cut to `width` cells, then padded to them.
fn pad(text: &str, width: usize) -> String {
    let cut = fit(text, width);
    let fill = width.saturating_sub(cut.width());
    format!("{cut}{}", " ".repeat(fill))
}

/// `text` right-aligned in `width` cells.
pub(crate) fn pad_start(text: &str, width: usize) -> String {
    let cut = fit(text, width);
    format!("{}{cut}", " ".repeat(width.saturating_sub(cut.width())))
}

/// The first body line shown and how many: every line when they fit;
/// otherwise a window that keeps `follow` in view, moving only when it
/// would leave, with a row above and below to say what is hidden when
/// there are three rows or more.
fn sheet_window(
    total: usize,
    rows: usize,
    follow: Option<usize>,
    top: usize,
) -> (usize, usize, bool) {
    if total <= rows {
        return (0, total, false);
    }
    let edges = rows >= 3;
    let count = if edges { rows - 2 } else { rows };
    if count == 0 {
        return (0, 0, false);
    }
    let mut top = top.min(total - count);
    if let Some(follow) = follow {
        if follow < top {
            top = follow;
        } else if follow >= top + count {
            top = follow + 1 - count;
        }
    }
    (top, count, edges)
}

/// Single-line untrusted text with escape sequences, control characters,
/// and line breaks removed.
fn clean_question_inline(text: &str) -> String {
    crate::shell_output::parse_sgr(&text.replace(['\n', '\r'], " "), Tones::None).0
}

/// Full wrapped question text at `w` cells, never truncated; escape
/// sequences and control characters are stripped.
fn question_text_lines(text: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut rows: Vec<String> = text
        .split('\n')
        .flat_map(|raw| {
            let cleaned = crate::shell_output::parse_sgr(&raw.replace('\r', ""), Tones::None).0;
            transcript::wrap(&cleaned, w)
        })
        .collect();
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

/// Clips a styled [`Line`] so its total display width never exceeds `w`.
fn clip_line(line: Line<'static>, w: usize) -> Line<'static> {
    let mut rem = w;
    let mut spans = Vec::with_capacity(line.spans.len());
    for span in line.spans {
        if rem == 0 {
            break;
        }
        let sw = span.content.width();
        if sw <= rem {
            rem -= sw;
            spans.push(span);
        } else {
            spans.push(Span::styled(fit(&span.content, rem), span.style));
            break;
        }
    }
    Line::from(spans)
}

/// A question dialog's title: its header chip, bold, or `Question` without
/// one, and the asking agent, dim, cut to `w` cells.
fn question_title(q: &QuestionDialog, w: usize) -> Line<'static> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let chip = if q.header.trim().is_empty() {
        copy::DIALOG_QUESTION_TITLE.to_owned()
    } else {
        clean_question_inline(&q.header)
    };
    let from = q
        .from
        .as_deref()
        .map(clean_question_inline)
        .filter(|from| !from.is_empty())
        .map(|from| {
            format!(
                "{}{}",
                copy::STATUS_SEP,
                copy::DIALOG_QUESTION_FROM.replace("{from}", &from)
            )
        });
    match from {
        Some(from) if chip.width() + from.width().min(4) <= w => {
            let room = w - chip.width();
            Line::from(vec![
                Span::styled(chip, bold),
                Span::styled(fit(&from, room), dim()),
            ])
        }
        _ => Line::from(Span::styled(fit(&chip, w), bold)),
    }
}

/// A question's place in its request, `Question 2 of 3`, and its short
/// form; without a header the title already says `Question`.
fn question_counts(q: &QuestionDialog) -> Vec<String> {
    let Some((index, count)) = q.progress.filter(|&(_, count)| count > 1) else {
        return Vec::new();
    };
    let full = if q.header.trim().is_empty() {
        copy::DIALOG_QUESTION_PROGRESS_SHORT
    } else {
        copy::DIALOG_QUESTION_PROGRESS
    };
    vec![
        full.replace("{index}", &index.to_string())
            .replace("{count}", &count.to_string()),
        format!("{index}/{count}"),
    ]
}

/// Builds a [`QuestionDialog`]'s option rows, separator, `Other` row, and
/// (in multi-select) `Done` row, returning both the drawn lines and each
/// selectable row's `(start, end)` line span.
fn question_body_lines(
    q: &QuestionDialog,
    ticked: &[bool],
    selected: usize,
    w: usize,
    frame: FrameStyle,
    tones: Tones,
) -> (Vec<Line<'static>>, Vec<(usize, usize)>) {
    let w = w.max(1);
    let glyphs = frame.glyphs();
    let classic = frame == FrameStyle::Classic;
    let prefix_w = 2 + 3 + if q.multi_select { 4 } else { 0 };
    let label_room = w.saturating_sub(prefix_w).max(1);
    // Descriptions stand in one column beside the labels where every one
    // fits there, and otherwise each under its label.
    let column = q
        .options
        .iter()
        .map(|opt| clean_question_inline(&opt.label).width())
        .max()
        .unwrap_or(0);
    let inline_desc = w > prefix_w + 4
        && column <= label_room
        && q.options.iter().all(|opt| {
            opt.description
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .is_none_or(|desc| {
                    !desc.contains('\n')
                        && column + SHEET_GAP + clean_question_inline(desc).width() <= label_room
                })
        });

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut row_spans: Vec<(usize, usize)> = Vec::with_capacity(q.row_count());

    for (i, opt) in q.options.iter().enumerate() {
        let start = lines.len();
        let active = selected == i;
        let ptr = sheet_pointer(active, classic, tones);
        let num_text = if i < 9 {
            format!("{}. ", i + 1)
        } else {
            "   ".to_owned()
        };
        let num = Span::styled(num_text, if active { sheet_accent(tones) } else { dim() });
        let box_span = q.multi_select.then(|| {
            let on = ticked.get(i).copied().unwrap_or(false);
            let style = if on {
                current_style(tones).add_modifier(Modifier::BOLD)
            } else {
                dim()
            };
            Span::styled(if on { "[x] " } else { "[ ] " }, style)
        });
        let label_style = sheet_label(active, tones);
        let label = clean_question_inline(&opt.label);
        let desc_opt = opt.description.as_deref().filter(|d| !d.trim().is_empty());

        if inline_desc && let Some(desc) = desc_opt {
            let mut spans = vec![ptr, num];
            if let Some(b) = box_span {
                spans.push(b);
            }
            spans.push(Span::styled(pad(&label, column), label_style));
            spans.push(Span::raw(" ".repeat(SHEET_GAP)));
            spans.push(Span::styled(clean_question_inline(desc), dim()));
            lines.push(clip_line(Line::from(spans), w));
        } else {
            let wrapped_label = transcript::wrap(&label, label_room);
            let cont_indent = prefix_w.min(w.saturating_sub(1));
            for (part_idx, part) in wrapped_label.into_iter().enumerate() {
                if part_idx == 0 {
                    let mut spans = vec![ptr.clone(), num.clone()];
                    if let Some(b) = box_span.clone() {
                        spans.push(b);
                    }
                    spans.push(Span::styled(part, label_style));
                    lines.push(clip_line(Line::from(spans), w));
                } else {
                    lines.push(clip_line(
                        Line::from(vec![
                            Span::raw(" ".repeat(cont_indent)),
                            Span::styled(part, label_style),
                        ]),
                        w,
                    ));
                }
            }
            if let Some(desc) = desc_opt {
                let desc_indent = prefix_w.min(w.saturating_sub(4));
                let desc_room = w.saturating_sub(desc_indent).max(1);
                for raw in desc.split('\n') {
                    let cleaned =
                        crate::shell_output::parse_sgr(&raw.replace('\r', ""), Tones::None).0;
                    for part in transcript::wrap(&cleaned, desc_room) {
                        lines.push(clip_line(
                            Line::from(vec![
                                Span::raw(" ".repeat(desc_indent)),
                                Span::styled(part, dim()),
                            ]),
                            w,
                        ));
                    }
                }
            }
        }
        row_spans.push((start, lines.len()));
    }

    if !q.options.is_empty() {
        lines.push(Line::styled(glyphs.horizontal.repeat(w), dim()));
    }

    // Other row.
    {
        let start = lines.len();
        let active = selected == q.other_row();
        let ptr = sheet_pointer(active, classic, tones);
        let room = w.saturating_sub(2);
        let hint = sheet_words(copy::DIALOG_QUESTION_OTHER_HINT, classic);
        let full = format!("{} {hint}", copy::DIALOG_QUESTION_OTHER);
        let row_line = if full.width() <= room {
            Line::from(vec![
                ptr,
                Span::styled(copy::DIALOG_QUESTION_OTHER, sheet_label(active, tones)),
                Span::styled(format!(" {hint}"), dim()),
            ])
        } else {
            Line::from(vec![
                ptr,
                Span::styled(fit(&full, room), sheet_label(active, tones)),
            ])
        };
        lines.push(clip_line(row_line, w));
        row_spans.push((start, lines.len()));
    }

    // Done row in multi-select.
    if q.multi_select {
        let start = lines.len();
        let active = Some(selected) == q.done_row();
        let chosen = ticked.iter().take(q.options.len()).filter(|t| **t).count();
        let count_str = format!(
            " ({})",
            copy::DIALOG_QUESTION_CHOSEN.replace("{count}", &chosen.to_string())
        );
        let ptr = sheet_pointer(active, classic, tones);
        let room = w.saturating_sub(2);
        let full = format!("{}{count_str}", copy::DIALOG_QUESTION_DONE);
        let row_line = if full.width() <= room {
            let count_style = if chosen > 0 {
                current_style(tones)
            } else {
                dim()
            };
            Line::from(vec![
                ptr,
                Span::styled(copy::DIALOG_QUESTION_DONE, sheet_label(active, tones)),
                Span::styled(count_str, count_style),
            ])
        } else {
            Line::from(vec![
                ptr,
                Span::styled(fit(&full, room), sheet_label(active, tones)),
            ])
        };
        lines.push(clip_line(row_line, w));
        row_spans.push((start, lines.len()));
    }

    (lines, row_spans)
}

/// Like [`sheet_window`], keeping an entire multi-line span
/// `follow_start..follow_end` in view when it fits.
fn sheet_window_span(
    total: usize,
    rows: usize,
    follow: Option<(usize, usize)>,
    top: usize,
) -> (usize, usize, bool) {
    if total <= rows {
        return (0, total, false);
    }
    let edges = rows >= 3;
    let count = if edges { rows - 2 } else { rows };
    if count == 0 {
        return (0, 0, false);
    }
    let mut top = top.min(total - count);
    if let Some((start, end)) = follow {
        if start < top {
            top = start;
        } else if end > top + count {
            if end.saturating_sub(start) <= count {
                top = end - count;
            } else {
                top = start;
            }
        }
    }
    (top, count, edges)
}

/// The status column's style: the palette's `done` tone.
fn current_style(tones: crate::activity::Tones) -> Style {
    match tones {
        crate::activity::Tones::TrueColor => Style::new().fg(Color::Rgb(0x22, 0xc5, 0x5e)),
        crate::activity::Tones::Ansi => Style::new().fg(Color::Green),
        crate::activity::Tones::None => Style::new(),
    }
}

/// How a list's rows lay out their columns, sized over every item so the
/// columns stay put while the list scrolls or narrows.
struct SheetColumns {
    label: usize,
    facts: Vec<usize>,
    status: usize,
    /// Whether anything follows the label, so it has a fixed column.
    fixed: bool,
    /// Whether rows show their detail.
    detail: bool,
}

/// The picker's columns at `width` cells after the pointer:
/// the label takes at most 55% of the room the facts and status leave,
/// and facts give way from the right before a label is cut shorter than
/// 20 cells (or its own width).
fn sheet_columns(
    list: &crate::dialog::ListDialog,
    width: usize,
    clean: &dyn Fn(&str) -> String,
) -> SheetColumns {
    let status = if list.current.is_some() {
        copy::DIALOG_CURRENT.width()
    } else {
        0
    };
    let widest = list
        .items
        .iter()
        .map(|item| clean(&item.label).width())
        .max()
        .unwrap_or(1)
        .max(1);
    let columns = list
        .items
        .iter()
        .map(|item| item.facts.len())
        .max()
        .unwrap_or(0);
    let mut facts: Vec<usize> = (0..columns)
        .map(|column| {
            list.items
                .iter()
                .map(|item| item.facts.get(column).map_or(0, |fact| clean(fact).width()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let room = |facts: &[usize]| {
        width
            .saturating_sub(if status > 0 { status + SHEET_GAP } else { 0 })
            .saturating_sub(
                facts
                    .iter()
                    .map(|w| if *w > 0 { w + SHEET_GAP } else { 0 })
                    .sum::<usize>(),
            )
    };
    while !facts.is_empty() && room(&facts) * 55 / 100 < widest.min(20) {
        facts.pop();
    }
    let room = room(&facts);
    // The detail column gives way next, before the label is cut shorter
    // than 24 cells (or its own width); the selected row's description,
    // under the list, still says what it is.
    let detail =
        list.items.iter().any(|item| item.detail.is_some()) && room * 55 / 100 >= widest.min(24);
    let fixed = detail || status > 0 || facts.iter().any(|w| *w > 0);
    let label = if !fixed {
        room.max(1)
    } else if detail {
        (room * 55 / 100).min(widest).max(1)
    } else {
        widest
            .min(
                room.saturating_sub(if status > 0 || facts.iter().any(|w| *w > 0) {
                    SHEET_GAP
                } else {
                    0
                }),
            )
            .max(1)
    };
    SheetColumns {
        label,
        facts,
        status,
        fixed,
        detail,
    }
}

/// The open dialog ([`crate::dialog`]), in the approval panel's place and
/// drawn as it is: at most [`SHEET_WIDTH`] columns, in [`sheet_frame`]'s
/// frame where it fits, its title in the top edge beside the selection's
/// position, the field's step, or the question's place, and its keys in the
/// bottom edge. A title too long for the edge, and any title without the
/// frame, takes the first row instead, and the keys without the frame the
/// last. Inside, a list has its note, filter row (`>` and what is typed, or
/// what typing does), rows under their groups' headings with the
/// selection's mark, aligned label, fact, and `Current` columns, a dim
/// detail, and the selected row's description. A long list scrolls only
/// when the selection would leave it, and its edges say how many rows they
/// hide. A secret field is drawn as one `•` per character typed, at every
/// width.
///
/// Records the dialog as on screen only when its title, every row around
/// its body, its keys, and (for a list, a question, or an information
/// sheet) at least one body line fit, so the keyboard is handed to it only
/// once the selection and its keys are shown.
fn render_dialog(app: &mut State, area: Rect, buf: &mut Buffer) {
    app.dialog_on_screen = None;
    if area.is_empty() || app.approval().is_some() {
        return;
    }
    let tones = app.tones;
    let frame_style = app.frame;
    let glyphs = frame_style.glyphs();
    let ready = app.dialog_ready();
    let Some(dialog) = app.dialog.as_mut() else {
        return;
    };
    let clean = |text: &str| editor::sanitize(text).replace(['\n', '\t'], " ");
    let width = area.width.min(SHEET_WIDTH);
    let classic = frame_style == FrameStyle::Classic;
    let mut chrome = sheet_chrome(dialog, width);
    // If a question's wrapped text is too tall to pin above the options,
    // move the question lines into the scrollable body so it never clips
    // or prevents keyboard arming.
    let mut question_in_head = true;
    if matches!(dialog.request.kind, DialogKind::Question(_))
        && usize::from(area.height) < sheet_outside(dialog, width, false) + chrome + 3
    {
        question_in_head = false;
        chrome = 0;
    }
    let least = |framed: bool| {
        sheet_outside(dialog, width, framed)
            + chrome
            + usize::from(!matches!(dialog.request.kind, DialogKind::Field(_)))
    };
    let framed = width >= SHEET_FRAME_COLUMNS && usize::from(area.height) >= least(true);
    let area = Rect::new(area.x, area.y, width, area.height);
    let inner = if framed { sheet_inner(area) } else { area };
    let w = usize::from(inner.width);
    let body_rows =
        usize::from(area.height).saturating_sub(sheet_outside(dialog, width, framed) + chrome);
    let whole = usize::from(area.height) >= least(framed) && w >= SHEET_MIN_INNER;
    let edge_title = framed && title_in_edge(dialog, width);
    let title = dialog_title(dialog, w);
    let mut head: Vec<Line> = Vec::new();
    let mut body: Vec<Line> = Vec::new();
    let mut tail: Vec<Line> = Vec::new();
    // What a field's answer waits on, said before its keys.
    let mut field_working: Option<String> = None;
    let mut field_action = String::new();
    let (keys, counts): (DialogKeys, Vec<String>) = match dialog.request.kind.clone() {
        DialogKind::List(list) => {
            if let Some(note) = &list.note {
                for row in sheet_text(note, width) {
                    head.push(Line::styled(fit(&row, w), dim()));
                }
            }
            // A session search's state, or why its query matches nothing.
            let search = dialog.search.clone().filter(|_| list.search.is_some());
            if let Some(view) = &search {
                head.push(match &view.error {
                    Some(error) => {
                        Line::styled(fit(&clean(&error.message()), w), sheet_error(tones))
                    }
                    None => Line::styled(
                        fit(
                            &sheet_words(copy::SESSION_SEARCH_STATE, classic)
                                .replace(
                                    "{order}",
                                    match view.order {
                                        SearchOrder::Recent => copy::SESSION_SEARCH_RECENT,
                                        SearchOrder::Relevance => copy::SESSION_SEARCH_RELEVANCE,
                                    },
                                )
                                .replace("{named}", if view.named_only { "on" } else { "off" }),
                            w,
                        ),
                        dim(),
                    ),
                });
            }
            if list.filterable {
                let placeholder = if search.is_some() {
                    copy::SESSION_SEARCH_FILTER
                } else {
                    copy::DIALOG_FILTER
                };
                let mut spans = sheet_input(&clean(dialog.filter()), false, tones, w);
                if dialog.filter().is_empty() {
                    spans.push(Span::styled(
                        fit(&sheet_words(placeholder, classic), w.saturating_sub(2)),
                        dim(),
                    ));
                }
                head.push(Line::from(spans));
            }
            let rows = dialog.rows();
            if dialog.selected >= rows.len() {
                dialog.selected = rows.len().saturating_sub(1);
            }
            let lines = dialog.lines();
            let follow = lines
                .iter()
                .position(|l| matches!(l, ListLine::Row { row, .. } if *row == dialog.selected));
            let (mut top, count, edges) = sheet_window(lines.len(), body_rows, follow, dialog.top);
            // The first row of a run brings its headings into view.
            while let Some(follow) = follow
                && top > 0
                && follow - top + 1 < count
                && lines[top - 1].is_heading()
                && lines[top..follow].iter().all(|line| line.is_heading())
            {
                top -= 1;
            }
            dialog.top = top;
            dialog.page = count.max(1);
            let pointer_w = 2;
            let columns = sheet_columns(&list, w.saturating_sub(pointer_w), &clean);
            let hidden = |range: &[ListLine]| {
                range
                    .iter()
                    .filter(|l| matches!(l, ListLine::Row { .. }))
                    .count()
            };
            // A section's heading is bold and the accent's, and the headings of its
            // groups are indented under it.
            let sectioned = list.items.iter().any(|item| item.section.is_some());
            let titled = |name: &str, count: usize, inset: usize, style: Style| -> Line<'static> {
                let name = fit(&clean(name), w.saturating_sub(inset));
                let rest = format!(" {count} ");
                let rule = w.saturating_sub(inset + name.width() + rest.width());
                Line::from(vec![
                    Span::raw(" ".repeat(inset)),
                    Span::styled(name, style),
                    Span::styled(
                        fit(
                            &format!("{rest}{}", glyphs.horizontal.repeat(rule)),
                            w.saturating_sub(w.min(inset + rest.width())),
                        ),
                        dim(),
                    ),
                ])
            };
            let heading = |group: usize, count: usize| -> Line<'static> {
                titled(
                    list.items[group].group.as_deref().unwrap_or(""),
                    count,
                    if sectioned { 2 } else { 0 },
                    Style::new().add_modifier(Modifier::BOLD),
                )
            };
            let section_heading = |section: usize, count: usize| -> Line<'static> {
                titled(
                    list.items[section].section.as_deref().unwrap_or(""),
                    count,
                    0,
                    sheet_accent(tones),
                )
            };
            if rows.is_empty() {
                let empty = match &search {
                    Some(view) if view.named_only && dialog.filter().trim().is_empty() => {
                        copy::SESSION_SEARCH_NO_NAMED
                    }
                    Some(_) => copy::SESSION_SEARCH_NO_MATCH,
                    None => copy::DIALOG_NO_MATCH,
                };
                body.push(Line::styled(
                    fit(&format!("  {}", sheet_words(empty, classic)), w),
                    dim(),
                ));
            }
            if edges {
                let above = hidden(&lines[..top]);
                let more = if above > 0 {
                    sheet_words(&format!("↑ {above} {}", copy::DIALOG_MORE), classic)
                } else {
                    String::new()
                };
                // Scrolled into a run, the edge names the run it cut.
                let carried = match lines.get(top) {
                    Some(ListLine::Row { index, .. }) if above > 0 => {
                        let item = &list.items[*index];
                        match (&item.section, &item.group) {
                            (Some(section), Some(group)) => {
                                Some(format!("{section}{}{group}", copy::STATUS_SEP))
                            }
                            (section, group) => group.clone().or_else(|| section.clone()),
                        }
                    }
                    _ => None,
                };
                body.push(match carried {
                    Some(group) => Line::from(vec![
                        Span::styled(
                            fit(&clean(&group), w),
                            Style::new().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  {more}"), dim()),
                    ]),
                    None => Line::styled(fit(&format!("  {more}"), w), dim()),
                });
            }
            for list_line in lines.iter().skip(top).take(count) {
                match *list_line {
                    ListLine::Section { section, count } => {
                        body.push(section_heading(section, count));
                    }
                    ListLine::Heading { group, count } => body.push(heading(group, count)),
                    ListLine::Row { row, index } => {
                        let item = &list.items[index];
                        let active = row == dialog.selected;
                        let mut spans = vec![sheet_pointer(active, classic, tones)];
                        let label_style = sheet_label(active, tones);
                        let label = clean(&item.label);
                        if columns.fixed {
                            spans.push(Span::styled(pad(&label, columns.label), label_style));
                            spans.push(Span::raw(" ".repeat(SHEET_GAP)));
                        } else {
                            spans.push(Span::styled(fit(&label, columns.label), label_style));
                        }
                        for (column, fact_w) in columns.facts.iter().enumerate() {
                            if *fact_w == 0 {
                                continue;
                            }
                            let fact = item.facts.get(column).map(|f| clean(f)).unwrap_or_default();
                            spans.push(Span::styled(pad_start(&fact, *fact_w), dim()));
                            spans.push(Span::raw(" ".repeat(SHEET_GAP)));
                        }
                        if columns.status > 0 {
                            let status = if list.current == Some(index) {
                                copy::DIALOG_CURRENT
                            } else {
                                ""
                            };
                            spans.push(Span::styled(
                                pad(status, columns.status),
                                current_style(tones),
                            ));
                            spans.push(Span::raw(" ".repeat(SHEET_GAP)));
                        }
                        if let Some(detail) = item.detail.as_ref().filter(|_| columns.detail) {
                            let used: usize = spans.iter().map(|span| span.content.width()).sum();
                            let room = w.saturating_sub(used);
                            if room > 1 {
                                spans.push(Span::styled(fit_middle(&clean(detail), room), dim()));
                            }
                        }
                        body.push(Line::from(spans));
                    }
                }
            }
            if edges {
                let below = hidden(lines.get(top + count..).unwrap_or(&[]));
                body.push(Line::styled(
                    fit(
                        &if below > 0 {
                            sheet_words(&format!("  ↓ {below} {}", copy::DIALOG_MORE), classic)
                        } else {
                            String::new()
                        },
                        w,
                    ),
                    dim(),
                ));
            }
            if list.items.iter().any(|item| item.about.is_some()) {
                let about = rows
                    .get(dialog.selected)
                    .and_then(|&index| list.items[index].about.as_deref())
                    .map(clean)
                    .unwrap_or_default();
                tail.push(Line::styled(
                    format!("  {}", fit_middle(&about, w.saturating_sub(2))),
                    dim(),
                ));
            }
            let position = format!("{}/{}", dialog.selected + 1, rows.len());
            (
                if list.saves_default {
                    copy::DIALOG_LIST_SAVE_KEYS
                } else {
                    copy::DIALOG_LIST_KEYS
                },
                (!rows.is_empty()).then_some(position).into_iter().collect(),
            )
        }
        DialogKind::Field(field) => {
            for row in sheet_text(&field.prompt, width) {
                head.push(Line::raw(fit(&row, w)));
            }
            let shown = if !field.secret {
                clean(dialog.text.expose())
            } else if dialog.answered {
                "•".repeat(dialog.answered_chars)
            } else {
                "•".repeat(dialog.text.chars())
            };
            // The caret follows the text while the field takes keys.
            let caret = ready && !dialog.answered;
            // The end of a long entry stays in view, where typing goes.
            let room = w.saturating_sub(2 + usize::from(caret)).max(1);
            let tail_text: String = {
                let chars: Vec<char> = shown.chars().collect();
                let skip = chars.len().saturating_sub(room);
                chars[skip..].iter().collect()
            };
            let mut spans = sheet_input(&tail_text, caret, tones, w);
            if let Some(placeholder) = field.placeholder.as_deref().filter(|_| shown.is_empty()) {
                let room = w.saturating_sub(3);
                if room > 1 {
                    spans.push(Span::styled(fit(&clean(placeholder), room), dim()));
                }
            }
            head.push(Line::from(spans));
            if let Some(error) = &field.error {
                for row in sheet_text(error, width) {
                    head.push(Line::styled(fit(&row, w), sheet_error(tones)));
                }
            }
            if let Some(hint) = &field.hint {
                for row in sheet_text(hint, width) {
                    head.push(Line::styled(fit(&row, w), dim()));
                }
            }
            field_action = clean(field.action.as_deref().unwrap_or(copy::DIALOG_FIELD_ACTION));
            field_working = field.working.as_deref().map(clean);
            let counts = field.step.map_or_else(Vec::new, |(index, count)| {
                vec![
                    copy::DIALOG_FIELD_STEP
                        .replace("{index}", &index.to_string())
                        .replace("{count}", &count.to_string()),
                    format!("{index}/{count}"),
                ]
            });
            (copy::DIALOG_FIELD_KEYS, counts)
        }
        DialogKind::Info(info) => {
            let rendered = info_rows(&info, w);
            let total = rendered.len();
            let page = body_rows.max(1);
            dialog.top = dialog.top.min(total.saturating_sub(page));
            dialog.page = page;
            dialog.total = total;
            body.extend(rendered.into_iter().skip(dialog.top).take(body_rows));
            if total > body_rows {
                let shown = format!(
                    "{}-{}/{total}",
                    dialog.top + 1,
                    (dialog.top + body_rows).min(total)
                );
                (copy::DIALOG_INFO_SCROLL_KEYS, vec![shown])
            } else {
                (copy::DIALOG_INFO_KEYS, Vec::new())
            }
        }
        DialogKind::Question(q) => {
            let q_lines: Vec<Line<'static>> = question_text_lines(&q.question, w)
                .into_iter()
                .map(|row| Line::raw(fit(&row, w)))
                .collect();
            let row_count = q.row_count();
            if dialog.selected >= row_count {
                dialog.selected = row_count.saturating_sub(1);
            }
            let (mut all_lines, mut row_spans) =
                question_body_lines(&q, &dialog.ticked, dialog.selected, w, frame_style, tones);
            if question_in_head {
                head.extend(q_lines);
                head.push(Line::raw(""));
            } else {
                let offset = q_lines.len() + 1;
                let mut combined = q_lines;
                combined.push(Line::raw(""));
                combined.append(&mut all_lines);
                all_lines = combined;
                for (start, end) in &mut row_spans {
                    *start += offset;
                    *end += offset;
                }
            }
            let follow = row_spans.get(dialog.selected).copied();
            let (top, count, edges) =
                sheet_window_span(all_lines.len(), body_rows, follow, dialog.top);
            dialog.top = top;
            dialog.page = count.max(1);
            dialog.total = all_lines.len();
            if edges {
                body.push(Line::styled(
                    fit(
                        &if top > 0 {
                            sheet_words(&format!("  ↑ {top} {}", copy::DIALOG_MORE), classic)
                        } else {
                            String::new()
                        },
                        w,
                    ),
                    dim(),
                ));
            }
            body.extend(all_lines.into_iter().skip(top).take(count));
            if edges {
                let below = dialog.total.saturating_sub(top + count);
                body.push(Line::styled(
                    fit(
                        &if below > 0 {
                            sheet_words(&format!("  ↓ {below} {}", copy::DIALOG_MORE), classic)
                        } else {
                            String::new()
                        },
                        w,
                    ),
                    dim(),
                ));
            }
            let keys = if q.options.is_empty() {
                copy::DIALOG_QUESTION_TYPED_KEYS
            } else if q.multi_select {
                copy::DIALOG_QUESTION_MULTI_KEYS
            } else {
                copy::DIALOG_QUESTION_KEYS
            };
            (keys, question_counts(&q))
        }
    };
    let keys = DialogKeys {
        act: keys.act.map(|(key, does)| {
            let own = !field_action.is_empty();
            (key, if own { field_action.as_str() } else { does })
        }),
        ..keys
    };
    let keys_room = if framed { edge_title_room(width, 0) } else { w };
    let footer = if dialog.answered {
        let working = field_working.as_deref().unwrap_or(copy::DIALOG_WAITING);
        let states = [working, copy::DIALOG_WAITING];
        sheet_keys(&states, &copy::DIALOG_WAITING_KEYS, classic, keys_room)
    } else if !ready {
        let states = [copy::DIALOG_PREPARING];
        sheet_keys(&states, &copy::DIALOG_WAITING_KEYS, classic, keys_room)
    } else {
        sheet_keys(&[], &keys, classic, keys_room)
    };
    let id = dialog.request.id;
    if !framed {
        head.insert(0, sheet_title_row(title, &counts, w));
        line(
            buf,
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
            footer,
        );
    } else if edge_title {
        sheet_frame(buf, area, glyphs, Some(title), &counts, footer);
    } else {
        head.insert(0, title);
        sheet_frame(buf, area, glyphs, None, &counts, footer);
    }
    // Top to bottom; short of rows, the body gives way first, and the
    // keys keep the last row.
    let room = usize::from(inner.height).saturating_sub(usize::from(!framed));
    let rows_drawn = head
        .into_iter()
        .chain(body.into_iter().take(body_rows))
        .chain(tail)
        .take(room);
    for (y, row) in (inner.y..).zip(rows_drawn) {
        line(buf, Rect::new(inner.x, y, inner.width, 1), row);
    }
    if whole {
        app.dialog_on_screen = Some(id);
    }
}

/// The columns rows outside the box get at `width`, inside its insets.
fn inner_width(width: u16) -> u16 {
    if composer::geometry(width).boxed {
        width.saturating_sub(2 * INSET)
    } else {
        width
    }
}

/// Detail rows the approval panel shows at most; a longer detail scrolls.
const APPROVAL_DETAIL_ROWS: usize = 8;

/// The inline code colour of Markdown answers, for a command the panel
/// shows: the same text reads as code wherever it appears.
const CODE: ((u8, u8, u8), Color) = ((0xc4, 0xb5, 0xfd), Color::Magenta);

/// How one row of a request's detail is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailKind {
    /// `bash`'s command, in the code style.
    Command,
    /// The path `write` or `edit` changes, bold.
    Path,
    /// The model's justification, quoted.
    Quote,
    /// Why a hook asks.
    Reason,
    /// The heading over the other arguments.
    Heading,
    /// One of the other arguments.
    Argument,
}

/// Cells the title's edge keeps for the queue's length, `1/999`, whether or
/// not others wait, so one that joins the queue never moves the title.
const APPROVAL_COUNT_CELLS: usize = 5;

/// What names the request at the panel's top.
struct ApprovalHead {
    /// The title: the mark, which tool wants what wider access, and the
    /// call's id with the `codemode` call it came from, where both fit
    /// whole after it. One line for the frame's top edge, or as many rows
    /// as it wraps to, so the tool and the access are never cut.
    title: Vec<Line<'static>>,
    /// Whether the title goes in the top edge.
    in_edge: bool,
    /// A row for the call's id and its `codemode` call when they do not fit
    /// after the title.
    call: Option<Line<'static>>,
}

impl ApprovalHead {
    fn new(app: &State, approval: &Approval, width: u16, framed: bool) -> Self {
        let clean = |text: &str| editor::sanitize(text).replace(['\n', '\t'], " ");
        let tool = clean(&approval.tool);
        let title = match &approval.access {
            Some(access) => format!("{tool} {} {}", copy::APPROVAL_WANTS, clean(access)),
            None => format!("{tool} {}", copy::APPROVAL_CONFIRM_TITLE),
        };
        let mark = if app.frame == FrameStyle::Classic {
            "? "
        } else {
            "◆ "
        };
        let edge = edge_title_room(width, APPROVAL_COUNT_CELLS);
        let in_edge = framed && mark.width() + title.width() <= edge;
        let row = usize::from(if framed {
            width.saturating_sub(4)
        } else {
            width
        });
        let (parts, room) = if in_edge {
            (vec![title], edge)
        } else if framed {
            (transcript::wrap(&title, row.saturating_sub(2)), row)
        } else {
            // Without an edge the queue's length sits beside the title.
            (
                transcript::wrap(&title, row.saturating_sub(2)),
                row.saturating_sub(SHEET_GAP + APPROVAL_COUNT_CELLS),
            )
        };
        let mut title: Vec<Line> = parts
            .into_iter()
            .enumerate()
            .map(|(i, part)| {
                Line::from(vec![
                    Span::styled(
                        if i == 0 { mark } else { "  " },
                        Token::Notice.style(app.tones),
                    ),
                    Span::styled(part, Style::new().add_modifier(Modifier::BOLD)),
                ])
            })
            .collect();
        let id = clean(&approval.call_id);
        let from = approval.parent_call_id.as_deref().map(|parent| {
            let parent = short_id(&clean(parent));
            format!("  {} {parent}", copy::APPROVAL_FROM_CODEMODE)
        });
        let from = from.unwrap_or_default();
        let mut call = None;
        if let Some(last) = title.last_mut()
            && last.width() + SHEET_GAP + id.width() + from.width() <= room
        {
            last.spans
                .push(Span::styled(format!("  {id}{from}"), dim()));
        } else {
            // The codemode call it came from shows only whole: the call's
            // own id already holds it.
            let id = format!("  {}", fit(&id, row.saturating_sub(2)));
            let whole = id.width() + from.width() <= row;
            let text = if whole { format!("{id}{from}") } else { id };
            call = Some(Line::from(Span::styled(text, dim())));
        }
        Self {
            title,
            in_edge,
            call,
        }
    }

    /// The rows the title, the keys, and the frame take.
    fn outside(&self, framed: bool) -> usize {
        match (framed, self.in_edge) {
            (true, true) => 2,
            (true, false) => 2 + self.title.len(),
            (false, _) => 1 + self.title.len(),
        }
    }
}

/// The rows the approval panel wants: its frame with its title and keys,
/// its call's id where the title leaves it out, its detail up to
/// [`APPROVAL_DETAIL_ROWS`], and its answers. The count does not change
/// while the same request shows, typing a note included.
fn approval_rows(app: &State, width: u16) -> u16 {
    let Some(approval) = app.approval() else {
        return 0;
    };
    let width = width.min(SHEET_WIDTH);
    let choices = approval_choices(approval).len();
    let framed = width >= SHEET_FRAME_COLUMNS;
    let head = ApprovalHead::new(app, approval, width, framed);
    let inner = if framed { width - 4 } else { width };
    let detail = approval_detail(app, inner.saturating_sub(DETAIL_INDENT))
        .len()
        .clamp(1, APPROVAL_DETAIL_ROWS);
    let rows = head.outside(framed) + usize::from(head.call.is_some()) + detail + choices;
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// Cells the detail sits in from the panel's edge, under the title's text
/// rather than its mark.
const DETAIL_INDENT: u16 = 2;

/// Characters of a call id an approval's head shows for the `codemode`
/// call that made the call it asks about; the call's own id beside it
/// already holds the whole id.
const SHORT_ID_CHARS: usize = 12;

/// `id` kept to [`SHORT_ID_CHARS`], the last of them an ellipsis when cut.
fn short_id(id: &str) -> String {
    if id.chars().count() <= SHORT_ID_CHARS {
        return id.to_owned();
    }
    let kept: String = id.chars().take(SHORT_ID_CHARS - 1).collect();
    format!("{kept}…")
}

/// The displayed request's detail as rows of at most `width` cells: what
/// the call would run or change (`bash`'s command after `$`, or the path),
/// the model's justification in quotes, or, for a hook's `ask`, its
/// reason, then the call's other arguments under a heading, each in full.
/// The text is sanitized, so model-written text cannot reach the terminal
/// as an escape sequence; tabs become spaces.
fn approval_detail(app: &State, width: u16) -> Vec<(String, DetailKind)> {
    let Some(approval) = app.approval() else {
        return Vec::new();
    };
    let classic = app.frame == FrameStyle::Classic;
    let width = usize::from(width.max(1));
    let wrap = |text: &str, width: usize| -> Vec<String> {
        editor::sanitize(text)
            .replace('\t', "  ")
            .split('\n')
            .flat_map(|part| transcript::wrap(part, width.max(1)))
            .collect()
    };
    let mut rows = Vec::new();
    if let Some(target) = approval.target.as_deref() {
        if approval.tool == "bash" {
            // `$ ` leads the command; its later and wrapped lines hang
            // under its first character.
            for (i, part) in wrap(target, width.saturating_sub(2))
                .into_iter()
                .enumerate()
            {
                let lead = if i == 0 { "$ " } else { "  " };
                rows.push((format!("{lead}{part}"), DetailKind::Command));
            }
        } else {
            rows.extend(
                wrap(target, width)
                    .into_iter()
                    .map(|row| (row, DetailKind::Path)),
            );
        }
    }
    match (&approval.access, approval.justification.as_deref()) {
        (Some(_), Some(justification)) => {
            let (open, close) = if classic {
                ("\"", "\"")
            } else {
                ("“", "”")
            };
            rows.extend(
                wrap(&format!("{open}{justification}{close}"), width)
                    .into_iter()
                    .map(|row| (row, DetailKind::Quote)),
            );
        }
        _ => rows.extend(
            wrap(&approval.reason, width)
                .into_iter()
                .map(|row| (row, DetailKind::Reason)),
        ),
    }
    if !approval.arguments.trim().is_empty() {
        rows.push((copy::APPROVAL_ARGUMENTS.to_owned(), DetailKind::Heading));
        rows.extend(
            wrap(&approval.arguments, width)
                .into_iter()
                .map(|row| (row, DetailKind::Argument)),
        );
    }
    rows
}

/// An answer's label and the dim words after it.
fn choice_text(choice: ApprovalChoice) -> (&'static str, &'static str) {
    match choice {
        ApprovalChoice::Once => (copy::APPROVAL_ONCE, ""),
        ApprovalChoice::Session => (copy::APPROVAL_SESSION, copy::APPROVAL_SESSION_HINT),
        ApprovalChoice::FullAccess => (copy::APPROVAL_FULL_ACCESS, copy::APPROVAL_FULL_ACCESS_HINT),
        ApprovalChoice::Deny => (copy::APPROVAL_DENY, copy::APPROVAL_DENY_HINT),
    }
}

/// The approval panel for the displayed request, at most [`SHEET_WIDTH`]
/// columns wide, in the frame the sheets share ([`sheet_frame`]) where it
/// fits. Its title ([`ApprovalHead`]) says, after a mark in the waiting
/// tone, which tool wants what wider access, with the call's id and the
/// queue's length when others wait. Under it the detail
/// ([`approval_detail`]), scrolled to [`State::approval_scroll`] with a row
/// that says where while it does not all fit; then the answers, each with
/// its key, the chosen one marked as a list's selection is; and the keys in
/// the bottom edge. While `n` types a note, the answers' rows hold the note
/// instead, so the panel keeps its height. Records which request it showed
/// whole: its title, at least one detail row, its answers, and its keys.
fn render_approval(app: &mut State, area: Rect, buf: &mut Buffer) {
    app.approval_on_screen = None;
    let Some(approval) = app.approval().cloned() else {
        return;
    };
    if area.is_empty() {
        return;
    }
    let area = Rect::new(area.x, area.y, area.width.min(SHEET_WIDTH), area.height);
    let classic = app.frame == FrameStyle::Classic;
    let tones = app.tones;
    let choices = approval_choices(&approval);
    let height = usize::from(area.height);
    // Framed where a whole panel fits inside the frame.
    let mut head = ApprovalHead::new(app, &approval, area.width, true);
    let framed = area.width >= SHEET_FRAME_COLUMNS && height > head.outside(true) + choices.len();
    if !framed {
        head = ApprovalHead::new(app, &approval, area.width, false);
    }
    let inner = if framed { sheet_inner(area) } else { area };
    let width = usize::from(inner.width);
    let counts: Vec<String> = (app.approvals.len() > 1)
        .then(|| format!("1/{}", app.approvals.len()))
        .into_iter()
        .collect();
    let fixed = head.outside(framed) + choices.len();
    let mut title = head.title;
    let edge_title = head.in_edge.then(|| title.remove(0));
    if !framed && let Some(last) = title.pop() {
        title.push(sheet_title_row(last, &counts, width));
    }
    let mut y = inner.y;
    for row in title.into_iter().take(usize::from(inner.height)) {
        line(buf, Rect::new(inner.x, y, inner.width, 1), row);
        y += 1;
    }
    if height <= fixed {
        return;
    }
    let mut rows = height - fixed;
    // The call's id never takes the detail's only row.
    if let Some(call) = head.call.filter(|_| rows >= 2) {
        line(buf, Rect::new(inner.x, y, inner.width, 1), call);
        y += 1;
        rows -= 1;
    }
    let detail = approval_detail(app, inner.width.saturating_sub(DETAIL_INDENT));
    let indent = DETAIL_INDENT.min(inner.width);
    let detail_row =
        |row: usize| Rect::new(inner.x + indent, y + row as u16, inner.width - indent, 1);
    // A detail longer than its rows gives its last row to where the view
    // is and the keys that move it, cut to fit, so even a narrow terminal
    // shows that more is there.
    let more = detail.len() > rows && rows >= 2;
    let page = rows - usize::from(more);
    let last = detail.len().saturating_sub(page);
    app.approval_scroll = app.approval_scroll.min(last);
    app.approval_page = page;
    let first = app.approval_scroll;
    let code = transcript::colour(tones, CODE.0, CODE.1);
    for (i, (row, kind)) in detail.iter().skip(first).take(page).enumerate() {
        let style = match kind {
            DetailKind::Command => code,
            DetailKind::Path => Style::new().add_modifier(Modifier::BOLD),
            DetailKind::Quote => dim().add_modifier(Modifier::ITALIC),
            DetailKind::Heading => dim(),
            DetailKind::Reason | DetailKind::Argument => Style::new(),
        };
        line(buf, detail_row(i), Line::styled(row.clone(), style));
    }
    if more {
        let position = format!(
            "{}-{}/{}{}{}",
            first + 1,
            (first + page).min(detail.len()),
            detail.len(),
            copy::STATUS_SEP,
            copy::APPROVAL_SCROLL
        );
        let position = sheet_words(&position, classic);
        line(
            buf,
            detail_row(page),
            Line::styled(fit(&position, width - usize::from(indent)), dim()),
        );
    }
    let top = y + rows as u16;
    let note = app.approval_note().map(str::to_owned);
    let chosen = app.approval_choice();
    if let Some(note) = &note {
        line(
            buf,
            Rect::new(inner.x, top, inner.width, 1),
            Line::styled(
                fit(&sheet_words(copy::APPROVAL_NOTE, classic), width),
                sheet_accent(tones),
            ),
        );
        // The note's end, so the caret stays in view however long it is.
        let note = editor::sanitize(note).replace(['\n', '\t'], " ");
        line(
            buf,
            Rect::new(inner.x, top + 1, inner.width, 1),
            Line::from(sheet_input(&note, true, tones, width)),
        );
    } else {
        // The hints line up after the longest label.
        let column = choices
            .iter()
            .map(|choice| choice_text(*choice).0.width())
            .max()
            .unwrap_or(0);
        for (i, choice) in choices.iter().enumerate() {
            let selected = chosen == Some(*choice);
            let (label, hint) = choice_text(*choice);
            let gap = " ".repeat(column - label.width() + SHEET_GAP);
            let mut spans = vec![
                sheet_pointer(selected, classic, tones),
                Span::styled(
                    format!("{}  ", choice.key()),
                    if selected { sheet_accent(tones) } else { dim() },
                ),
                Span::styled(label, sheet_label(selected, tones)),
            ];
            let used: usize = spans.iter().map(Span::width).sum();
            if !hint.is_empty() && used + gap.len() + hint.width() <= width {
                spans.push(Span::styled(format!("{gap}{hint}"), dim()));
            }
            line(
                buf,
                Rect::new(inner.x, top + i as u16, inner.width, 1),
                Line::from(spans),
            );
        }
    }
    let room = if framed {
        edge_title_room(area.width, 0)
    } else {
        width
    };
    let keys = if note.is_some() {
        sheet_keys(&[], &copy::APPROVAL_NOTE_KEYS, classic, room)
    } else if app.approval_armed() {
        sheet_keys(&[], &copy::APPROVAL_KEYS, classic, room)
    } else {
        // Not armed yet: keys cannot answer, so none are offered but Esc.
        let states = [copy::DIALOG_PREPARING];
        sheet_keys(&states, &copy::DIALOG_WAITING_KEYS, classic, room)
    };
    if framed {
        sheet_frame(buf, area, app.frame.glyphs(), edge_title, &counts, keys);
    } else {
        line(
            buf,
            Rect::new(area.x, area.bottom() - 1, area.width, 1),
            keys,
        );
    }
    app.approval_on_screen = Some(approval.generation);
}

/// Natural controls plus a bounded transcript, with the same composer window
/// policy as the fullscreen preview. Short terminals retain its collapse order.
pub fn inline_height(app: &State, width: u16, terminal_height: u16) -> u16 {
    let rows = layout::plan(terminal_height, needs(app, width, terminal_height));
    // Keep navigation's measured viewport stable when live output settles;
    // the held controls still grow with the draft and its panels. An open
    // tray takes the body's rows down to its minimum first, so opening it
    // scrolls the transcript as little as it can. The activity is on the
    // box's edge, so a turn starting or ending never changes the height.
    let body = rows.body.min(
        INLINE_BODY_ROWS
            .saturating_sub(rows.tray)
            .max(layout::MIN_BODY_ROWS),
    );
    rows.total() - rows.body + body
}

fn render_region(
    app: &mut State,
    frame: &mut Frame,
    published: Option<usize>,
    terminal_height: u16,
) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    let geometry = composer::geometry(area.width);
    let draft = editor::layout(app.draft.text(), app.draft.caret(), geometry.wrap_width);
    let mut rows = layout::plan(terminal_height, needs(app, area.width, terminal_height));
    if published.is_some() {
        rows.body = area.height.saturating_sub(rows.total() - rows.body);
    }
    app.transcript_published = published.unwrap_or(0);

    let mut y = area.y;
    let mut next = |height: u16| {
        let rect = Rect::new(area.x, y, area.width, height);
        y += height;
        rect
    };
    let body = next(rows.body);
    let gap = next(rows.gap);
    let pending = next(rows.pending);
    let panel = next(rows.panel);
    let notice = next(rows.notice);
    let menu_area = next(rows.menu);
    let crew_area = next(rows.crew);
    let approval_area = next(rows.approval);
    let bar = next(rows.bar);
    let rule = next(rows.top_edge);
    let band = next(rows.composer);
    let base_rule = next(rows.bottom_edge);
    let agents = next(rows.standing);
    let tray_area = next(rows.tray);
    let status_area = next(rows.status);
    // Rows outside the box start and end where its contents do.
    let inset = |r: Rect| {
        if geometry.boxed {
            Rect::new(r.x + INSET, r.y, r.width - 2 * INSET, r.height)
        } else {
            r
        }
    };

    let buf = frame.buffer_mut();
    app.latest = None;
    app.transcript_area = None;
    render_body(app, body, gap, buf, published);
    // The prompt to press Ctrl+C again takes the notice's row while it is
    // armed; the notice returns when it lapses.
    if app.quitting() {
        line(
            buf,
            inset(notice),
            Line::styled(copy::QUIT, Token::Notice.style(app.tones)),
        );
    } else if let Some(kind) = app.notice {
        let text: &str = match kind {
            Notice::Refused => app.refusal.as_deref().unwrap_or(copy::RETURNED),
            Notice::SampleOnly => copy::SAMPLE_ONLY,
            Notice::NoImages => copy::NO_IMAGES,
            Notice::ReadOnly => copy::READ_ONLY,
            Notice::DraftLimit => copy::DRAFT_LIMIT,
            Notice::NoClipboardImage => copy::NO_CLIPBOARD_IMAGE,
            Notice::NoCommands => copy::NO_COMMANDS,
            Notice::PendingSent => copy::PENDING_SENT,
            Notice::NoPending => copy::NO_PENDING,
            Notice::ImagesWhileRunning => copy::IMAGES_WHILE_RUNNING,
            Notice::PreviewOnly => copy::PREVIEW_ONLY,
            Notice::NoTasks => copy::NO_TASKS,
            Notice::NoCrew => copy::NO_CREW,
            Notice::Returned => copy::RETURNED,
            Notice::Restored => copy::RESTORED,
            Notice::ApprovalKeys => copy::APPROVAL_KEYS_ONLY,
            Notice::ApprovalChooseFirst => copy::APPROVAL_CHOOSE_FIRST,
        };
        line(
            buf,
            inset(notice),
            Line::styled(text, Style::new().fg(Color::Yellow)),
        );
    }
    render_pending(app, inset(pending), buf);
    render_attachments(app, inset(panel), buf);
    render_menu(app, inset(menu_area), buf);
    render_crew(app, crew_area, buf);
    render_approval(app, inset(approval_area), buf);
    render_dialog(app, inset(approval_area), buf);
    render_bar(app, inset(bar), buf);
    let hidden = render_tray(app, tray_area, buf);
    render_standing(app, agents, inset(agents), buf, hidden);
    render_status(app, inset(status_area), buf);

    let visible = usize::from(band.height);
    let total = draft.rows.len();
    let top = app
        .window
        .follow(draft.caret.0, visible, total, geometry.wrap_width);
    let above = top;
    let below = total.saturating_sub(top + visible);
    app.draft_spot = (band.height > 0).then_some(DraftSpot {
        top_row: band.y,
        rows: band.height,
        text_x: band.x + geometry.text_x,
        first: top,
        width: geometry.wrap_width,
    });

    // The box closes only when both edges have rows; otherwise the edges that
    // fit are plain rules. Hidden-row counts ride the edges, so they never
    // take a column from the draft.
    let glyphs = app.frame.glyphs();
    let closed = geometry.boxed && rule.height > 0 && base_rule.height > 0;
    let above_label = (above > 0).then(|| format!("+{above} {}", copy::ABOVE));
    // The tasks list and a shell hold the keyboard outside the composer,
    // so the composer names no key while either is open.
    let listing = matches!(app.focus, Focus::Tasks | Focus::Shell | Focus::Crew);
    let approving = app.approval().is_some();
    let asking = approving || app.dialog.is_some();
    let mut mode = mode::view(app.mode(), !app.draft.is_empty(), area.width);
    if approving {
        mode.placeholder = copy::PLACEHOLDER_APPROVAL;
        mode.hint = (area.width >= mode::HINT_MIN_COLUMNS).then_some(copy::HINT_APPROVAL);
    } else if asking {
        mode.placeholder = copy::PLACEHOLDER_DIALOG;
        mode.hint = (area.width >= mode::HINT_MIN_COLUMNS).then_some(copy::HINT_DIALOG);
    } else if app.handing_off() {
        // A dialog closed: the composer takes keys once this frame is
        // armed, and says so until then.
        mode.placeholder = copy::PLACEHOLDER_PREPARING;
        mode.hint = (area.width >= mode::HINT_MIN_COLUMNS).then_some(copy::HINT_PREPARING);
    } else if app.mode() == mode::Mode::Idle
        && app.draft.is_empty()
        && app
            .dynamic_commands()
            .iter()
            .any(|command| command.kind == crate::runtime::DynamicCommandKind::Skill)
    {
        mode.placeholder = copy::PLACEHOLDER_SKILLS;
    }
    let below_label = if below > 0 {
        Some(format!("+{below} {}", copy::BELOW))
    } else {
        // While the menu offers commands, its key takes the hint's place.
        let completing = !asking
            && !app.handing_off()
            && (app.menu().is_some_and(|menu| !menu.entries.is_empty())
                || app.file_menu().is_some_and(|menu| !menu.entries.is_empty()));
        mode.hint
            .filter(|_| !listing)
            .map(|hint| {
                if completing {
                    copy::TAB_COMPLETES
                } else {
                    hint
                }
            })
            .map(str::to_owned)
    };
    let (activity, above_label) = if rule.is_empty() {
        (None, None)
    } else {
        edge_activity(app, rule.width, above_label)
    };
    composer::edge(
        buf,
        rule,
        glyphs,
        Edge::Top,
        closed,
        activity,
        above_label.as_deref(),
    );
    composer::edge(
        buf,
        base_rule,
        glyphs,
        Edge::Bottom,
        closed,
        None,
        below_label.as_deref(),
    );

    // A waiting approval takes the keyboard: the draft stays, dimmed and
    // without a caret, until the request is settled.
    let editing = app.focus == Focus::Composer && !asking && !app.handing_off();
    let quiet = mode.dim || listing || asking || app.handing_off();
    let text_style = if quiet { dim() } else { Style::new() };
    let prompt_style = if quiet { dim() } else { accent() };
    let limit = geometry.wrap_width.saturating_sub(1).max(1);
    let text_x = band.x + geometry.text_x;
    let text_width = u16::try_from(limit)
        .unwrap_or(u16::MAX)
        .min(band.width.saturating_sub(geometry.text_x));
    for i in 0..visible {
        let y = band.y + i as u16;
        if closed {
            buf.set_string(band.x, y, glyphs.vertical, dim());
            buf.set_string(band.right() - 1, y, glyphs.vertical, dim());
        }
        // The prompt keeps the draft's first row; `^` and `v` mark rows the
        // window hides above and below.
        if let Some(px) = geometry.prompt_x {
            let marker = if top + i == 0 {
                Some((glyphs.prompt, prompt_style))
            } else if i == 0 && above > 0 {
                Some(("^", dim()))
            } else if i + 1 == visible && below > 0 {
                Some(("v", dim()))
            } else {
                None
            };
            if let Some((marker, style)) = marker {
                buf.set_string(band.x + px, y, marker, style);
            }
        }
        if let Some(row) = draft.rows.get(top + i) {
            let text = display(&app.draft.text()[row.start..row.end], limit);
            line(
                buf,
                Rect::new(text_x, y, text_width, 1),
                Line::styled(text, text_style),
            );
        }
    }
    if visible > 0 && app.draft.is_empty() {
        line(
            buf,
            Rect::new(text_x, band.y, text_width, 1),
            Line::styled(
                mode::placeholder(mode.placeholder, area.width, usize::from(text_width)),
                dim(),
            ),
        );
    }
    if rule.is_empty() && visible > 0 {
        let used = if app.draft.is_empty() {
            mode::placeholder(mode.placeholder, area.width, usize::from(text_width)).width()
        } else {
            draft.rows.get(top).map_or(0, |row| {
                display(&app.draft.text()[row.start..row.end], limit).width()
            })
        };
        render_edgeless_activity(app, Rect::new(text_x, band.y, text_width, 1), used, buf);
    }
    if editing && visible > 0 {
        let (row, col) = draft.caret;
        let x = text_x
            .saturating_add(u16::try_from(col).unwrap_or(u16::MAX))
            .min(area.right() - 1);
        frame.set_cursor_position(Position::new(x, band.y + (row - top) as u16));
    }
}

fn line(buf: &mut Buffer, area: Rect, content: Line) {
    if !area.is_empty() {
        buf.set_line(area.x, area.y, &content, area.width);
    }
}

/// The bar above the composer, while it has something to say: the tasks
/// list's or one task's title, then its keys, which give way whole before
/// the title is cut. Bake: the activity is on the box's top edge and the
/// status line on the screen's last rows, so the bar is drawn only for the
/// tray's scopes ([`layout::Needs::bar`]).
fn render_bar(app: &State, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let (mut head, tail) = bar_left(app);
    let width = usize::from(area.width);
    if Line::from(head.clone()).width() + Line::from(tail.clone()).width() <= width {
        head.extend(tail);
    }
    line(buf, area, Line::from(head));
}

/// The status line, the screen's last rows: the session's state dot, the
/// model, its thinking level, its access, and at the row's end the location,
/// then under them the context's reading and the readings the user turned
/// on, as [`status::lines`] lays them out; on one row, as [`status::line`]
/// does, when the screen gives it only one. It starts and ends where the
/// rows above it do. Bake: it is quiet. The model is in the terminal's
/// foreground and the rest is dim, but for the palette's colours where they
/// mean something: the dot's state, full access, a filling context, the
/// cache's share, a detached branch, and the thinking level.
fn render_status(app: &State, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let room = usize::from(area.width);
    let state = app.session_state();
    let rows = if area.height >= 2 {
        status::lines(&app.status, state, room).to_vec()
    } else {
        vec![status::line(&app.status, state, room)]
    };
    for (y, parts) in (area.y..area.bottom()).zip(rows) {
        let spans: Vec<Span> = parts
            .into_iter()
            .map(|part| Span::styled(part.text, tone_style(part.tone, app.tones)))
            .collect();
        line(buf, Rect::new(area.x, y, area.width, 1), Line::from(spans));
    }
}

/// What the box's top edge, `width` cells wide, carries: the activity as its
/// lead, and the hidden-row `label` when it still fits beside it. The activity gives
/// way as [`activity_line`] does until its word alone is left, then the
/// label goes, and only then is the word cut. All but a bare word leaves a
/// rule cell more than it must, so the edge reads as one after it.
fn edge_activity(
    app: &State,
    width: u16,
    label: Option<String>,
) -> (Option<Line<'static>>, Option<String>) {
    let room = composer::lead_room(width, label.as_deref());
    let Some(content) = activity_line(app, room.saturating_sub(1)) else {
        return (None, label);
    };
    if content.width() <= room {
        return (Some(content), label);
    }
    let room = composer::lead_room(width, None);
    let content =
        activity_line(app, room.saturating_sub(1)).map(|content| cut_activity(content, room));
    (content, None)
}

/// `content` cut to `width` cells with an ellipsis in the style it follows.
/// The shimmer styles each grapheme on its own, so the cut is over the whole
/// line rather than within a span.
fn cut_activity(content: Line<'static>, width: usize) -> Line<'static> {
    if content.width() <= width {
        return content;
    }
    let mut spans = Vec::new();
    let mut left = width.saturating_sub(1);
    let mut style = Style::new();
    'cut: for span in &content.spans {
        for grapheme in span.content.graphemes(true) {
            if grapheme.width() > left {
                break 'cut;
            }
            left -= grapheme.width();
            style = span.style;
            spans.push(Span::styled(grapheme.to_owned(), style));
        }
    }
    if width > 0 {
        spans.push(Span::styled("…", style));
    }
    Line::from(spans)
}

/// The activity on a screen too short for the box's top edge, on the draft's
/// one row `area`, whose text or placeholder takes `used` cells: at the
/// row's right end, two cells after the text, while its word fits there. An
/// empty draft's placeholder gives it the row when it does not; a typed
/// draft never does.
fn render_edgeless_activity(app: &State, area: Rect, used: usize, buf: &mut Buffer) {
    let width = usize::from(area.width);
    let free = width.saturating_sub(used + 2);
    let Some(content) = activity_line(app, free) else {
        return;
    };
    let cells = content.width();
    if cells <= free {
        let x = area.right() - cells as u16;
        line(buf, Rect::new(x, area.y, cells as u16, 1), content);
    } else if app.draft.is_empty()
        && let Some(content) = activity_line(app, width)
    {
        line(buf, area, Line::raw(" ".repeat(width)));
        line(buf, area, cut_activity(content, width));
    }
}

/// Fewest cells of a phase worth drawing cut; a shorter cut names nothing.
const PHASE_MIN: usize = 8;

/// The activity in `width` cells: while a turn or a compaction runs, its
/// shimmering word, the phase, and the time, `Blooming…  reading
/// transcript.rs · 12s`; once it has ended, how, until the next prompt,
/// `✓ Completed  1s`. The phase, which the runtime writes, is put on one
/// line without escapes, and gives way first, cut and then whole, then the
/// time; the word stays, wider than `width` or not.
fn activity_line(app: &State, width: usize) -> Option<Line<'static>> {
    if let Some(sample) = app.activity {
        let elapsed = app.now.saturating_sub(sample.started);
        let (hue, phases) = match sample.kind {
            ActivityKind::Turn => (Hue::Running, copy::SAMPLE_PHASES),
            ActivityKind::Compaction => (Hue::Compacting, copy::COMPACTING_PHASES),
        };
        // A runtime turn shows the phase its runtime reported; a sample
        // steps through its own.
        let step = elapsed.as_secs() / copy::PHASE_SECONDS;
        let phase = match (&app.phase, sample.runtime) {
            (Some(phase), true) => tasks::one_line(phase),
            (None, true) => copy::FIRST_PHASE.to_owned(),
            (_, false) => phases[step as usize % phases.len()].to_owned(),
        };
        let word = format!("{}…", sample.word);
        let time = activity::format_elapsed(elapsed);
        let room = width.saturating_sub(word.width());
        let phase_room = room.saturating_sub(2 + 3 + time.width());
        let tail = if !phase.is_empty() && phase_room >= phase.width().min(PHASE_MIN) {
            format!("  {} · {time}", fit_phase(&phase, phase_room))
        } else if room >= 2 + time.width() {
            format!("  {time}")
        } else {
            String::new()
        };
        let mut spans = activity::shimmer_spans(&word, elapsed, app.tones, hue, app.tones.moves());
        spans.push(Span::styled(tail, dim()));
        return Some(Line::from(spans));
    }
    let summary = app.summary?;
    // The ending's mark is the transcript's for a call that ended alike, in
    // its colour; the words are dim, as the row is a note, not an event.
    let look = task_look(app);
    let (mark, words) = match summary.outcome {
        Outcome::Completed if summary.kind == ActivityKind::Compaction => (
            transcript::mark_of(transcript::CallState::Done, look),
            copy::COMPACTED,
        ),
        Outcome::Completed => (
            transcript::mark_of(transcript::CallState::Done, look),
            copy::COMPLETED,
        ),
        Outcome::Interrupted => (
            (look.marks().cancelled, transcript::yellow(look)),
            copy::INTERRUPTED,
        ),
        Outcome::Failed => (
            transcript::mark_of(transcript::CallState::Failed, look),
            copy::FAILED_TURN,
        ),
    };
    let time = activity::format_elapsed(summary.elapsed);
    let head = format!("{} {words}", mark.0);
    let tail = if head.width() + 2 + time.width() <= width {
        format!("  {time}")
    } else {
        String::new()
    };
    Some(Line::from(vec![
        Span::styled(mark.0, mark.1),
        Span::styled(format!(" {words}{tail}"), dim()),
    ]))
}

/// `phase` cut to `room` cells.
///
/// Bake: the count of calls running beside the one a phase names, as in
/// `reading transcript.rs +2`, stays whole when the name before it is cut:
/// `reading trans… +2`.
fn fit_phase(phase: &str, room: usize) -> String {
    if phase.width() <= room {
        return phase.to_owned();
    }
    let counted = phase.rsplit_once(" +").filter(|(name, count)| {
        !name.trim().is_empty() && !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit())
    });
    match counted {
        Some((name, count)) if room > count.width() + 2 + PHASE_MIN / 2 => {
            format!("{} +{count}", fit(name, room - count.width() - 2))
        }
        _ => fit(phase, room),
    }
}

/// The bar's text while it has something to say, as a head that stays and
/// a tail that gives way: the tasks list's or one task's title and keys.
fn bar_left(app: &State) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    match app.focus {
        Focus::Composer | Focus::Tasks => (Vec::new(), Vec::new()),
        // A breadcrumb, as a catalogue's: where it came from, then where it
        // is, by the name or id the list shows.
        Focus::Shell => breadcrumb(
            app,
            app.selected_job().map(|job| job.id.as_str()),
            copy::TASKS_SHELL_KEYS,
        ),
        Focus::Inspect => breadcrumb(
            app,
            app.selected_agent().map(|agent| agent.name.as_str()),
            copy::TASKS_LEDGER_KEYS,
        ),
        Focus::Crew => {
            let name = app
                .crew_viewed
                .and_then(|id| app.crew.iter().find(|member| member.id == id))
                .map(|member| tasks::one_line(&member.name))
                .unwrap_or_default();
            (
                vec![
                    Span::styled(copy::CREW, accent().add_modifier(Modifier::UNDERLINED)),
                    Span::styled(" / ", dim()),
                    Span::styled(name, Style::new().add_modifier(Modifier::BOLD)),
                ],
                vec![Span::styled(format!("  {}", copy::CREW_KEYS), dim())],
            )
        }
    }
}

/// The bar's head while one task is open, `Tasks / bash-2`, and its keys.
fn breadcrumb(
    app: &State,
    name: Option<&str>,
    keys: &str,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    (
        vec![
            Span::styled(
                tasks::label(app.live),
                accent().add_modifier(Modifier::UNDERLINED),
            ),
            Span::styled(" / ", dim()),
            Span::styled(
                tasks::one_line(name.unwrap_or_default()),
                Style::new().add_modifier(Modifier::BOLD),
            ),
        ],
        vec![Span::styled(format!("  {keys}"), dim())],
    )
}

/// Rows a menu of `count` entries lists: up to [`completion::MENU_ROWS`]
/// and a count of the rest.
fn listed_rows(count: usize) -> usize {
    count.min(completion::MENU_ROWS) + usize::from(count > completion::MENU_ROWS)
}

/// The file menu's status rows, stacked under its list:
/// nothing found, still looking, and why discovery failed.
fn file_status(menu: &FileMenu) -> Vec<(String, bool)> {
    let mut rows = Vec::new();
    if menu.entries.is_empty() && !menu.loading {
        rows.push((copy::NO_FILES.to_owned(), false));
    }
    if menu.loading {
        rows.push((copy::FILES_LOADING.to_owned(), false));
    }
    if let Some(error) = &menu.error {
        rows.push((format!("{}: {error}", copy::FILES_ERROR), true));
    }
    rows
}

/// Rows the menus want: the slash menu's commands, or one row saying none
/// match; the file menu's mentions and its status rows; or, once the slash
/// menu has closed on a typed command, its usage line.
fn menu_rows(app: &State) -> u16 {
    let rows = if let Some(menu) = app.menu() {
        listed_rows(menu.entries.len()).max(1)
    } else if let Some(menu) = app.file_menu() {
        (listed_rows(menu.entries.len()) + file_status(&menu).len()).max(1)
    } else if app.focus == Focus::Composer {
        usize::from(app.usage().is_some())
    } else {
        0
    };
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// One status row under a menu, past the rail: dim, or in the failed red.
fn status_row(app: &State, text: &str, error: bool, area: Rect, buf: &mut Buffer) {
    let style = if error {
        match app.tones {
            Tones::TrueColor => Style::new().fg(Color::Rgb(0xef, 0x44, 0x44)),
            Tones::Ansi => Style::new().fg(Color::Red),
            Tones::None => Style::new(),
        }
    } else {
        dim()
    };
    line(
        buf,
        area,
        Line::styled(fit(&format!("  {text}"), usize::from(area.width)), style),
    );
}

/// `text` cut from its start to `width` cells, with `…` standing for what
/// was cut, as Ink's `truncate-start` cuts a long path to keep its name.
fn fit_start(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut kept = Vec::new();
    let mut used = 0;
    for grapheme in text.graphemes(true).rev() {
        let cells = grapheme.width();
        if used + cells + 1 > width {
            break;
        }
        kept.push(grapheme);
        used += cells;
    }
    if width == 0 {
        return String::new();
    }
    kept.reverse();
    format!("…{}", kept.concat())
}

/// The file menu, drawn as the slash menu is: a `▸` on the selected row, the
/// mentions in a column sized to the longest, up to 40 cells, a long one cut
/// from its start; each row's kind after it only when the rows shown mix
/// files and directories. Its status rows follow.
fn render_file_menu(app: &State, menu: &FileMenu, area: Rect, buf: &mut Buffer) {
    let asking = Token::High.style(app.tones);
    let status = file_status(menu);
    let rows = usize::from(area.height).saturating_sub(status.len());
    let count = menu.entries.len();
    let mut y = area.y;
    if count > 0 && rows > 0 {
        let shown = if count > rows {
            rows.saturating_sub(1).max(1)
        } else {
            count
        };
        let first = (menu.selected + 1).saturating_sub(shown).min(count - shown);
        let visible = &menu.entries[first..first + shown];
        let mixed = visible.iter().any(|c| c.kind != visible[0].kind);
        let column = visible
            .iter()
            .map(|c| c.name.width() + 2)
            .max()
            .unwrap_or(0)
            .clamp(8, 40);
        let marker = if app.frame == FrameStyle::Classic {
            ">"
        } else {
            "▸"
        };
        for (i, choice) in visible.iter().enumerate() {
            let active = first + i == menu.selected;
            let name = fit_start(&choice.name, column);
            let pad = column.saturating_sub(name.width());
            let kind = match (mixed, choice.kind) {
                (false, _) => "",
                (true, PathKind::File) => copy::FILE,
                (true, PathKind::Directory) => copy::DIRECTORY,
            };
            let content = Line::from(vec![
                Span::styled(
                    if active {
                        format!("{marker} ")
                    } else {
                        "  ".into()
                    },
                    asking.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{name}{}", " ".repeat(pad)),
                    if active {
                        asking.add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    },
                ),
                Span::styled(kind, if active { Style::new() } else { dim() }),
            ]);
            line(buf, Rect::new(area.x, y, area.width, 1), content);
            y += 1;
        }
        if shown < count && rows > 1 {
            line(
                buf,
                Rect::new(area.x, y, area.width, 1),
                Line::styled(
                    format!("  +{} {}", count - shown, copy::MORE_MATCHES),
                    dim(),
                ),
            );
            y += 1;
        }
    }
    for (text, error) in status {
        if y >= area.bottom() {
            break;
        }
        status_row(app, &text, error, Rect::new(area.x, y, area.width, 1), buf);
        y += 1;
    }
}

/// The slash menu above the box: a
/// `▸` on the selected row, the names in a column sized to the longest, and
/// each command's hint and description after it, dim unless selected. More
/// commands than rows keep the selected one in view and count the rest.
fn render_menu(app: &State, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let asking = Token::High.style(app.tones);
    if let Some(menu) = app.file_menu() {
        render_file_menu(app, &menu, area, buf);
        return;
    }
    let Some((menu, mention_start)) = app.composer_menu() else {
        if let Some(command) = app.usage() {
            let text = format!(
                "/{} {}  {}",
                command.name,
                command.hint.as_deref().unwrap_or_default(),
                command.description
            );
            line(
                buf,
                Rect::new(area.x, area.y, area.width, 1),
                Line::styled(fit(&text, usize::from(area.width)), dim()),
            );
        }
        return;
    };
    if menu.entries.is_empty() {
        let row = Rect::new(area.x, area.y, area.width, 1);
        let message = if mention_start.is_some() {
            copy::NO_SKILLS
        } else {
            copy::NO_COMPLETIONS
        };
        status_row(app, message, false, row, buf);
        return;
    }
    let width = usize::from(area.width);
    let rem = width.saturating_sub(2);
    let rows = usize::from(area.height);
    let count = menu.entries.len();
    let shown = if count > rows {
        rows.saturating_sub(1).max(1)
    } else {
        count
    };
    let first = (menu.selected + 1).saturating_sub(shown).min(count - shown);
    let names = menu
        .entries
        .iter()
        .map(|c| c.name.width() + 1)
        .max()
        .unwrap_or(0);
    let column = (names + 2).clamp(8, 40).min(rem);
    let name_max = if column > 2 { column - 2 } else { column };
    let about_max = rem.saturating_sub(column);
    let marker = if app.frame == FrameStyle::Classic {
        ">"
    } else {
        "▸"
    };
    let prefix = if mention_start.is_some() { '$' } else { '/' };
    for (i, command) in menu.entries.iter().enumerate().skip(first).take(shown) {
        let active = i == menu.selected;
        let raw_name = format!("{prefix}{}", command.name);
        let name = fit(&raw_name, name_max);
        let raw_about = match command.hint.as_deref() {
            Some(hint) => format!("{hint}  {}", command.description),
            None => command.description.to_string(),
        };
        let about = fit(&raw_about, about_max);
        let pad = column.saturating_sub(name.width());
        let content = Line::from(vec![
            Span::styled(
                if active {
                    format!("{marker} ")
                } else {
                    "  ".into()
                },
                asking.add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{name}{}", " ".repeat(pad)),
                if active {
                    asking.add_modifier(Modifier::BOLD)
                } else {
                    Style::new()
                },
            ),
            Span::styled(about, if active { Style::new() } else { dim() }),
        ]);
        let y = area.y + (i - first) as u16;
        line(buf, Rect::new(area.x, y, area.width, 1), content);
    }
    if shown < count {
        let y = area.y + shown as u16;
        if y < area.bottom() {
            line(
                buf,
                Rect::new(area.x, y, area.width, 1),
                Line::styled(
                    fit(
                        &format!("  +{} {}", count - shown, copy::MORE_MATCHES),
                        width,
                    ),
                    dim(),
                ),
            );
        }
    }
}

/// Items a panel above the box lists before it counts the rest.
const PANEL_ITEMS: usize = 3;

/// Rows a panel above the box wants for `count` items: its title, up to
/// [`PANEL_ITEMS`] items and one more row, which holds the next item or a
/// count of the rest, and its footer.
fn panel_rows(count: usize) -> u16 {
    if count == 0 {
        return 0;
    }
    let items = count.min(PANEL_ITEMS + 1);
    u16::try_from(items + 2).unwrap_or(u16::MAX)
}

/// The staged images above the box:
/// `Staged attachments: 2` in blue, a numbered line for each image, and a
/// footer.
fn render_attachments(app: &State, area: Rect, buf: &mut Buffer) {
    let items: Vec<String> = app
        .attachments
        .iter()
        .enumerate()
        .map(|(index, (_, image))| format!("{}. {}", index + 1, image.summary()))
        .collect();
    let title = format!("{}: {}", copy::ATTACHMENTS_TITLE, items.len());
    let style = Token::High.style(app.tones);
    render_panel(&title, style, &items, copy::ATTACHMENTS_HELP, area, buf);
}

/// The prompts the runtime holds above the box: `Pending input` in amber, a
/// line for each prompt with where it will be admitted, `Next step: …`, and
/// the key that sends them now. A prompt of several lines reads as one, its
/// breaks shown as spaces, and is cut to the row.
fn render_pending(app: &State, area: Rect, buf: &mut Buffer) {
    let width = usize::from(area.width);
    let items: Vec<String> = app
        .pending
        .iter()
        .map(|waiting| {
            let target = match waiting.target {
                Target::NextStep => copy::NEXT_STEP,
                Target::NextTurn => copy::NEXT_TURN,
            };
            let text = waiting
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            fit(&format!("{target}: {text}"), width)
        })
        .collect();
    let style = Token::Notice.style(app.tones);
    render_panel(copy::PENDING, style, &items, copy::PENDING_HELP, area, buf);
}

/// `text` cut to `width` cells, between graphemes, with `…` standing for
/// what was cut.
pub(crate) fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let cells = grapheme.width();
        if used + cells + 1 > width {
            break;
        }
        out.push_str(grapheme);
        used += cells;
    }
    if width > 0 {
        out.push('…');
    }
    out
}

/// One panel above the box: a title in its tone, a dim line per item, and a
/// dim footer. Short of rows, the footer and then the items give way, a
/// count standing for those left out, and the title stays to say why.
fn render_panel(
    title: &str,
    style: Style,
    items: &[String],
    footer: &str,
    area: Rect,
    buf: &mut Buffer,
) {
    if area.is_empty() || items.is_empty() {
        return;
    }
    let count = items.len();
    let mut lines = vec![Line::styled(title.to_owned(), style)];
    let room = usize::from(area.height) - 1;
    let with_footer = room >= 2;
    let slots = room - usize::from(with_footer);
    let shown = if count > slots {
        slots.saturating_sub(1)
    } else {
        count
    };
    for item in &items[..shown] {
        lines.push(Line::styled(item.clone(), dim()));
    }
    if shown < count && slots > 0 {
        lines.push(Line::styled(
            format!("+{}", cards::count(count - shown, copy::MORE_LINE_NOUNS)),
            dim(),
        ));
    }
    if with_footer {
        lines.push(Line::styled(footer.to_owned(), dim()));
    }
    for (i, content) in lines.into_iter().enumerate() {
        line(
            buf,
            Rect::new(area.x, area.y + i as u16, area.width, 1),
            content,
        );
    }
}

/// The crew panel above the composer ([`crate::crew`]).
fn render_crew(app: &State, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let elapsed = app.now.saturating_sub(app.crew_at);
    let lines = crate::crew::lines(
        &app.crew,
        usize::from(area.width),
        usize::from(area.height),
        app.now,
        elapsed,
        task_look(app),
    );
    for (row, line) in lines.into_iter().take(usize::from(area.height)).enumerate() {
        let y = area.y + u16::try_from(row).unwrap_or(u16::MAX);
        buf.set_line(area.x, y, &line, area.width);
    }
}

/// The tasks' standing row under the composer ([`tasks::standing`]). At
/// its right end, the key that opens the tray while the composer has the
/// keyboard and the terminal is wide enough for keys; while the tray is
/// open, its rows out of view, `+N above · +M below`, at any width they
/// fit, so the list never leaves a task out without a word. The row gives
/// way to either as it gives way to its own parts.
///
/// Under it, in the rest of `region`, several running tasks take a row each
/// ([`tasks::running_rows`]). With one, or without room for any row, the
/// newest is named on the row itself, and with none, the last failure.
fn render_standing(
    app: &State,
    region: Rect,
    area: Rect,
    buf: &mut Buffer,
    (above, below): (usize, usize),
) {
    if area.is_empty() {
        return;
    }
    let tail = if app.focus == Focus::Composer {
        (region.width >= HINT_MIN_COLUMNS).then(|| copy::TASKS_KEY.to_owned())
    } else {
        let mut counts = Vec::new();
        if above > 0 {
            counts.push(format!("+{above} {}", copy::ABOVE));
        }
        if below > 0 {
            counts.push(format!("+{below} {}", copy::BELOW));
        }
        (!counts.is_empty()).then(|| counts.join(copy::STATUS_SEP))
    };
    // Bake: while the tray is open, the counts are enough; naming a task
    // there would repeat or rival what the tray shows.
    let running = app.running_tasks();
    let rows = tasks::running_rows(
        &running,
        usize::from(region.height - 1),
        app.task_clock(),
        usize::from(region.width),
        task_look(app),
    );
    let named = (app.focus == Focus::Composer && rows.is_empty())
        .then(|| running.first().copied().or_else(|| app.last_failed()))
        .flatten();
    let hidden = if rows.is_empty() {
        0
    } else {
        running.len() - rows.len()
    };
    let (left, right) = tasks::standing(
        &app.tasks(),
        named,
        hidden,
        app.task_clock(),
        usize::from(area.width),
        task_look(app),
        app.live,
        tail.as_deref(),
    );
    for (y, row) in (region.y + 1..).zip(rows) {
        line(buf, Rect::new(region.x, y, region.width, 1), row);
    }
    line(buf, area, left);
    let cells = right.width();
    if cells > 0 && cells <= usize::from(area.width) {
        let x = area.right() - cells as u16;
        line(buf, Rect::new(x, area.y, cells as u16, 1), right);
    }
}

/// A status-line run's style: the model in the terminal's foreground,
/// values and labels dim, and colours from [`crate::palette`].
fn tone_style(tone: Tone, tones: Tones) -> Style {
    match tone {
        Tone::Anchor => Style::new(),
        Tone::Plain | Tone::Dim => Token::Muted.style(tones),
        Tone::Ink(token) => token.style(tones),
        // A callsign: bold in its hue, or bold alone without colour.
        Tone::Hue(hue) => {
            let (r, g, b) = status::hue_rgb(hue);
            let bold = Style::new().add_modifier(Modifier::BOLD);
            match tones {
                Tones::TrueColor => bold.fg(Color::Rgb(r, g, b)),
                Tones::Ansi => bold.fg(Color::Indexed(crate::svg::indexed(r, g, b))),
                Tones::None => bold,
            }
        }
    }
}

/// The finished SVG images whose every row is among `screen`'s, which
/// start at `x`, `y`.
fn images_on(
    view: &transcript::Transcript,
    screen: &[(transcript::Anchor, Line<'static>)],
    x: u16,
    y: u16,
) -> Vec<crate::state::ImagePlacement> {
    let mut placed = Vec::new();
    let mut seen = None;
    for (i, (at, _)) in screen.iter().enumerate() {
        if seen == Some(at.row) {
            continue;
        }
        seen = Some(at.row);
        let Some((line, column, image)) = view.image(at.row) else {
            continue;
        };
        // The image's first row on screen, and every row after it.
        let Some(first) = screen[i..]
            .iter()
            .position(|(other, _)| other.row == at.row && other.line == line)
            .map(|offset| i + offset)
        else {
            continue;
        };
        let rows = usize::from(image.rows);
        let whole = (0..rows).all(|k| {
            screen
                .get(first + k)
                .is_some_and(|(other, _)| other.row == at.row && other.line == line + k)
        });
        if whole {
            placed.push(crate::state::ImagePlacement {
                x: x + column,
                y: y + first as u16,
                image,
            });
        }
    }
    placed
}

/// The transcript viewport and its scroll indicator.
///
/// The scroll indicator takes the gap row just under the body, so it reads
/// with the box rather than over the text. The planner grants the gap before
/// any viewport row, so a viewport always has one under it.
fn render_transcript(
    app: &mut State,
    area: Rect,
    gap: Rect,
    buf: &mut Buffer,
    published: Option<usize>,
) {
    let rows = area.height;
    let hint = (gap.height > 0).then_some(gap);
    // The last column is the scrollbar's, whether or not it is drawn, so
    // the text never reflows when the history outgrows the viewport.
    let bar = area.width > SCROLLBAR_MIN_WIDTH;
    let width = area.width - u16::from(bar);
    let classic = app.frame == FrameStyle::Classic;
    let view = &mut app.transcript;
    view.resize(
        usize::from(width),
        usize::from(rows),
        Look {
            tones: app.tones,
            classic,
            lit: transcript::lit(app.now),
            mermaid: app.mermaid,
        },
    );
    let range = app.selecting.range();
    let inline_follow = published.is_some() && view.following();
    let screen: Vec<_> = view
        .screen_rows(usize::from(rows))
        .into_iter()
        .filter(|(at, _)| !inline_follow || at.row >= published.unwrap_or(0))
        .collect();
    // Inline, live rows sit against the controls.
    let offset = if inline_follow {
        rows.saturating_sub(screen.len() as u16)
    } else {
        0
    };
    app.svg_images = if published.is_none() {
        images_on(view, &screen, area.x, area.y + offset)
    } else {
        // Inline, rows pass into the scrollback, where an image placed
        // over them would not follow.
        Vec::new()
    };
    for (i, (at, content)) in screen.into_iter().enumerate() {
        let y = area.y + offset + i as u16;
        // The cells a selection covers are drawn reversed, keeping their
        // own colours, as a terminal draws its own selection.
        let selected = range.and_then(|range| line_columns(range, at, &content.to_string()));
        line(buf, Rect::new(area.x, y, width, 1), content);
        if let Some((from, to)) = selected {
            for column in from..to.min(usize::from(width)) {
                buf[(area.x + column as u16, y)]
                    .modifier
                    .insert(Modifier::REVERSED);
            }
        }
    }
    app.transcript_area = Some(Area {
        x: area.x,
        y: area.y + offset,
        width,
        rows: rows - offset,
    })
    .filter(|area| area.rows > 0);
    let thumb = (bar && !inline_follow)
        .then(|| view.thumb(usize::from(rows)))
        .flatten();
    app.track = thumb.map(|_| ScrollTrack {
        column: area.x + width,
        top: area.y,
        rows,
    });
    if let Some(thumb) = thumb {
        let (glyphs, styles) = scrollbar_look(app.tones, classic, app.dragging);
        for i in 0..usize::from(rows) {
            let on = (thumb.start..thumb.start + thumb.len).contains(&i);
            let (glyph, style) = if on {
                (glyphs.0, styles.0)
            } else {
                (glyphs.1, styles.1)
            };
            buf[(area.x + width, area.y + i as u16)]
                .set_symbol(glyph)
                .set_style(style);
        }
    }
    if let Some(row) = hint {
        // The hint ends where the rows under the box do, inset from the
        // edge when the composer is boxed.
        let right = if composer::geometry(area.width).boxed {
            INSET
        } else {
            0
        };
        let hint_width = width.min(area.width.saturating_sub(right));
        render_scroll_hint(app, Rect::new(row.x, row.y, hint_width, 1), buf);
    }
}

/// The scroll indicator. While following output, nothing. While reading,
/// a pill centred under the text:
/// `↓ 12 lines below · Ctrl+End`, or `↓ New output · …` in yellow once
/// output arrives below. The pill gives up its key, then its count, before
/// it would be cut. Pressing it follows output again.
fn render_scroll_hint(app: &mut State, row: Rect, buf: &mut Buffer) {
    // Whether a selection was copied takes the row for a moment, at the
    // right, apart from the transcript's text.
    if let Some((outcome, _)) = app.copied {
        // Green when a native tool confirmed the copy, cool blue when OSC 52
        // was sent best-effort, and red when copying failed or was refused.
        let (text, rgb, ansi) = match outcome {
            crate::state::CopyOutcome::Copied => (copy::COPIED, (0x22, 0xc5, 0x5e), Color::Green),
            crate::state::CopyOutcome::SentToTerminal => {
                let label = if usize::from(row.width) >= copy::COPY_SENT.len() {
                    copy::COPY_SENT
                } else {
                    copy::COPY_SENT_SHORT
                };
                (label, (0x38, 0xbd, 0xf8), Color::Cyan)
            }
            crate::state::CopyOutcome::Failed => {
                (copy::COPY_FAILED, (0xef, 0x44, 0x44), Color::Red)
            }
        };
        let cells = (text.len() as u16).min(row.width);
        let style = match app.tones {
            Tones::TrueColor => Style::new().fg(Color::Rgb(rgb.0, rgb.1, rgb.2)),
            Tones::Ansi => Style::new().fg(ansi),
            Tones::None => Style::new(),
        }
        .add_modifier(Modifier::BOLD);
        line(
            buf,
            Rect::new(row.x + row.width - cells, row.y, cells, 1),
            Line::styled(text, style),
        );
        return;
    }
    let view = &app.transcript;
    // Following output, the row stays clear; the banner's first tip names
    // the scroll keys instead ([`crate::tips`]).
    if view.following() {
        return;
    }
    let below = view.total().saturating_sub(view.offset() + view.height);
    let fresh = view.new_below();
    let Some(pill) = scroll_pill(below, fresh, app.tones, usize::from(row.width)) else {
        return;
    };
    let cells = pill.width() as u16;
    let x = row.x + (row.width - cells) / 2;
    line(buf, Rect::new(x, row.y, cells, 1), pill);
    app.latest = Some(Spot {
        column: x,
        row: row.y,
        width: cells,
    });
}

/// The reading pill at its widest that fits `width`, padded a cell each side.
fn scroll_pill(below: usize, fresh: bool, tones: Tones, width: usize) -> Option<Line<'static>> {
    let (text, key, back) = match tones {
        Tones::TrueColor if fresh => (
            Style::new().fg(Color::Rgb(0xfd, 0xe6, 0x8a)),
            Style::new().fg(Color::Rgb(0xca, 0xb8, 0x6a)),
            Some(Color::Rgb(0x3a, 0x34, 0x16)),
        ),
        Tones::TrueColor => (
            Style::new().fg(Color::Rgb(0x7d, 0xd3, 0xfc)),
            Style::new().fg(Color::Rgb(0x9c, 0xa3, 0xaf)),
            Some(Color::Rgb(0x25, 0x28, 0x2f)),
        ),
        Tones::Ansi => (
            Style::new().fg(if fresh { Color::Yellow } else { Color::Cyan }),
            dim(),
            None,
        ),
        Tones::None => (Style::new().add_modifier(Modifier::BOLD), dim(), None),
    };
    let count = cards::count(below, copy::LINES_BELOW_NOUNS);
    let key_tail = Some(format!(" · {}", copy::LATEST_KEY));
    // Widest first: the key goes, then the count.
    let candidates: Vec<(String, Option<String>)> = if fresh {
        let new = format!("↓ {}", copy::NEW_OUTPUT);
        vec![
            (format!("{new} · {count}"), key_tail.clone()),
            (format!("{new} · {count}"), None),
            (new.clone(), key_tail),
            (new, None),
        ]
    } else {
        vec![
            (format!("↓ {count}"), key_tail),
            (format!("↓ {count}"), None),
            (format!("↓ {below}"), None),
        ]
    };
    for (head, tail) in candidates {
        let cells = 2 + head.width() + tail.as_ref().map_or(0, |t| t.width());
        if cells > width {
            continue;
        }
        let paint = |style: Style| back.map_or(style, |bg| style.bg(bg));
        let mut spans = vec![Span::styled(format!(" {head}"), paint(text))];
        if let Some(tail) = tail {
            spans.push(Span::styled(tail, paint(key)));
        }
        spans.push(Span::styled(" ", paint(text)));
        return Some(Line::from(spans));
    }
    None
}

/// Columns the transcript needs before it gives one to the scrollbar.
const SCROLLBAR_MIN_WIDTH: u16 = 20;

/// The scrollbar's glyphs and styles, thumb then track. The thumb is a heavy
/// rule on a thin one, grey on dark grey, and accented while dragged; under
/// `NO_COLOR` the thumb is bold and the track dim; the classic frame draws
/// ASCII.
fn scrollbar_look(
    tones: Tones,
    classic: bool,
    dragging: bool,
) -> ((&'static str, &'static str), (Style, Style)) {
    let glyphs = if classic { ("#", "|") } else { ("┃", "│") };
    let styles = match tones {
        Tones::TrueColor => (
            Style::new().fg(if dragging {
                Color::Rgb(0x0e, 0xa5, 0xe9)
            } else {
                Color::Rgb(0x9c, 0xa3, 0xaf)
            }),
            Style::new().fg(Color::Rgb(0x37, 0x41, 0x51)),
        ),
        Tones::Ansi => (
            Style::new().fg(if dragging { Color::Cyan } else { Color::Gray }),
            Style::new().fg(Color::DarkGray),
        ),
        Tones::None => (Style::new().add_modifier(Modifier::BOLD), dim()),
    };
    (glyphs, styles)
}

fn render_body(app: &mut State, area: Rect, gap: Rect, buf: &mut Buffer, published: Option<usize>) {
    if area.is_empty() {
        return;
    }
    // The transcript stays in view whatever holds the keyboard; a list or
    // one agent or shell opens in the tray under the controls.
    render_transcript(app, area, gap, buf, published);
}

/// The tray under the controls: the tasks list with the selected task kept
/// in view, one agent's ledger from its top, or one shell's newest output.
/// Returns what is out of view above and below: tasks in the list, lines
/// otherwise.
fn render_tray(app: &mut State, area: Rect, buf: &mut Buffer) -> (usize, usize) {
    if area.is_empty() {
        return (0, 0);
    }
    let rows = usize::from(area.height);
    let Tray {
        lines,
        selected,
        most,
        counted,
        footer,
        ..
    } = tray(app, usize::from(area.width), rows);
    if let Some(most) = most {
        if app.focus == Focus::Crew {
            app.crew_most = most;
            app.crew_scroll = app.crew_scroll.min(most);
        } else {
            app.shell_most = most;
            app.shell_scroll = app.shell_scroll.min(most);
        }
    }
    let footer = footer.filter(|_| rows >= 2);
    let body_rows = rows - usize::from(footer.is_some());
    // The first rows, the subtitle among them, unless the selected entry
    // lies below them; then the window ends on it, or starts on it when it
    // is taller than the tray.
    let skip = selected.map_or(0, |at| at.end.saturating_sub(body_rows).min(at.start));
    let hidden = match counted {
        Some(at) => (
            at.iter().filter(|&&row| row < skip).count(),
            at.iter().filter(|&&row| row >= skip + body_rows).count(),
        ),
        None => (skip, lines.len().saturating_sub(skip + body_rows)),
    };
    for (i, content) in lines.into_iter().skip(skip).take(body_rows).enumerate() {
        line(
            buf,
            Rect::new(area.x, area.y + i as u16, area.width, 1),
            content,
        );
    }
    if let Some(footer) = footer {
        line(
            buf,
            Rect::new(area.x, area.y + (rows - 1) as u16, area.width, 1),
            footer,
        );
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui_core::backend::TestBackend;
    use ratatui_core::terminal::Terminal;

    use crate::activity::Tones;
    use crate::frame::FrameStyle;
    use crate::keys::{Key, KeyInput, Mods};
    use crate::mention::Candidate;
    use std::time::Duration;

    use crate::state::{
        Activity, COPIED, EDGE_SCROLL, Effect, Mouse, MouseKind, Msg, QUIT_WINDOW, update,
    };

    /// Columns where boxed draft text starts.
    const TEXT_X: u16 = 4;

    /// Draws `app` on a fresh screen. The composer window persists in `app`
    /// from one draw to the next, as it does between frames.
    fn draw(app: &mut State, width: u16, height: u16) -> (Vec<String>, Position) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(app, f)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        // A wide symbol's trailing cells are blank fillers; skip them so each
        // row string has the screen's width.
        let rows = (0..height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < width {
                    let symbol = buffer[(x, y)].symbol();
                    row.push_str(symbol);
                    x += editor::cell_width(symbol).max(1) as u16;
                }
                row
            })
            .collect();
        (rows, terminal.get_cursor_position().unwrap())
    }

    fn key(app: &mut State, key: Key) -> Vec<Effect> {
        update(app, Msg::Key(KeyInput::plain(key)))
    }

    /// Draws `app` as the inline writer does, in the held region's rows at
    /// the bottom of a `height`-row terminal.
    fn draw_inline(app: &mut State, width: u16, height: u16) -> (Vec<String>, Position) {
        let held = inline_height(app, width, height).min(height);
        let mut terminal = Terminal::new(TestBackend::new(width, held)).unwrap();
        terminal.draw(|f| render_inline(app, f, 0, height)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let rows = (0..held)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < width {
                    let symbol = buffer[(x, y)].symbol();
                    row.push_str(symbol);
                    x += editor::cell_width(symbol).max(1) as u16;
                }
                row
            })
            .collect();
        (rows, terminal.get_cursor_position().unwrap())
    }

    /// A transcript row's text without the scrollbar's column or trailing
    /// blanks.
    fn text(row: &str) -> &str {
        row.trim_end_matches(['│', '┃', '|', '#', ' '])
    }

    /// What the composer's top edge says, its rule and corners left out.
    fn on_edge(row: &str) -> &str {
        row.trim_matches(['╭', '╮', '─', ' '])
    }

    /// Draws `app` as the inline writer does with `published` rows already
    /// in scrollback.
    fn draw_inline_published(
        app: &mut State,
        width: u16,
        height: u16,
        published: usize,
    ) -> (Vec<String>, Position) {
        let held = inline_height(app, width, height).min(height);
        let mut terminal = Terminal::new(TestBackend::new(width, held)).unwrap();
        terminal
            .draw(|f| render_inline(app, f, published, height))
            .unwrap();
        let rows = screen(&terminal);
        (rows, terminal.get_cursor_position().unwrap())
    }

    fn row_index(rows: &[String], needle: &str) -> usize {
        rows.iter()
            .position(|r| r.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not found in {rows:#?}"))
    }

    fn lines(count: usize) -> State {
        let mut app = State::default();
        for i in 0..count {
            if i > 0 {
                app.draft.newline();
            }
            app.draft.type_text(&format!("line{i}"));
        }
        app
    }

    // Bake: a secret field is drawn masked at every width and frame style,
    // and the draft stays in the dimmed composer.
    #[test]
    fn a_secret_field_is_masked_at_every_width() {
        use crate::dialog::{DialogKind, DialogRequest, FieldDialog};
        use crate::runtime::RuntimeUpdate;
        for style in [FrameStyle::default(), FrameStyle::Classic] {
            for (w, h) in [(12, 8), (20, 10), (40, 12), (80, 24), (200, 40)] {
                let mut app = State::live(style, Tones::None, Vec::new());
                app.draft.type_text("kept");
                update(
                    &mut app,
                    Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                        id: 1,
                        kind: DialogKind::Field(Box::new(FieldDialog {
                            title: "Sign in".into(),
                            prompt: "API key".into(),
                            secret: true,
                            initial: String::new(),
                            error: None,
                            ..Default::default()
                        })),
                    }))),
                );
                let _ = draw(&mut app, w, h);
                if let Some(token) = app.approval_drawn() {
                    update(&mut app, Msg::ApprovalArmed(token));
                }
                update(&mut app, Msg::Paste("sk-fake-secret-value".into()));
                let (rows, _) = draw(&mut app, w, h);
                let screen = rows.join("\n");
                for part in ["sk-fake", "secret", "value"] {
                    assert!(!screen.contains(part), "{w}x{h}: {screen}");
                }
                // Where the field fits whole it holds the paste, masked.
                if app.dialog_ready() {
                    assert!(screen.contains("••••"), "{w}x{h}: {screen}");
                }
            }
        }
    }

    // Bake: a terminal too short for the whole dialog does not hand it the
    // keyboard; once it is tall enough, the next frame does.
    #[test]
    fn a_dialog_cut_short_is_not_handed_the_keyboard() {
        use crate::dialog::{DialogKind, DialogRequest, FieldDialog};
        use crate::runtime::RuntimeUpdate;
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                id: 1,
                kind: DialogKind::Field(Box::new(FieldDialog {
                    title: "Sign in".into(),
                    prompt: "API key".into(),
                    secret: true,
                    initial: String::new(),
                    error: Some("Try again".into()),
                    ..Default::default()
                })),
            }))),
        );
        let _ = draw(&mut app, 80, 5);
        assert_eq!(app.approval_drawn(), None);
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(rows.iter().any(|r| r.contains("Preparing")), "{rows:#?}");
        let token = app.approval_drawn().expect("a handoff");
        update(&mut app, Msg::ApprovalArmed(token));
        assert!(app.dialog_ready());
    }

    // Bake: after a dialog closes, the composer says it is preparing until
    // the handoff is armed, then shows its usual prompt and takes keys.
    #[test]
    fn the_composer_says_it_is_preparing_until_it_has_the_keyboard() {
        use crate::runtime::RuntimeUpdate;
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(&mut app, Msg::Runtime(RuntimeUpdate::Dialog(None)));
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(rows.iter().any(|r| r.contains("Preparing")), "{rows:#?}");
        key(&mut app, Key::Char('x'));
        assert_eq!(app.draft.text(), "");
        let token = app.approval_drawn().expect("a handoff");
        update(&mut app, Msg::ApprovalArmed(token));
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(!rows.iter().any(|r| r.contains("Preparing")), "{rows:#?}");
        key(&mut app, Key::Char('x'));
        assert_eq!(app.draft.text(), "x");
    }

    fn open_list(app: &mut State, list: crate::dialog::ListDialog) {
        use crate::dialog::{DialogKind, DialogRequest};
        use crate::runtime::RuntimeUpdate;
        update(
            app,
            Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                id: 1,
                kind: DialogKind::List(list),
            }))),
        );
    }

    fn arm(app: &mut State, w: u16, h: u16) {
        let _ = draw(app, w, h);
        if let Some(token) = app.approval_drawn() {
            update(app, Msg::ApprovalArmed(token));
        }
    }

    // Pi model-selector.test.ts "keeps the current model marked while
    // browsing", drawn as Bake's picker draws a row: the pointer,
    // the label's column, and the `Current` status, which stays on the
    // current model as the selection moves.
    #[test]
    fn a_list_dialog_marks_the_current_item_while_browsing() {
        use crate::dialog::{ListDialog, ListItem};
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        let item = |id: &str| ListItem {
            value: id.into(),
            label: id.into(),
            detail: Some("faux".into()),
            ..ListItem::default()
        };
        open_list(
            &mut app,
            ListDialog {
                title: "Model".into(),
                items: vec![item("current-model"), item("browsed-model")],
                current: Some(0),
                selected: None,
                filterable: true,
                saves_default: true,
                note: None,
                search: None,
            },
        );
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(rows.iter().any(|r| r.contains("Preparing")));
        let token = app.approval_drawn().expect("a handoff");
        update(&mut app, Msg::ApprovalArmed(token));
        let (rows, _) = draw(&mut app, 80, 24);
        let current = &rows[row_index(&rows, "current-model")];
        assert!(
            current.contains("▸ current-model  Current  faux"),
            "{rows:#?}"
        );
        assert!(rows.iter().any(|r| r.contains("^S save as default")));
        assert!(
            rows.iter()
                .any(|r| r.contains("╭─ Model ─") && r.ends_with("─ 1/2 ─╮  "))
        );
        assert!(rows.iter().any(|r| r.contains("> Type to filter")));
        key(&mut app, Key::Down);
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(rows[row_index(&rows, "current-model")].contains("  current-model  Current  faux"));
        assert!(rows[row_index(&rows, "browsed-model")].contains("▸ browsed-model           faux"));
        assert!(rows.iter().any(|r| r.contains("2/2")));
    }

    // Bake: on a narrow terminal `/share`'s note is cut to six rows, so
    // who can read the gist comes first and is shown whole.
    #[test]
    fn the_share_warning_survives_a_narrow_sheet() {
        let rows = super::sheet_text(crate::copy::SHARE_CONFIRM_NOTE, 40);
        assert_eq!(rows.len(), super::SHEET_TEXT_ROWS);
        assert!(rows[5].ends_with('…'), "the note is cut: {rows:#?}");
        assert!(
            rows.join(" ").starts_with(
                "Anyone with the gist's link can read it: a secret gist is unlisted, not private."
            ),
            "{rows:#?}"
        );
    }

    // Bake: a list's note and a field's prompt wrap to the sheet's width,
    // their lines kept, so a notice such as what `/share` uploads is read
    // whole; past six rows the last ends in `…`.
    #[test]
    fn notes_and_prompts_wrap_whole_within_the_sheet() {
        use crate::dialog::{DialogKind, DialogRequest, FieldDialog, ListDialog, ListItem};
        use crate::runtime::RuntimeUpdate;
        let note = "The gist holds this session as a web page, and anyone with its link can read every word of it until it is deleted.\nSecond line.";
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_list(
            &mut app,
            ListDialog {
                title: "Share?".into(),
                items: vec![ListItem {
                    value: "no".into(),
                    label: "No".into(),
                    ..ListItem::default()
                }],
                current: None,
                selected: None,
                filterable: false,
                saves_default: false,
                note: Some(note.into()),
                search: None,
            },
        );
        arm(&mut app, 50, 24);
        let (rows, _) = draw(&mut app, 50, 24);
        let screen = rows.join("\n");
        for word in [
            "web page,",
            "read every",
            "word of it",
            "deleted.",
            "Second line.",
        ] {
            assert!(screen.contains(word), "{word}: {screen}");
        }
        assert!(app.dialog_ready());
        let long = vec!["word"; 200].join(" ");
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                id: 2,
                kind: DialogKind::Field(Box::new(FieldDialog {
                    title: "Report".into(),
                    prompt: long.clone(),
                    secret: false,
                    initial: String::new(),
                    error: None,
                    ..Default::default()
                })),
            }))),
        );
        assert_eq!(super::sheet_text(&long, 50).len(), super::SHEET_TEXT_ROWS);
        assert!(super::sheet_text(&long, 50)[5].ends_with('…'));
        arm(&mut app, 50, 24);
        let (rows, _) = draw(&mut app, 50, 24);
        let prompt_rows = rows.iter().filter(|row| row.contains("word word")).count();
        assert_eq!(prompt_rows, super::SHEET_TEXT_ROWS, "{rows:#?}");
        assert!(app.dialog_ready());
    }

    /// A session search for render tests: `bad` is an invalid pattern,
    /// and otherwise a row is listed when its label holds the query.
    struct LabelSearch(Vec<(&'static str, bool)>);

    impl crate::dialog::SessionFilter for LabelSearch {
        fn search(
            &self,
            query: &str,
            _: crate::dialog::SearchOrder,
            named_only: bool,
        ) -> crate::dialog::SearchResult {
            if query == "bad" {
                return crate::dialog::SearchResult {
                    rows: Vec::new(),
                    error: Some(crate::dialog::SearchError::InvalidRegex(
                        "look-around, including look-ahead and look-behind, is not supported"
                            .into(),
                    )),
                };
            }
            crate::dialog::SearchResult {
                rows: (0..self.0.len())
                    .filter(|&i| (!named_only || self.0[i].1) && self.0[i].0.contains(query))
                    .collect(),
                error: None,
            }
        }
    }

    // Pi session-selector.ts's header and hints, drawn in the shared sheet:
    // the order and named state with their keys, the search syntax in the
    // empty search row, the current mark apart from the selection, and an
    // invalid pattern's reason, all legible in a 42-column terminal.
    #[test]
    fn the_session_sheet_shows_its_search_state_at_42_columns() {
        use crate::dialog::{ListDialog, ListItem, SessionSearch};
        let labels = vec![("Release prep", true), ("Fix flaky test", false)];
        for width in [42u16, 80] {
            let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
            open_list(
                &mut app,
                ListDialog {
                    title: "Resume session · 2 saved here".into(),
                    items: labels
                        .iter()
                        .map(|(label, _)| ListItem {
                            value: (*label).into(),
                            label: (*label).into(),
                            detail: Some("2h ago · 01a13e27".into()),
                            ..ListItem::default()
                        })
                        .collect(),
                    current: Some(0),
                    selected: None,
                    filterable: true,
                    saves_default: false,
                    note: None,
                    search: Some(SessionSearch::new(LabelSearch(labels.clone()))),
                },
            );
            arm(&mut app, width, 24);
            let (rows, _) = draw(&mut app, width, 24);
            assert!(
                rows.iter()
                    .any(|r| r.contains("^S sort: Recent · ^N named: off")),
                "{rows:#?}"
            );
            assert!(
                rows.iter()
                    .any(|r| r.contains("> Search · re:<regex> · \"phrase\"")),
                "{rows:#?}"
            );
            assert!(
                rows.iter().any(|r| r.contains("▸ Release prep")),
                "{rows:#?}"
            );
            key(&mut app, Key::Down);
            let (rows, _) = draw(&mut app, width, 24);
            assert!(rows[row_index(&rows, "Release prep")].contains("Current"));
            assert!(
                rows.iter().any(|r| r.contains("▸ Fix flaky test")),
                "{rows:#?}"
            );
            update(
                &mut app,
                Msg::Key(KeyInput {
                    key: Key::Char('s'),
                    mods: Mods::CTRL,
                }),
            );
            update(
                &mut app,
                Msg::Key(KeyInput {
                    key: Key::Char('n'),
                    mods: Mods::CTRL,
                }),
            );
            let (rows, _) = draw(&mut app, width, 24);
            assert!(
                rows.iter()
                    .any(|r| r.contains("^S sort: Relevance · ^N named: on")),
                "{rows:#?}"
            );
            assert!(
                !rows.iter().any(|r| r.contains("Fix flaky test")),
                "{rows:#?}"
            );
            for c in "bad".chars() {
                key(&mut app, Key::Char(c));
            }
            let (rows, _) = draw(&mut app, width, 24);
            assert!(
                rows.iter()
                    .any(|r| r.contains("Invalid regex: look-around")),
                "{rows:#?}"
            );
            assert!(
                rows.iter().any(|r| r.contains("No matching sessions")),
                "{rows:#?}"
            );
            assert!(rows.iter().all(|r| r.chars().count() == usize::from(width)));
        }
    }

    /// Thirty models of two providers, readable names sharing prefixes.
    fn models() -> crate::dialog::ListDialog {
        use crate::dialog::{ListDialog, ListItem};
        let items = (1..=30)
            .map(|n| {
                let provider = if n <= 15 { "alpha" } else { "beta" };
                let id = format!("claude-sonnet-4-5-2025{n:04}");
                ListItem {
                    value: format!("{provider}/{id}"),
                    label: format!("Claude Sonnet 4.5 ({n})"),
                    detail: Some(format!("{provider}/{id}")),
                    group: Some(provider.into()),
                    section: None,
                    facts: vec!["200k".into(), "think".into()],
                    about: Some(format!("{provider}/{id}")),
                }
            })
            .collect();
        ListDialog {
            title: "Model · 30 models from alpha, beta".into(),
            items,
            current: Some(20),
            selected: None,
            filterable: true,
            saves_default: true,
            note: None,
            search: None,
        }
    }

    // TS sheet.tsx `pageStart` and picker.tsx: a list longer than its rows
    // scrolls only to keep the selection in view, each edge says how many
    // rows it hides, groups keep their headings, and the selected row and
    // its full route stay on screen at every size that hands it the keys.
    #[test]
    fn a_long_list_follows_its_selection_at_every_size() {
        for inline in [false, true] {
            for (w, h) in [
                (80, 24),
                (42, 24),
                (42, 14),
                (120, 40),
                (24, 12),
                (22, 14),
                (16, 10),
            ] {
                let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
                open_list(&mut app, models());
                arm(&mut app, w, h);
                let mut seen = Vec::new();
                for step in 0..32 {
                    let (rows, _) = if inline {
                        draw_inline(&mut app, w, h)
                    } else {
                        draw(&mut app, w, h)
                    };
                    let screen = rows.join("\n");
                    if app.dialog_ready() {
                        let selected = app.dialog.as_ref().expect("dialog").selected;
                        let n = selected + 1;
                        // The selected row is drawn, pointed at.
                        assert!(
                            rows.iter().any(|r| r.contains('▸')),
                            "{w}x{h} step {step}: {screen}"
                        );
                        if w >= 42 {
                            let route = format!("claude-sonnet-4-5-2025{n:04}");
                            assert!(
                                screen.contains(&route),
                                "{w}x{h} step {step} {route}: {screen}"
                            );
                            assert!(
                                screen.contains(&format!("{}/30", selected + 1)),
                                "{w}x{h}: {screen}"
                            );
                        }
                        for row in &rows {
                            assert!(row.width() <= usize::from(w), "{w}x{h}: {row}");
                        }
                        // However narrow, the armed sheet says how to cancel.
                        assert!(
                            rows.iter().any(|r| r.contains(['│', '╰'])
                                && r.contains("Esc")
                                && !r.contains('❯')),
                            "{w}x{h}: {screen}"
                        );
                        seen.push(selected);
                    }
                    key(&mut app, Key::Down);
                }
                if w >= 24 {
                    assert!(!seen.is_empty(), "{w}x{h} never ready");
                }
            }
        }
    }

    // TS picker.tsx: the edges count hidden rows; a filter keeps the
    // sheet's height and matches a model's exact route.
    #[test]
    fn a_filtered_list_keeps_its_height_and_matches_routes() {
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_list(&mut app, models());
        arm(&mut app, 80, 30);
        let (rows, _) = draw(&mut app, 80, 30);
        let height = rows.iter().filter(|r| r.contains('│')).count();
        assert!(rows.iter().any(|r| r.contains("more")), "{rows:#?}");
        for c in "beta/claude-sonnet-4-5-20250021".chars() {
            key(&mut app, Key::Char(c));
        }
        let (rows, _) = draw(&mut app, 80, 30);
        assert_eq!(rows.iter().filter(|r| r.contains('│')).count(), height);
        assert!(
            rows.iter().any(|r| r.contains("▸ Claude Sonnet 4.5 (21)")),
            "{rows:#?}"
        );
        assert!(rows.iter().any(|r| r.contains("1/1")));
        for c in "zz".chars() {
            key(&mut app, Key::Char(c));
        }
        let (rows, _) = draw(&mut app, 80, 30);
        assert!(
            rows.iter().any(|r| r.contains("No matching choices")),
            "{rows:#?}"
        );
    }

    // Bake: a sheet too narrow to show its selection is never handed the
    // keyboard, so Enter cannot choose what was not seen; Esc still cancels.
    #[test]
    fn an_unusably_narrow_sheet_is_not_handed_the_keyboard() {
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_list(&mut app, models());
        arm(&mut app, 8, 30);
        assert!(!app.dialog_ready());
        assert!(key(&mut app, Key::Enter).is_empty());
        let effects = key(&mut app, Key::Esc);
        assert!(matches!(
            &effects[..],
            [Effect::Dialog {
                answer: crate::dialog::DialogAnswer::Cancel,
                ..
            }]
        ));
    }

    // TS sheet.tsx `sheetRows`: an information sheet wraps a long value
    // under its own column, so a long session path and a Unicode name are
    // shown whole, scrolling where they do not fit.
    #[test]
    fn an_info_sheet_wraps_long_values_and_scrolls() {
        use crate::dialog::{DialogKind, DialogRequest, InfoDialog, InfoLine};
        use crate::runtime::RuntimeUpdate;
        let path = format!(
            "/tmp/{}/2026-10-15T06-02-13-759Z_01a13e27-6d7f-7128-952d-5840b7da8c4b.jsonl",
            "很长的目录".repeat(4)
        );
        let mut lines = vec![
            InfoLine::Field {
                label: "Name".into(),
                value: "日本語のセッション 🚀".into(),
            },
            InfoLine::Field {
                label: "File".into(),
                value: path.clone(),
            },
        ];
        for n in 0..20 {
            lines.push(InfoLine::Field {
                label: format!("Row {n}"),
                value: n.to_string(),
            });
        }
        for (w, h) in [(80, 24), (42, 16), (30, 12)] {
            let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
            update(
                &mut app,
                Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                    id: 4,
                    kind: DialogKind::Info(InfoDialog {
                        title: "Session info".into(),
                        lines: lines.clone(),
                    }),
                }))),
            );
            arm(&mut app, w, h);
            assert!(app.dialog_ready(), "{w}x{h}");
            // Each body row by its place in the whole sheet, as it scrolls.
            let mut seen = std::collections::BTreeMap::new();
            for _ in 0..40 {
                let (rows, _) = draw(&mut app, w, h);
                for row in &rows {
                    assert!(row.width() <= usize::from(w), "{w}x{h}: {row}");
                }
                let inside: Vec<String> = rows
                    .iter()
                    .filter(|row| row.matches('│').count() == 2)
                    .map(|row| row.split('│').nth(1).unwrap_or("").trim().to_owned())
                    .collect();
                let top = app.dialog.as_ref().expect("dialog").top;
                // Inside the frame there is only the body, under the title's
                // row where the edge has no room for it.
                for (i, row) in inside
                    .iter()
                    .filter(|row| *row != "Session info")
                    .enumerate()
                {
                    seen.insert(top + i, row.clone());
                }
                key(&mut app, Key::Down);
            }
            let text: String = seen.values().cloned().collect();
            let joined: String = text.split_whitespace().collect();
            let wanted: String = path.split_whitespace().collect();
            assert!(
                joined.contains(&wanted),
                "{w}x{h}: the whole path was never shown"
            );
            assert!(joined.contains("日本語のセッション🚀"), "{w}x{h}");
            assert!(joined.contains("Row19"), "{w}x{h}");
            // Enter closes it, as Esc does.
            let effects = key(&mut app, Key::Enter);
            assert!(matches!(
                &effects[..],
                [Effect::Dialog {
                    answer: crate::dialog::DialogAnswer::Cancel,
                    ..
                }]
            ));
        }
    }

    /// `app` with the view's sample tasks reported, as the preview's
    /// fixture or a live runtime reports them: three agents, one at work,
    /// one failed, one done, and two shells, one running.
    fn tasked(mut app: State) -> State {
        use crate::runtime::RuntimeUpdate;
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Agents(crate::tasks::samples::mixed())),
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Jobs(crate::tasks::samples::shells())),
        );
        app
    }

    fn ctrl_g(app: &mut State) {
        update(app, Msg::Key(KeyInput::new(Key::Char('g'), Mods::CTRL)));
    }

    #[test]
    fn first_screen_names_the_preview_and_its_sample_tasks() {
        for (w, h) in [(80, 24), (120, 36)] {
            let last = usize::from(h) - 1;
            // With no tasks reported, no row stands under the box: the
            // status line is right under it.
            let (rows, _) = draw(&mut State::default(), w, h);
            assert!(rows[last - 1].starts_with('╰'), "{rows:#?}");
            assert_eq!(rows[last].trim_end(), "  ◆ no model", "{rows:#?}");
            let (rows, cursor) = draw(&mut tasked(State::default()), w, h);
            // The transcript follows the sample session's newest line.
            assert!(
                rows.iter()
                    .any(|r| r.contains("rejects it before splitting."))
            );
            let prompt = row_index(&rows, "│ ❯ Type a draft");
            assert_eq!(cursor, Position::new(TEXT_X, prompt as u16));
            // Idle, with nothing to say, no bar stands over the box: the
            // gap row under the transcript is right above it.
            assert_eq!(rows[prompt - 2].trim(), "", "{rows:#?}");
            assert!(
                rows[last - 3].starts_with("  Sample tasks  2 running · 1 failed"),
                "{rows:#?}"
            );
            // Two run, so each takes a row under the counts.
            assert!(rows[last - 2].starts_with("  ● bash-2 "), "{rows:#?}");
            assert!(rows[last - 1].starts_with("  ● Explore auth "), "{rows:#?}");
            assert_eq!(rows[last].trim_end(), "  ◆ no model", "{rows:#?}");
        }
    }

    #[test]
    fn the_composer_is_a_closed_box_aligned_with_the_rows_around_it() {
        let mut app = tasked(State::default());
        app.draft.type_text("hello");
        let (rows, _) = draw(&mut app, 40, 12);
        let prompt = row_index(&rows, "❯ hello");
        assert_eq!(rows[prompt - 1], format!("╭{}╮", "─".repeat(38)));
        assert_eq!(rows[prompt], format!("│ ❯ hello{}│", " ".repeat(30)));
        assert_eq!(rows[prompt + 1], format!("╰{}╯", "─".repeat(38)));
        // The tasks row and the status line under it align with the box's
        // contents.
        assert_eq!(rows[prompt + 3], "  ● bash-2        bun run dev   1m 12s  ");
        assert!(rows[prompt + 4].starts_with("  ● Explore auth  faux/faux-2 "));
        assert_eq!(rows[prompt + 5], format!("  ◆ no model{}", " ".repeat(28)));
        // Narrow, the standing row switches from words to marks rather than
        // dropping the label or counts.
        assert_eq!(
            rows[prompt + 2].trim_end(),
            "  Sample tasks  ● 2  ✗ 1  ✓ 2",
            "{rows:#?}"
        );
        // Right-hand text ends where the box's contents do.
        let (rows, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&rows, "❯ hello");
        assert!(rows[prompt + 2].ends_with("Ctrl+G  "));
    }

    #[test]
    fn classic_frames_draw_ascii_edges_and_prompt() {
        let mut app = State::default();
        app.draft.type_text("hi");
        app.frame = FrameStyle::Classic;
        let (rows, _) = draw(&mut app, 20, 12);
        let prompt = row_index(&rows, "| > hi");
        assert_eq!(rows[prompt - 1], format!("+{}+", "-".repeat(18)));
        assert!(rows[prompt].ends_with(" |"));
        assert_eq!(rows[prompt + 1], format!("+{}+", "-".repeat(18)));
    }

    #[test]
    fn refused_submission_shows_the_notice_above_the_bar() {
        let mut app = State::default();
        app.draft.type_text("/keep me");
        key(&mut app, Key::Enter);
        let (rows, cursor) = draw(&mut app, 80, 24);
        let notice = row_index(&rows, "Commands are not available");
        let prompt = row_index(&rows, "❯ /keep me");
        // With nothing on the bar, the notice sits right over the box.
        assert_eq!(notice + 2, prompt);
        assert_eq!(cursor, Position::new(TEXT_X + 8, prompt as u16));
        // Over an opened task view, the breadcrumb bar comes between them.
        let mut app = tasked(State::default());
        app.draft.type_text("/keep me");
        ctrl_g(&mut app);
        key(&mut app, Key::Enter);
        app.notice = Some(Notice::NoCommands);
        let (rows, _) = draw(&mut app, 80, 24);
        let notice = row_index(&rows, "Commands are not available");
        let bar = row_index(&rows, "Sample tasks / Explore auth");
        assert_eq!((notice + 1, bar + 2), (bar, row_index(&rows, "❯ /keep me")));
    }

    #[test]
    fn long_narrow_draft_keeps_the_caret_on_its_last_visible_row() {
        let mut app = State::default();
        app.draft.paste(&"界e\u{301}".repeat(60));
        app.draft.newline();
        app.draft.type_text("end");
        let (rows, cursor) = draw(&mut app, 40, 12);
        let base_rule = rows.iter().rposition(|r| r.starts_with('╰')).unwrap();
        assert_eq!(usize::from(cursor.y), base_rule - 1);
        assert!(rows[base_rule - 1].contains("end"));
        assert_eq!(cursor.x, TEXT_X + 3);
        // The top edge counts the rows above the window.
        assert!(rows[row_index(&rows, "above")].starts_with('╭'));
    }

    #[test]
    fn the_window_holds_still_while_the_caret_moves_inside_it() {
        let mut app = lines(10);
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(rows.iter().any(|r| r.contains("line5")));
        assert!(!rows.iter().any(|r| r.contains("line4")));
        assert!(rows[row_index(&rows, "line5")].contains("│ ^ line5"));
        assert!(rows.iter().any(|r| r.contains("+5 above")));
        // Up to line8, then line5: the text stays put and the caret moves.
        for _ in 0..2 {
            key(&mut app, Key::Home);
            key(&mut app, Key::Left);
        }
        let (rows, cursor) = draw(&mut app, 80, 24);
        assert!(!rows.iter().any(|r| r.contains("line4")));
        assert_eq!(usize::from(cursor.y), row_index(&rows, "line7"));
        for _ in 0..3 {
            key(&mut app, Key::Home);
            key(&mut app, Key::Left);
        }
        let (rows, cursor) = draw(&mut app, 80, 24);
        assert_eq!(usize::from(cursor.y), row_index(&rows, "line4"));
        assert!(rows.iter().any(|r| r.contains("+1 below")));
        assert!(rows[row_index(&rows, "line8")].contains("v line8"));
    }

    #[test]
    fn the_caret_never_changes_the_composer_height() {
        // Exactly one full row of text at 40 columns: 34 cells.
        let mut app = State::default();
        app.draft.type_text(&"x".repeat(34));
        let (at_end, end_cursor) = draw(&mut app, 40, 12);
        key(&mut app, Key::Home);
        let (at_start, start_cursor) = draw(&mut app, 40, 12);
        assert_eq!(at_end, at_start);
        assert_eq!(end_cursor.y, start_cursor.y);
        // The caret after a full row sits on the padding cell, inside the box.
        assert_eq!(end_cursor.x, 38);
    }

    #[test]
    fn resizing_rewraps_the_draft_and_keeps_the_caret_in_the_box() {
        let mut app = State::default();
        app.draft.paste(&"word ".repeat(80));
        for (w, h) in [(80, 24), (30, 10), (12, 8), (11, 8), (120, 40), (40, 12)] {
            let (rows, cursor) = draw(&mut app, w, h);
            assert!(cursor.x < w && cursor.y < h, "{w}x{h}");
            assert!(rows.iter().all(|r| r.width() <= usize::from(w)), "{w}x{h}");
            let caret_row = &rows[usize::from(cursor.y)];
            assert!(caret_row.contains("word"), "{w}x{h}: {rows:#?}");
            if w >= composer::BOX_MIN_WIDTH && h >= 8 {
                assert!(
                    caret_row.starts_with('│') && caret_row.ends_with('│'),
                    "{w}x{h}"
                );
            }
        }
    }

    #[test]
    fn tall_terminals_show_more_draft_rows() {
        let mut app = lines(20);
        for (height, shown) in [(24, 5), (40, 8), (60, 12)] {
            let (rows, _) = draw(&mut app, 80, height);
            // The composer is the last box; the transcript's cards are
            // boxed too.
            let top = rows.iter().rposition(|r| r.starts_with('╭')).unwrap();
            let count = rows[top..]
                .iter()
                .filter(|r| r.starts_with('│') && r.contains("line"))
                .count();
            assert_eq!(count, shown, "{height} rows");
        }
    }

    #[test]
    fn inspector_says_read_only_and_hides_the_caret_from_the_draft() {
        let mut app = tasked(State::default());
        app.draft.type_text("draft");
        ctrl_g(&mut app);
        key(&mut app, Key::Down);
        key(&mut app, Key::Enter);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(&mut app, f)).unwrap();
        assert!(!terminal.backend().cursor_visible());
        let (rows, _) = draw(&mut app, 80, 24);
        // The bar is a breadcrumb back to the list.
        assert!(
            rows.iter()
                .any(|r| r.starts_with("  Sample tasks / Run the tests  Esc back")),
            "{rows:#?}"
        );
        // The tray is a ledger under the agent's mark and name and a rule.
        let name = row_index(&rows, "  ✗ Run the tests");
        assert!(rows[name + 1].starts_with("  ---"), "{rows:#?}");
        let ledger: Vec<&str> = rows[name + 2..name + 6]
            .iter()
            .map(|r| r.trim_end())
            .collect();
        assert_eq!(
            ledger,
            [
                "  Id      tester",
                "  Model   faux/faux-2",
                "  State   failed · saved",
                "  Last    The request failed.",
            ]
        );
        assert!(rows.iter().any(|r| r.contains("❯ draft")));
        assert!(
            rows.iter()
                .any(|r| r.starts_with('╰') && r.contains("draft kept · Esc returns"))
        );
    }

    fn sampling(word: &'static str) -> State {
        let mut app = State::default();
        app.activity = Some(Activity {
            kind: ActivityKind::Turn,
            word,
            started: Duration::from_secs(1),
            runtime: false,
        });
        app
    }

    /// The activity word's cell styles at `now`.
    fn header_styles(app: &mut State, tones: Tones, now: Duration) -> Vec<Style> {
        app.tones = tones;
        app.now = now;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(app, f)).unwrap();
        let (rows, _) = draw(app, 80, 24);
        let y = row_index(&rows, "Kneading…") as u16;
        let buffer = terminal.backend().buffer();
        (3..12).map(|x| buffer[(x, y)].style()).collect()
    }

    #[test]
    fn sample_activity_is_text_with_its_phase_and_time() {
        let mut app = sampling("Kneading");
        app.now = Duration::from_millis(6_500);
        let (rows, _) = draw(&mut app, 80, 24);
        let header = row_index(&rows, "Kneading…");
        // Bake: the activity is on the box's top edge, at its left; the gap
        // row is all there is between the edge and the transcript's newest
        // line.
        assert_eq!(
            rows[header],
            format!("╭─ Kneading…  writing · 5s {}╮", "─".repeat(52))
        );
        assert_eq!(text(&rows[header - 1]), "");
        assert!(rows[header - 2].contains("rejects it before splitting."));
        assert_eq!(row_index(&rows, "❯") - 1, header);
        assert!(
            rows.iter()
                .any(|r| r.starts_with('╰') && r.contains(" Esc interrupts "))
        );
        // No glyph stands for the activity: the words carry it.
        let braille = |c: char| ('\u{2800}'..='\u{28FF}').contains(&c);
        assert!(!rows.iter().any(|r| r.chars().any(braille)));
        // Narrow, the phase gives way, then the time; the word stays.
        for (width, shown) in [
            (30, "╭─ Kneading…  writing · 5s ──╮"),
            (20, "╭─ Kneading…  5s ──╮"),
            (18, "╭─ Kneading… ────╮"),
            (14, "╭─ Kneading… ╮"),
            (13, "╭─ Kneadin… ╮"),
            (11, "─ Kneadi… ─"),
        ] {
            let (rows, _) = draw(&mut app, width, 12);
            assert_eq!(rows[row_index(&rows, "Knead")], shown);
        }
    }

    #[test]
    fn the_shimmer_moves_across_the_word_unless_color_is_off() {
        let mut app = sampling("Kneading");
        let early = header_styles(
            &mut app,
            Tones::TrueColor,
            Duration::from_secs(1) + activity::BEAT * 3,
        );
        let later = header_styles(
            &mut app,
            Tones::TrueColor,
            Duration::from_secs(1) + activity::BEAT * 7,
        );
        assert_ne!(early, later);
        let brightest = |styles: &[Style]| {
            styles
                .iter()
                .position(|s| s.fg == Tones::TrueColor.style(Hue::Running, 1.0).fg)
        };
        assert!(brightest(&early) < brightest(&later));
        let still = header_styles(
            &mut app,
            Tones::None,
            Duration::from_secs(1) + activity::BEAT * 3,
        );
        let still_later = header_styles(
            &mut app,
            Tones::None,
            Duration::from_secs(1) + activity::BEAT * 7,
        );
        assert_eq!(still, still_later);
    }

    // Bake: the tasks open as one list under the standing row, agents then
    // shells, each group under its dim counted label, one pointer over both,
    // and the key hints at the bottom of the tray rather than above the box.
    #[test]
    fn the_tasks_list_merges_agents_and_shells_under_the_standing_row() {
        let mut app = tasked(State::live(FrameStyle::Round, Tones::None, Vec::new()));
        ctrl_g(&mut app);
        key(&mut app, Key::Down);
        let (rows, _) = draw(&mut app, 80, 24);
        let edge = rows.iter().rposition(|r| r.starts_with('╰')).unwrap();
        // The status line stays the screen's last row under the open tray.
        assert_eq!(rows[23].trim_end(), "  ◆ no model");
        let tray: Vec<&str> = rows[edge + 1..23].iter().map(|r| r.trim_end()).collect();
        assert_eq!(
            tray,
            [
                "  Tasks  2 running · 1 failed · 2 done",
                "  Agents 3",
                "  ● Explore auth     faux/faux-2                                       running",
                "▸ ✗ Run the tests    The request failed.                                failed",
                "  ✓ Review the diff  The change reads well.                               done",
                "  Shells 2 · they stop when Bake exits",
                "  ● bash-2           bun run dev                               running  1m 12s",
                "  ✓ bash-1           cargo build                                exit 0     41s",
                "",
                "  ↑↓ select · Enter open · x stop · Esc close",
            ],
            "{rows:#?}"
        );
        // No redundant bar above the composer while the list tray is open.
        let top = rows.iter().rposition(|r| r.starts_with('╭')).unwrap();
        assert_eq!(rows[top - 1].trim(), "", "{rows:#?}");
        for row in &rows {
            assert_eq!(row.chars().count(), 80, "{row}");
        }
        // Wide (100) and narrow (60) exact tray output with sample tasks.
        for (width, expected) in [
            (
                100u16,
                vec![
                    "  Sample tasks  2 running · 1 failed · 2 done",
                    "  Agents 3 · samples, nothing runs",
                    "▸ ● Explore auth     faux/faux-2                                                           running",
                    "  ✗ Run the tests    The request failed.                                                    failed",
                    "  ✓ Review the diff  The change reads well.                                                   done",
                    "  Shells 2",
                    "  ● bash-2           bun run dev                                                   running  1m 12s",
                    "  ✓ bash-1           cargo build                                                    exit 0     41s",
                    "",
                    "  ↑↓ select · Enter open · x stop · Esc close",
                ],
            ),
            (
                60u16,
                vec![
                    "  Sample tasks  2 running · 1 failed · 2 done",
                    "  Agents 3 · samples, nothing runs",
                    "▸ ● Explore auth     faux/faux-2                   running",
                    "  ✗ Run the tests    The request failed.            failed",
                    "  ✓ Review the diff  The change reads well.           done",
                    "  Shells 2",
                    "  ● bash-2           bun run dev           running  1m 12s",
                    "  ✓ bash-1           cargo build            exit 0     41s",
                    "",
                    "  ↑↓ select · Enter open · x stop · Esc close",
                ],
            ),
        ] {
            let mut sample = tasked(State::default());
            ctrl_g(&mut sample);
            let (rows, _) = draw(&mut sample, width, 24);
            let edge = rows.iter().rposition(|r| r.starts_with('╰')).unwrap();
            let got: Vec<&str> = rows[edge + 1..23].iter().map(|r| r.trim_end()).collect();
            assert_eq!(got, expected, "width {width}: {rows:#?}");
        }
    }

    // A tray too short for the whole list says how many tasks it leaves out
    // at the standing row's right end, where the key sits while it is
    // closed; the row gives way to the count as it does to the key. The
    // count is of tasks, not of the group labels and detail rows.
    #[test]
    fn a_short_tray_counts_the_tasks_it_leaves_out() {
        let mut app = tasked(State::live(FrameStyle::Round, Tones::None, Vec::new()));
        ctrl_g(&mut app);
        let mut seen = Vec::new();
        for (width, height) in [(80, 12), (40, 12)] {
            let (rows, _) = draw(&mut app, width, height);
            let edge = rows.iter().rposition(|r| r.starts_with('╰')).unwrap();
            seen.push(rows[edge + 1].trim_end().to_owned());
        }
        assert!(
            seen[0].starts_with("  Tasks  2 running · 1 failed · 2 done"),
            "{seen:?}"
        );
        // Twelve rows leave the tray four rows (label, two tasks, footer),
        // leaving three tasks below.
        assert!(seen[0].ends_with("  +3 below"), "{seen:?}");
        assert_eq!(seen[1], "  Tasks  ● 2  ✗ 1  ✓ 2        +3 below");
    }

    // The list reads at every width from 40 to 160 columns: rows never run
    // past the screen, the pointer and every task's mark and name stay,
    // and the classic frame's ASCII stands in for the round marks.
    #[test]
    fn the_tasks_list_reads_at_every_width() {
        for classic in [false, true] {
            for width in [40, 48, 60, 80, 120, 160] {
                let mut app = tasked(State::live(FrameStyle::Round, Tones::None, Vec::new()));
                if classic {
                    app.frame = FrameStyle::Classic;
                }
                ctrl_g(&mut app);
                let (rows, _) = draw(&mut app, width, 30);
                let size = format!("{width} classic={classic}");
                for row in &rows {
                    assert!(row.width() <= usize::from(width), "{size}: {row}");
                }
                let pointer = if classic { "> " } else { "▸ " };
                assert!(
                    rows.iter().any(|r| r.contains(pointer)),
                    "{size}: {rows:#?}"
                );
                for name in ["Explore", "Run the", "Review", "bash-2", "bash-1"] {
                    assert!(
                        rows.iter().any(|r| r.contains(name)),
                        "{size}: {name}: {rows:#?}"
                    );
                }
                if classic {
                    assert!(!rows.iter().any(|r| r.contains('✓') || r.contains('▸')));
                }
            }
        }
    }

    /// The row holding the prompt and the box's bottom edge.
    fn composer_rows(app: &mut State, width: u16) -> (String, String) {
        let (rows, _) = draw(app, width, 24);
        let bottom = rows.iter().rposition(|r| r.starts_with('╰')).unwrap();
        let prompt = row_index(&rows, "❯");
        (rows[prompt].clone(), rows[bottom].clone())
    }

    fn ctrl_t(app: &mut State) {
        update(app, Msg::Key(KeyInput::new(Key::Char('t'), Mods::CTRL)));
    }

    #[test]
    fn each_mode_names_what_enter_does_and_its_key() {
        let mut app = tasked(State::default());
        let (prompt, bottom) = composer_rows(&mut app, 80);
        assert!(prompt.starts_with("│ ❯ Type a draft · Alt+Enter newline · Ctrl+- undo"));
        assert_eq!(bottom, format!("╰{}╯", "─".repeat(78)));
        key(&mut app, Key::Char('x'));
        assert!(composer_rows(&mut app, 80).1.ends_with("─ Enter sends ─╯"));
        // Narrow, the hint and the placeholder's later parts give way.
        assert!(!composer_rows(&mut app, 59).1.contains("Enter"));
        key(&mut app, Key::Backspace);
        assert!(
            composer_rows(&mut app, 59)
                .0
                .starts_with("│ ❯ Type a draft    ")
        );

        ctrl_t(&mut app);
        let (prompt, bottom) = composer_rows(&mut app, 80);
        assert!(prompt.starts_with("│ ❯ Enter steers the next step · Alt+↑ sends now"));
        assert!(bottom.ends_with("─ Esc interrupts ─╯"));

        ctrl_t(&mut app);
        let (prompt, bottom) = composer_rows(&mut app, 80);
        assert!(prompt.starts_with("│ ❯ Compacting history… Esc cancels"));
        assert_eq!(bottom, format!("╰{}╯", "─".repeat(78)));

        ctrl_t(&mut app);
        update(
            &mut app,
            Msg::Key(KeyInput::new(Key::Char('g'), Mods::CTRL)),
        );
        key(&mut app, Key::Enter);
        let (prompt, bottom) = composer_rows(&mut app, 80);
        assert!(prompt.starts_with("│ ❯ Read-only · Esc returns to the tasks"));
        assert!(bottom.ends_with("─ draft kept · Esc returns ─╯"));
    }

    #[test]
    fn a_mode_change_never_rewraps_the_draft_or_moves_the_caret() {
        let mut app = State::default();
        app.draft.paste(&"steady words ".repeat(30));
        // The composer is the last box; the transcript's cards are boxed too.
        let interior = |rows: &[String]| -> Vec<String> {
            let top = rows.iter().rposition(|r| r.starts_with('╭')).unwrap();
            let bottom = rows.iter().rposition(|r| r.starts_with('╰')).unwrap();
            rows[top + 1..bottom].to_vec()
        };
        let (rows, cursor) = draw(&mut app, 80, 24);
        let expected = (interior(&rows), cursor);
        for _ in 0..3 {
            ctrl_t(&mut app);
            let (rows, cursor) = draw(&mut app, 80, 24);
            assert_eq!((interior(&rows), cursor), expected, "{:?}", app.mode());
        }
    }

    // Bake: a live compaction names itself on the box's edge with the phase the
    // runtime reports, and `/compact` ends as `Compacted`.
    #[test]
    fn a_live_compaction_shows_its_phase_and_ends_as_compacted() {
        use crate::runtime::RuntimeUpdate;
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::TurnStarted { seed: "s".into() }),
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::CompactionStarted { interrupts: false }),
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Phase(
                "reading 182.3k tokens from the cache".into(),
            )),
        );
        app.now = Duration::from_secs(7);
        let (rows, _) = draw(&mut app, 80, 24);
        let y = row_index(&rows, "Compacting history…");
        assert!(
            rows[y]
                .starts_with("╭─ Compacting history…  reading 182.3k tokens from the cache · 7s"),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("❯ Compacting history… Esc cancels")),
            "{rows:#?}"
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::TurnEnded(Outcome::Completed)),
        );
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(
            rows.iter()
                .any(|row| row.starts_with("╭─ ✓ Compacted  7s ─")),
            "{rows:#?}"
        );
    }

    #[test]
    fn compaction_names_itself_in_its_own_hue() {
        let mut app = State::default();
        app.tones = Tones::TrueColor;
        ctrl_t(&mut app);
        ctrl_t(&mut app);
        app.now = Duration::from_secs(5);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(&mut app, f)).unwrap();
        let (rows, _) = draw(&mut app, 80, 24);
        let y = row_index(&rows, "Compacting history…");
        assert!(rows[y].starts_with("╭─ Compacting history…  summarizing · 5s ─"));
        let rest = Tones::TrueColor.style(Hue::Compacting, 0.0);
        // Far from the band, the first letter rests in the compacting blue.
        app.now = Duration::from_secs(5) + activity::BEAT * 20;
        terminal.draw(|f| render(&mut app, f)).unwrap();
        let cell = &terminal.backend().buffer()[(3, y as u16)];
        assert_eq!((cell.symbol(), cell.style().fg), ("C", rest.fg));
    }

    #[test]
    fn small_terminals_keep_the_input_row_without_panicking() {
        let mut app = State::default();
        app.draft
            .paste("emoji \u{1F468}\u{200D}\u{1F469} 你好 กำลัง\nsecond line");
        app.notice = Some(Notice::NoCommands);
        for width in 0..=12 {
            for height in 0..=8 {
                let (rows, cursor) = draw(&mut app, width, height);
                if width > 0 && height > 0 {
                    assert!(cursor.x < width && cursor.y < height, "{width}x{height}");
                    assert!(rows.iter().all(|r| r.width() <= usize::from(width)));
                }
            }
        }
        let (rows, cursor) = draw(&mut app, 40, 1);
        assert_eq!(cursor.y, 0);
        assert!(rows[0].contains("second"));
    }

    // Bake: at every size from nothing to 160 columns, with the activity
    // running or ended, reading or following, and the composer or any of
    // the tray's scopes holding the keyboard, a frame draws without
    // panicking, inline or not, keeps every row within the width, says what
    // runs or how it ended on any row there is, and, when the status line
    // has its row, puts it last.
    #[test]
    fn every_size_draws_the_activity_the_status_and_the_tray() {
        let scopes: [fn(&mut State); 4] = [
            |_| {},
            |app| ctrl_g(app),
            |app| {
                ctrl_g(app);
                key(app, Key::Enter);
            },
            |app| {
                ctrl_g(app);
                for _ in 0..3 {
                    key(app, Key::Down);
                }
                key(app, Key::Enter);
            },
        ];
        for (scope, open) in scopes.iter().enumerate() {
            for ended in [false, true] {
                for reading in [false, true] {
                    let mut app = tasked(statused(running(30, "Reading \u{1b}[2Jfile")));
                    if ended {
                        app.activity = None;
                        app.summary = Some(crate::state::TurnSummary {
                            outcome: Outcome::Interrupted,
                            elapsed: Duration::from_secs(3),
                            kind: ActivityKind::Turn,
                        });
                    }
                    open(&mut app);
                    for width in [0, 1, 2, 5, 12, 20, 21, 40, 59, 60, 80, 120, 160] {
                        for height in [0, 1, 2, 3, 4, 6, 8, 12, 24, 40] {
                            if reading {
                                app.transcript.scroll_up(5);
                            }
                            let (rows, _) = draw(&mut app, width, height);
                            let case = format!("scope {scope}, {width}x{height}");
                            assert!(
                                rows.iter().all(|r| r.width() <= usize::from(width)),
                                "{case}"
                            );
                            assert!(!rows.iter().any(|r| r.contains('\u{1b}')), "{case}");
                            if width >= 20 && height > 0 {
                                let word = if ended { "Interrupted" } else { "Thinking…" };
                                assert!(rows.iter().any(|r| r.contains(word)), "{case}: {rows:#?}");
                            }
                            let plan = layout::plan(height, needs(&app, width, height));
                            if plan.status > 0 && width >= 40 {
                                let status = &rows[rows.len() - usize::from(plan.status)];
                                assert!(status.contains("deepseek"), "{case}: {rows:#?}");
                            }
                            draw_inline(&mut app, width, height.max(1));
                        }
                    }
                }
            }
        }
    }

    // Bake: how the last turn ended stays on the box's top edge, dim behind
    // the transcript's own mark for an ending alike, until the next turn
    // replaces it.
    #[test]
    fn the_edge_holds_how_the_last_turn_ended() {
        let mut app = State::default();
        update(&mut app, Msg::Tick(Duration::from_secs(1)));
        ctrl_t(&mut app);
        update(&mut app, Msg::Tick(Duration::from_secs(4)));
        key(&mut app, Key::Esc);
        let (rows, _) = draw(&mut app, 80, 24);
        let header = row_index(&rows, "Interrupted");
        assert_eq!(
            rows[header],
            format!("╭─ ⊘ Interrupted  3s {}╮", "─".repeat(58))
        );
        assert_eq!(row_index(&rows, "❯") - 1, header);
        // The next turn replaces it; a completed one reads as such.
        ctrl_t(&mut app);
        update(&mut app, Msg::Tick(Duration::from_secs(9)));
        ctrl_t(&mut app);
        ctrl_t(&mut app);
        let (rows, _) = draw(&mut app, 80, 24);
        assert_eq!(
            on_edge(&rows[row_index(&rows, "Completed")]),
            "✓ Completed  5s"
        );
        assert!(!rows.iter().any(|r| r.contains("Interrupted")));
        // The mark keeps its colour, the words are dim, and under NO_COLOR
        // the mark is plain.
        for (tones, colour) in [
            (Tones::TrueColor, Some(Color::Rgb(0x22, 0xc5, 0x5e))),
            (Tones::None, Some(Color::Reset)),
        ] {
            app.tones = tones;
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|f| render(&mut app, f)).unwrap();
            let y = row_index(&rows, "Completed") as u16;
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(3, y)].style().fg, colour);
            assert!(!buffer[(3, y)].style().add_modifier.contains(Modifier::DIM));
            assert!(buffer[(5, y)].style().add_modifier.contains(Modifier::DIM));
        }
        // Narrow, the time gives way before the outcome.
        let (rows, _) = draw(&mut app, 18, 12);
        assert_eq!(rows[row_index(&rows, "Completed")], "╭─ ✓ Completed ──╮");
        // The classic frame draws the transcript's ASCII mark.
        app.frame = FrameStyle::Classic;
        let (rows, _) = draw(&mut app, 80, 24);
        assert_eq!(
            rows[row_index(&rows, "Completed")],
            format!("+- + Completed  5s {}+", "-".repeat(60))
        );
    }

    /// A live session of `count` short answers, with a runtime turn running
    /// since second 1 and reporting `phase`.
    fn running(count: usize, phase: &str) -> State {
        let rows = (1..=count)
            .map(|n| transcript::Row::Answer(format!("answer line {n}")))
            .collect();
        let mut app = State::live(FrameStyle::Round, Tones::None, rows);
        app.activity = Some(Activity {
            kind: ActivityKind::Turn,
            word: "Thinking",
            started: Duration::from_secs(1),
            runtime: true,
        });
        app.phase = Some(phase.into());
        app.now = Duration::from_secs(13);
        app
    }

    // Bake: the activity takes no row from the transcript: a turn starting,
    // reporting, and ending changes the box's top edge and nothing above it.
    #[test]
    fn the_activity_takes_no_row_from_the_transcript() {
        for count in [2, 40] {
            let mut app = running(count, "reading transcript.rs");
            let (rows, _) = draw(&mut app, 80, 24);
            let edge = row_index(&rows, "❯") - 1;
            assert_eq!(
                on_edge(&rows[edge]),
                "Thinking…  reading transcript.rs · 12s"
            );
            // The newest line of a full viewport is right above the gap row.
            if count == 40 {
                assert!(rows[edge - 2].contains("answer line 40"), "{rows:#?}");
            }
            let turn = app.activity.take();
            let (idle, _) = draw(&mut app, 80, 24);
            assert_eq!(idle[edge], format!("╭{}╮", "─".repeat(78)));
            assert_eq!(idle[..edge], rows[..edge]);
            for (outcome, kind, ending) in [
                (
                    Outcome::Completed,
                    ActivityKind::Turn,
                    "✓ Completed  1m 05s",
                ),
                (
                    Outcome::Interrupted,
                    ActivityKind::Turn,
                    "⊘ Interrupted  1m 05s",
                ),
                (Outcome::Failed, ActivityKind::Turn, "✗ Failed  1m 05s"),
                (
                    Outcome::Completed,
                    ActivityKind::Compaction,
                    "✓ Compacted  1m 05s",
                ),
            ] {
                app.summary = Some(crate::state::TurnSummary {
                    outcome,
                    elapsed: Duration::from_secs(65),
                    kind,
                });
                let (ended, _) = draw(&mut app, 80, 24);
                assert_eq!(on_edge(&ended[edge]), ending);
                assert_eq!(ended[..edge], rows[..edge]);
            }
            app.activity = turn;
        }
    }

    // Bake: the activity and the count of the draft's rows hidden above share
    // the top edge. Narrowing, the phase is cut and dropped, then the time
    // goes, then the count, and the word stays.
    #[test]
    fn the_activity_shares_the_edge_with_the_hidden_row_count() {
        let mut app = running(2, "running cargo test");
        app.draft.paste(&["x"; 7].join("\n"));
        let mut edges = |frame, widths: &[u16]| -> Vec<String> {
            app.frame = frame;
            widths
                .iter()
                .map(|&width| {
                    let (rows, _) = draw(&mut app, width, 24);
                    rows[row_index(&rows, "Think")].clone()
                })
                .collect()
        };
        assert_eq!(
            edges(FrameStyle::Round, &[62, 50, 40, 32, 28, 24, 16, 12, 11]),
            [
                "╭─ Thinking…  running cargo test · 12s ─────────── +2 above ─╮",
                "╭─ Thinking…  running cargo … · 12s ── +2 above ─╮",
                "╭─ Thinking…  12s ────────── +2 above ─╮",
                "╭─ Thinking…  12s ── +2 above ─╮",
                "╭─ Thinking… ─── +2 above ─╮",
                "╭─ Thinking…  12s ─────╮",
                "╭─ Thinking… ──╮",
                "╭─ Thinki… ╮",
                "─ Thinki… ─",
            ]
        );
        assert_eq!(
            edges(FrameStyle::Classic, &[50]),
            ["+- Thinking…  running cargo … · 12s -- +2 above -+"]
        );
    }

    // Bake: with no row for the box's top edge, the activity takes what the
    // draft's one row leaves at its end, or an empty draft's placeholder's
    // place; a typed draft that needs the row keeps it.
    #[test]
    fn a_terminal_without_the_top_edge_still_shows_the_activity() {
        let mut app = running(2, "running cargo test");
        let (rows, _) = draw(&mut app, 100, 1);
        assert!(rows[0].starts_with("  ❯ Enter steers"), "{rows:#?}");
        assert!(
            rows[0]
                .trim_end()
                .ends_with("Thinking…  running cargo test · 12s"),
            "{rows:#?}"
        );
        let (rows, _) = draw(&mut app, 40, 1);
        assert_eq!(rows[0].trim_end(), "  ❯ Thinking…  running cargo te… · 12s");
        // Two rows are enough for the edge.
        let (rows, _) = draw(&mut app, 40, 2);
        assert!(rows[0].starts_with("── Thinking…  running"), "{rows:#?}");
        app.draft.type_text("fix the parser");
        let (rows, cursor) = draw(&mut app, 40, 1);
        assert_eq!(rows[0].trim_end(), "  ❯ fix the parser      Thinking…  12s");
        assert_eq!(cursor.x, TEXT_X + 14);
        app.draft.type_text(" and its tests");
        let (rows, _) = draw(&mut app, 40, 1);
        assert_eq!(rows[0].trim_end(), "  ❯ fix the parser and its tests");
        // An approval that leaves only the draft's row keeps it in sight.
        let mut app = asking("why", "line");
        app.activity = running(0, "").activity;
        app.now = Duration::from_secs(13);
        for height in [4, 6, 8, 24] {
            let (rows, _) = draw(&mut app, 80, height);
            assert!(rows.iter().any(|r| r.contains("Thinking…")), "{rows:#?}");
        }
    }

    // Bake: the edge keeps the activity's own styles: the word in its colour
    // at each level, bold alone under NO_COLOR, and the rest dim as the rule.
    #[test]
    fn the_edge_draws_the_activity_in_its_own_styles() {
        for (tones, colour) in [
            (Tones::TrueColor, Color::Rgb(0xf9, 0x73, 0x16)),
            (Tones::Ansi, Color::Yellow),
            (Tones::None, Color::Reset),
        ] {
            let mut app = running(2, "running cargo test");
            app.tones = tones;
            // Between sweeps, the word rests.
            app.now = Duration::from_secs(1) + activity::BEAT * 20;
            let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
            terminal.draw(|f| render(&mut app, f)).unwrap();
            let y = row_index(&screen(&terminal), "Thinking…") as u16;
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(3, y)].fg, colour, "{tones:?}");
            assert_eq!(
                buffer[(3, y)].modifier.contains(Modifier::BOLD),
                tones == Tones::None
            );
            for x in [1, 14, 60] {
                assert!(buffer[(x, y)].modifier.contains(Modifier::DIM), "{x}");
            }
        }
    }

    // Bake: the runtime's phase is drawn on one row without its escapes and
    // control characters, and gives way first, cut and then whole, before
    // the time and the word do.
    #[test]
    fn the_activity_cleans_the_phase_and_gives_it_way_first() {
        let mut app = running(
            2,
            "Reading \u{1b}[31mcrates/\u{7}bake-tui-view/src/transcript.rs\u{1b}[0m\nnow",
        );
        let mut seen = Vec::new();
        for width in [120, 60, 40, 30, 22, 14] {
            let (rows, _) = draw(&mut app, width, 16);
            let row = &rows[row_index(&rows, "Thinking…")];
            assert!(!row.contains('\u{1b}') && !row.contains('\u{7}'), "{row:?}");
            assert!(row.width() <= usize::from(width));
            seen.push(on_edge(row).to_owned());
        }
        assert_eq!(
            seen,
            [
                "Thinking…  Reading crates/bake-tui-view/src/transcript.rs now · 12s",
                "Thinking…  Reading crates/bake-tui-view/src/tra… · 12s",
                "Thinking…  Reading crates/b… · 12s",
                "Thinking…  12s",
                "Thinking…  12s",
                "Thinking…",
            ]
        );
        // NO_COLOR keeps the words and the time; the colours go.
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal.draw(|f| render(&mut app, f)).unwrap();
        let buffer = terminal.backend().buffer();
        let y = row_index(&screen(&terminal), "Thinking…") as u16;
        assert!((0..80).all(|x| buffer[(x, y)].fg == Color::Reset));
    }

    // Bake: reading history while a turn runs, the activity stays on the
    // box's edge, and so does how the turn ended; the scroll pill keeps the
    // gap row over it. The rows above, and a selection on them, do not move
    // as the turn ends.
    #[test]
    fn the_activity_stays_in_sight_while_reading_history() {
        let mut app = running(40, "Running cargo test");
        draw(&mut app, 80, 24);
        key(&mut app, Key::PageUp);
        let (rows, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&rows, "❯");
        assert_eq!(
            on_edge(&rows[prompt - 1]),
            "Thinking…  Running cargo test · 12s"
        );
        assert!(
            rows[prompt - 2].contains("lines below · Ctrl+End"),
            "{rows:#?}"
        );
        assert!(!rows.iter().any(|r| r.contains("answer line 40")));
        // A selection held on the rows above while the turn ends.
        let (y, x) = find(&rows, "answer line");
        update(&mut app, mouse(MouseKind::Down, x, y, 0));
        update(&mut app, mouse(MouseKind::Drag, x + 6, y + 2, 10));
        let marked = reversed(&mut app, 80, 24);
        assert!(marked.iter().any(|r| !r.is_empty()));
        let above: Vec<String> = rows[..prompt - 1].to_vec();
        app.activity = None;
        app.summary = Some(crate::state::TurnSummary {
            outcome: Outcome::Completed,
            elapsed: Duration::from_secs(12),
            kind: ActivityKind::Turn,
        });
        let (rows, _) = draw(&mut app, 80, 24);
        assert_eq!(on_edge(&rows[prompt - 1]), "✓ Completed  12s");
        assert_eq!(rows[..prompt - 1], above[..]);
        assert_eq!(reversed(&mut app, 80, 24), marked);
        // The body's last rows select as any others.
        update(&mut app, mouse(MouseKind::Up, x + 6, y + 2, 20));
        let (y, x) = find(&rows[prompt - 4..], "answer line");
        let y = y + prompt as u16 - 4;
        update(&mut app, mouse(MouseKind::Down, x, y, 1000));
        update(&mut app, mouse(MouseKind::Drag, x + 13, y, 1010));
        let copied = update(&mut app, mouse(MouseKind::Up, x + 13, y, 1020));
        assert!(
            matches!(&copied[..], [Effect::Copy(text)] if text.starts_with("answer line")),
            "{copied:?}"
        );
    }

    // Bake: the pill counts the transcript's lines alone, one at a time, and
    // the ending is on the edge at every step back and forth.
    #[test]
    fn a_finished_turn_stays_on_the_edge_as_the_newest_line_leaves() {
        let mut app = running(40, "Running cargo test");
        app.activity = None;
        app.summary = Some(crate::state::TurnSummary {
            outcome: Outcome::Completed,
            elapsed: Duration::from_secs(12),
            kind: ActivityKind::Turn,
        });
        let (rows, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&rows, "❯");
        assert!(rows[prompt - 3].contains("answer line 40"));
        let mut pills = Vec::new();
        for _ in 0..3 {
            app.transcript.scroll_up(1);
            let (rows, _) = draw(&mut app, 80, 24);
            assert_eq!(on_edge(&rows[prompt - 1]), "✓ Completed  12s");
            assert!(!rows.iter().any(|r| r.contains("answer line 40")));
            pills.push(rows[prompt - 2].trim().to_owned());
        }
        assert_eq!(
            pills,
            [
                "↓ 1 line below · Ctrl+End",
                "↓ 2 lines below · Ctrl+End",
                "↓ 3 lines below · Ctrl+End",
            ]
        );
        app.transcript.scroll_down(3);
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(rows[prompt - 3].contains("answer line 40"));
        assert_eq!(on_edge(&rows[prompt - 1]), "✓ Completed  12s");
        assert!(app.transcript.following());
    }

    // Bake: the activity is not transcript text: a press on it selects
    // nothing, and a drag over the lines above it copies only theirs.
    #[test]
    fn the_activity_is_never_selected_or_copied() {
        let mut app = running(3, "Running cargo test");
        let (rows, _) = draw(&mut app, 80, 24);
        let (y, x) = find(&rows, "Thinking…");
        update(&mut app, mouse(MouseKind::Down, x, y, 0));
        update(&mut app, mouse(MouseKind::Drag, x + 8, y, 10));
        assert!(update(&mut app, mouse(MouseKind::Up, x + 8, y, 20)).is_empty());
        assert!(reversed(&mut app, 80, 24).iter().all(String::is_empty));
        let (first, column) = find(&rows, "answer line 2");
        update(&mut app, mouse(MouseKind::Down, column, first, 100));
        update(&mut app, mouse(MouseKind::Drag, 60, y, 110));
        let copied = update(&mut app, mouse(MouseKind::Up, 60, y, 120));
        assert_eq!(
            copied,
            [Effect::Copy("answer line 2\n\nanswer line 3".into())]
        );
        let marked = reversed(&mut app, 80, 24);
        assert!(marked[usize::from(y)].is_empty());
    }

    // Bake: inline, the activity is on the held region's box too, with live
    // rows or none, and the region is as tall with it as without, so a turn
    // starting or ending never scrolls the terminal.
    #[test]
    fn inline_draws_the_activity_on_the_edge_and_keeps_its_height() {
        let mut app = running(3, "Running cargo test");
        let published = app.settled_rows();
        let edge = "Thinking…  Running cargo test · 12s";
        let (rows, _) = draw_inline_published(&mut app, 80, 24, published);
        let prompt = row_index(&rows, "❯");
        assert_eq!(on_edge(&rows[prompt - 1]), edge);
        assert!(rows[..prompt - 1].iter().all(|r| text(r).is_empty()));
        app.transcript
            .set_live(vec![transcript::Row::Answer("live words".into())]);
        let (rows, _) = draw_inline_published(&mut app, 80, 24, published);
        assert_eq!(on_edge(&rows[prompt - 1]), edge);
        assert_eq!(row_index(&rows, "live words"), prompt - 3);
        for height in 1..40 {
            let mut idle = running(3, "");
            idle.activity = None;
            assert_eq!(
                inline_height(&app, 80, height),
                inline_height(&idle, 80, height),
                "{height}"
            );
        }
    }

    fn call_row(state: transcript::CallState, lines: usize) -> transcript::Row {
        transcript::Row::Call {
            tool: "Bash".into(),
            argument: "cargo test".into(),
            fields: Vec::new(),
            id: None,
            state,
            summary: None,
            output: (1..=lines).map(|n| format!("output {n}")).collect(),
            full_output_path: None,
        }
    }

    fn ctrl_o(app: &mut State) {
        update(app, Msg::Key(KeyInput::new(Key::Char('o'), Mods::CTRL)));
    }

    // Bake: Ctrl+O works from the composer while a turn runs. Following, the
    // newest line stays at the foot; reading, the row at the top stays; the
    // activity keeps the box's edge. While the tasks list has the keyboard,
    // it does nothing.
    #[test]
    fn ctrl_o_keeps_the_place_while_a_turn_runs() {
        use crate::transcript::Detail;
        let mut app = tasked(running(30, "running cargo test"));
        app.transcript.commit(vec![
            call_row(transcript::CallState::Done, 30),
            transcript::Row::Answer("after the call".into()),
        ]);
        let activity = "Thinking…  running cargo test · 12s";
        let (rows, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&rows, "❯");
        let foot = |rows: &[String]| {
            assert_eq!(on_edge(&rows[prompt - 1]), activity, "{rows:#?}");
            assert!(rows[prompt - 3].contains("after the call"), "{rows:#?}");
        };
        foot(&rows);
        assert!(!rows.iter().any(|r| r.contains("output 27")));
        ctrl_o(&mut app);
        assert_eq!(app.transcript.detail(), Detail::Full);
        let (rows, _) = draw(&mut app, 80, 24);
        foot(&rows);
        assert!(rows.iter().any(|r| r.contains("output 27")), "{rows:#?}");
        assert!(app.transcript.following());
        // Reading back, the top row holds.
        ctrl_o(&mut app);
        draw(&mut app, 80, 24);
        key(&mut app, Key::PageUp);
        key(&mut app, Key::PageUp);
        let (rows, _) = draw(&mut app, 80, 24);
        assert_eq!(on_edge(&rows[prompt - 1]), activity);
        let top = rows[0].clone();
        assert!(top.contains("answer line"), "{rows:#?}");
        for detail in [Detail::Full, Detail::Preview] {
            ctrl_o(&mut app);
            assert_eq!(app.transcript.detail(), detail);
            let (rows, _) = draw(&mut app, 80, 24);
            assert_eq!(rows[0], top);
            assert_eq!(on_edge(&rows[prompt - 1]), activity);
            assert!(!app.transcript.following());
        }
        // The tasks list holds the keyboard: Ctrl+O changes nothing.
        ctrl_g(&mut app);
        assert_eq!(app.focus, Focus::Tasks);
        ctrl_o(&mut app);
        assert_eq!(app.transcript.detail(), Detail::Preview);
        key(&mut app, Key::Esc);
        ctrl_o(&mut app);
        assert_eq!(app.transcript.detail(), Detail::Full);
    }

    // Bake: the runtime's phase names the running call in lowercase, with
    // `+N` for the calls running beside it. Cut, the name gives way and the
    // count stays; with too little room for both, the phase goes whole.
    #[test]
    fn a_cut_phase_keeps_the_count_of_calls_beside_it() {
        let mut app = running(2, "reading crates/bake-tui-view/src/transcript.rs +2");
        let mut seen = Vec::new();
        for width in [120, 60, 40, 30, 22] {
            let (rows, _) = draw(&mut app, width, 16);
            seen.push(on_edge(&rows[row_index(&rows, "Thinking…")]).to_owned());
        }
        assert_eq!(
            seen,
            [
                "Thinking…  reading crates/bake-tui-view/src/transcript.rs +2 · 12s",
                "Thinking…  reading crates/bake-tui-view/src/… +2 · 12s",
                "Thinking…  reading crate… +2 · 12s",
                "Thinking…  12s",
                "Thinking…  12s",
            ]
        );
        // A `+` that is not a count is cut as any other text.
        assert_eq!(fit_phase("searching a +b", 12), fit("searching a +b", 12));
    }

    // Bake: with nothing to say, the bar's row goes back to the
    // transcript; the tray's scopes bring it back with their titles.
    #[test]
    fn the_bar_takes_a_row_only_while_it_has_something_to_say() {
        let mut app = tasked(running(40, "Running cargo test"));
        app.activity = None;
        let (idle, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&idle, "❯");
        // Body, then the gap row, then the box.
        assert_eq!(idle[prompt - 2].trim(), "");
        assert!(idle[prompt - 3].contains("answer line 40"), "{idle:#?}");
        ctrl_g(&mut app);
        let (list_open, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&list_open, "❯");
        // The tasks list keeps its hints inside the tray, leaving no bar above
        // the composer.
        assert_eq!(list_open[prompt - 2].trim(), "");
        assert!(
            list_open
                .iter()
                .any(|r| r.starts_with("  ↑↓ select · Enter open · x stop · Esc close"))
        );
        // Opening a task brings the breadcrumb bar back above the composer.
        key(&mut app, Key::Enter);
        let (open, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&open, "❯");
        assert!(open[prompt - 2].starts_with("  Tasks / Explore auth  Esc back"));
        key(&mut app, Key::Esc);
        key(&mut app, Key::Esc);
        let (closed, _) = draw(&mut app, 80, 24);
        assert_eq!(closed, idle);
    }

    #[test]
    fn row_keys_give_way_below_sixty_columns() {
        let mut app = tasked(State::default());
        let (rows, _) = draw(&mut app, 60, 24);
        assert!(rows[row_index(&rows, "Sample tasks  2 running")].ends_with("Ctrl+G  "));
        let (rows, _) = draw(&mut app, 59, 24);
        assert!(!rows[row_index(&rows, "Sample tasks  2 running")].contains("Ctrl+G"));
    }

    /// A session's status: a model, its level, the context, and where it
    /// works.
    fn statused(mut app: State) -> State {
        app.status = status::StatusInput {
            model: Some("deepseek-official/deepseek-v4-flash".into()),
            thinking: Some("high".into()),
            context: Some(status::ContextUsage {
                used: Some(15_200),
                window: 128_000,
            }),
            branch: Some(status::Branch {
                name: "main".into(),
                detached: false,
            }),
            cwd: "~/projects/bake".into(),
            ascii: false,
            ..status::StatusInput::default()
        };
        app
    }

    // Bake: the status line is the screen's last rows, aligned with the rows
    // above it at both ends, at every width, under an open tray, and while a turn
    // runs; it gives way as `status::fit` ranks its fields and nothing in
    // it is cut mid-word but the location, from its start.
    #[test]
    fn the_status_line_is_the_last_row_and_holds_the_consolidated_status() {
        let mut app = tasked(statused(State::default()));
        // Its two rows, the second under the model.
        let last = |rows: &[String]| {
            rows[rows.len() - 2..]
                .iter()
                .map(|row| row.trim_end())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut seen = Vec::new();
        for width in [40, 60, 80, 120] {
            let (rows, _) = draw(&mut app, width, 24);
            seen.push(last(&rows));
        }
        // The location ends where the box's contents do, and follows the
        // model once it cannot be drawn whole.
        let wide = |gap: usize| {
            format!(
                "  ○ deepseek-v4-flash high{}~/projects/bake ⎇ main\n    ctx ~11% (15.2k/128k)",
                " ".repeat(gap)
            )
        };
        assert_eq!(
            seen,
            [
                "  ○ deepseek-v4-flash high  ⎇ main\n    ctx ~11% (15.2k/128k)".to_owned(),
                wide(10),
                wide(30),
                wide(70),
            ]
        );
        let (idle, _) = draw(&mut app, 80, 24);
        // A running turn changes only the dot; the activity is on the box.
        app.now = Duration::from_secs(2);
        ctrl_t(&mut app);
        let (rows, _) = draw(&mut app, 80, 24);
        let working = last(&idle).replacen('○', "●", 1);
        assert_eq!(last(&rows), working);
        assert!(!rows[row_index(&rows, "❯") - 2].contains("deepseek"));
        // An open tray sits above it.
        ctrl_g(&mut app);
        let (rows, _) = draw(&mut app, 80, 24);
        assert_eq!(last(&rows), working);
        assert!(rows[19].contains("bash-1"), "{rows:#?}");
        assert!(
            rows[21].contains("↑↓ select · Enter open · x stop · Esc close"),
            "{rows:#?}"
        );
        // The model is the row's anchor, in the terminal's foreground; the
        // level keeps its tone; labels, values, and the directory are dim.
        app.tones = Tones::TrueColor;
        let cells = status_cells(&mut app, 80);
        assert_eq!(
            style_at(&cells, " high", 1).fg,
            Some(Color::Rgb(0x38, 0xbd, 0xf8))
        );
        // Field by field: a workspace build unifies ratatui's
        // `underline-color` feature, which gives every cell an underline
        // colour.
        let anchor = style_at(&cells, "deepseek", 0);
        assert_eq!(
            (anchor.fg, anchor.bg, anchor.add_modifier),
            (None, None, Modifier::empty())
        );
        for needle in ["ctx", "~11%", "projects", "main"] {
            assert!(
                style_at(&cells, needle, 0)
                    .add_modifier
                    .contains(Modifier::DIM),
                "{needle}"
            );
        }
    }

    /// The status line's cells as drawn `width` wide: each cell's symbol and
    /// style, wide symbols' fillers left out and the reset colour as none.
    fn status_cells(app: &mut State, width: u16) -> Vec<(String, Style)> {
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|f| render(app, f)).unwrap();
        let buffer = terminal.backend().buffer();
        let first = 24 - layout::plan(24, needs(app, width, 24)).status;
        (first..24)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|at| &buffer[at])
            .filter(|cell| !cell.symbol().is_empty())
            .map(|cell| {
                // A cell drawn without a colour holds the reset colour.
                let mut style = cell.style();
                style.fg = style.fg.filter(|&fg| fg != Color::Reset);
                style.bg = style.bg.filter(|&bg| bg != Color::Reset);
                (cell.symbol().to_owned(), style)
            })
            .collect()
    }

    /// The style of the cell `offset` cells into the first `needle` on the
    /// status line.
    fn style_at(cells: &[(String, Style)], needle: &str, offset: usize) -> Style {
        let symbols: Vec<&str> = cells.iter().map(|(s, _)| s.as_str()).collect();
        let needle: Vec<String> = needle.graphemes(true).map(str::to_owned).collect();
        let at = symbols
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap_or_else(|| panic!("{needle:?} in {:?}", symbols.concat()));
        cells[at + offset].1
    }

    // Bake: the status line's colours, one palette under every colour
    // level. The dot follows the session, the gauge and the percentage warm
    // as the context fills, the cache's share warms as it falls, a detached
    // branch wants a look, and the thinking levels take the cool scale.
    // Under NO_COLOR nothing is coloured and the dot's glyph tells the
    // states apart.
    #[test]
    fn the_status_line_colours_its_indicators_from_one_palette() {
        use crate::runtime::{Approval, RuntimeUpdate, SessionStatus};
        let rgb = |r, g, b| Some(Color::Rgb(r, g, b));
        let levels = [Tones::TrueColor, Tones::Ansi, Tones::None];
        // Each case's expected colour as truecolor, ANSI, and NO_COLOR.
        let check = |app: &mut State, needle: &str, offset: usize, want: [Option<Color>; 3]| {
            for (tones, want) in levels.into_iter().zip(want) {
                app.tones = tones;
                let cells = status_cells(app, 120);
                assert_eq!(
                    style_at(&cells, needle, offset).fg,
                    want,
                    "{needle} under {tones:?}"
                );
            }
        };
        // The dot: no model waits on the user, then idle, working, waiting
        // on an approval, and failed.
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        check(
            &mut app,
            "◆ no model",
            0,
            [rgb(0xfa, 0xcc, 0x15), Some(Color::Yellow), None],
        );
        let status = |percent: u64, cache: Option<u64>, level: &str| {
            RuntimeUpdate::Status(SessionStatus {
                model: Some("p/model".into()),
                thinking: Some(level.into()),
                access: Some(status::Access::Full),
                context: Some(status::ContextUsage {
                    used: Some(percent * 1_000),
                    window: 100_000,
                }),
                tokens: None,
                cache: cache.map(|hit| status::CacheReading {
                    read: 1_000,
                    write: 0,
                    hit: Some(hit),
                }),
                auto_compact: None,
                callsign: None,
                name: None,
            })
        };
        update(&mut app, Msg::Runtime(status(23, None, "high")));
        app.status.branch = Some(status::Branch {
            name: "1a2b3c4".into(),
            detached: true,
        });
        check(&mut app, "○ model", 0, [None, None, None]);
        assert!(
            style_at(&status_cells(&mut app, 120), "○", 0)
                .add_modifier
                .contains(Modifier::DIM)
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::TurnStarted { seed: "s".into() }),
        );
        check(
            &mut app,
            "● model",
            0,
            [rgb(0xf9, 0x73, 0x16), Some(Color::Yellow), None],
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Approvals(vec![Approval {
                generation: 1,
                tool: "bash".into(),
                call_id: "c".into(),
                parent_call_id: None,
                reason: "r".into(),
                arguments: "a".into(),
                ..Default::default()
            }])),
        );
        check(
            &mut app,
            "◆ model",
            0,
            [rgb(0xfa, 0xcc, 0x15), Some(Color::Yellow), None],
        );
        update(&mut app, Msg::Runtime(RuntimeUpdate::Approvals(Vec::new())));
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::TurnEnded(Outcome::Failed)),
        );
        check(
            &mut app,
            "! model",
            0,
            [rgb(0xf8, 0x71, 0x71), Some(Color::Red), None],
        );
        // A detached branch is a notice.
        check(
            &mut app,
            "(1a2b3c4)",
            0,
            [rgb(0xfa, 0xcc, 0x15), Some(Color::Yellow), None],
        );
        // The percentage, through the thresholds.
        let green = [rgb(0x4a, 0xde, 0x80), Some(Color::Green), None];
        let yellow = [rgb(0xfa, 0xcc, 0x15), Some(Color::Yellow), None];
        let orange = [rgb(0xfb, 0x92, 0x3c), Some(Color::LightRed), None];
        let red = [rgb(0xf8, 0x71, 0x71), Some(Color::Red), None];
        for (percent, text) in [
            (23, None),
            (65, Some(yellow)),
            (75, Some(yellow)),
            (85, Some(orange)),
            (95, Some(red)),
        ] {
            update(&mut app, Msg::Runtime(status(percent, None, "high")));
            let reading = format!("~{percent}%");
            match text {
                Some(want) => check(&mut app, &reading, 0, want),
                None => assert!(
                    style_at(&status_cells(&mut app, 120), &reading, 0)
                        .add_modifier
                        .contains(Modifier::DIM)
                ),
            }
        }
        // The access in the palette's red without a sandbox, dim with one.
        check(&mut app, "full access", 0, red);
        for access in [status::Access::ReadOnly, status::Access::WorkspaceWrite] {
            app.status.access = Some(access);
            for tones in levels {
                app.tones = tones;
                let style = style_at(&status_cells(&mut app, 120), access.label(), 0);
                assert_eq!(style.fg, None);
                assert!(style.add_modifier.contains(Modifier::DIM));
            }
        }
        // No gauge is drawn.
        update(&mut app, Msg::Runtime(status(23, None, "high")));
        let cells = status_cells(&mut app, 120);
        assert!(
            !cells
                .iter()
                .any(|(symbol, _)| ["▰", "▱"].contains(&symbol.as_str()))
        );
        // The cache's share, turned on, warms as it falls.
        for (hit, want) in [(99, green), (60, yellow), (12, orange)] {
            update(&mut app, Msg::Runtime(status(23, Some(hit), "high")));
            check(&mut app, &format!("cache {hit}%"), 6, want);
        }
        // The thinking levels take the cool scale.
        for (level, want) in [
            (
                "high",
                [rgb(0x38, 0xbd, 0xf8), Some(Color::LightBlue), None],
            ),
            ("xhigh", [rgb(0xa7, 0x8b, 0xfa), Some(Color::Magenta), None]),
            (
                "max",
                [rgb(0xf4, 0x72, 0xb6), Some(Color::LightMagenta), None],
            ),
        ] {
            update(&mut app, Msg::Runtime(status(23, None, level)));
            check(&mut app, &format!(" {level}"), 1, want);
        }
    }

    #[test]
    fn the_transcript_scrolls_from_the_composer_and_names_the_way_back() {
        let mut app = State::default();
        app.draft.type_text("draft");
        let (rows, _) = draw(&mut app, 80, 16);
        // Following, the gap row above the box stays clear: no scroll keys.
        let hint = row_index(&rows, "❯") - 2;
        assert_eq!(rows[hint].trim(), "");
        assert!(rows[hint - 1].starts_with("  rejects it before splitting.     "));
        key(&mut app, Key::PageUp);
        let (rows, _) = draw(&mut app, 80, 16);
        assert!(rows.iter().any(|r| r.contains(" lines below · Ctrl+End")));
        assert!(
            !rows
                .iter()
                .any(|r| r.contains("reject it before splitting"))
        );
        update(&mut app, Msg::Key(KeyInput::new(Key::End, Mods::CTRL)));
        let (rows, _) = draw(&mut app, 80, 16);
        assert_eq!(rows[hint].trim(), "");
        // Navigation never touches the draft.
        assert_eq!((app.draft.text(), app.draft.caret()), ("draft", 5));
    }

    fn mouse(kind: MouseKind, column: u16, row: u16, at_ms: u64) -> Msg {
        Msg::Mouse(Mouse {
            kind,
            column,
            row,
            alt: false,
            at: Duration::from_millis(at_ms),
        })
    }

    #[test]
    fn a_press_on_the_draft_places_the_caret_at_its_cell() {
        let mut app = tasked(State::default());
        for c in "hello world".chars() {
            key(&mut app, Key::Char(c));
        }
        let (rows, _) = draw(&mut app, 40, 12);
        let row = row_index(&rows, "❯ hello world");
        let at = |rows: &[String], needle: &str| {
            let line = &rows[row];
            let byte = line.find(needle).unwrap();
            u16::try_from(line[..byte].chars().count()).unwrap()
        };
        let world = at(&rows, "world");
        let y = u16::try_from(row).unwrap();
        update(&mut app, mouse(MouseKind::Down, world, y, 0));
        assert_eq!(&app.draft.text()[app.draft.caret()..], "world");
        // Past the text, the row's last place; on the prompt, its start.
        update(&mut app, mouse(MouseKind::Down, 38, y, 0));
        assert_eq!(app.draft.caret(), app.draft.text().len());
        update(&mut app, mouse(MouseKind::Down, at(&rows, "❯"), y, 0));
        assert_eq!(app.draft.caret(), 0);
        // With the tasks list open the draft is not editable.
        ctrl_g(&mut app);
        draw(&mut app, 40, 12);
        update(&mut app, mouse(MouseKind::Down, world, y, 0));
        assert_eq!(app.draft.caret(), 0);
    }

    /// Each screen row's reversed cells, as text; empty where none are.
    fn reversed(app: &mut State, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| render(app, f)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .filter(|&x| buffer[(x, y)].modifier.contains(Modifier::REVERSED))
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect()
            })
            .collect()
    }

    /// The screen row holding `needle`, and the column it starts at.
    fn find(rows: &[String], needle: &str) -> (u16, u16) {
        let row = row_index(rows, needle);
        let line = &rows[row];
        let column = line[..line.find(needle).unwrap()].chars().count();
        (row as u16, column as u16)
    }

    #[test]
    fn a_drag_in_the_transcript_selects_and_reverses_its_cells() {
        let mut app = State::default();
        let (rows, _) = draw(&mut app, 80, 24);
        let (y, x) = find(&rows, "before splitting.");
        update(&mut app, mouse(MouseKind::Down, x, y, 0));
        update(&mut app, mouse(MouseKind::Drag, x + 5, y, 10));
        update(&mut app, mouse(MouseKind::Up, x + 5, y, 20));
        let marked = reversed(&mut app, 80, 24);
        // A dragged end covers its own cell.
        assert_eq!(marked[usize::from(y)], "before");
        assert!(
            marked
                .iter()
                .enumerate()
                .all(|(i, m)| i == usize::from(y) || m.is_empty())
        );
        // A click selects nothing and clears what was selected.
        update(&mut app, mouse(MouseKind::Down, x, y, 1000));
        update(&mut app, mouse(MouseKind::Up, x, y, 1010));
        assert!(app.selecting.range().is_none());
    }

    #[test]
    fn a_release_copies_the_selection_and_the_indicator_says_so() {
        let mut app = State::default();
        let (rows, _) = draw(&mut app, 80, 24);
        let (y, x) = find(&rows, "before splitting.");
        // Dragged from the line above to the middle of this one: soft-wrapped
        // prose rejoins without spurious newline or layout rail.
        // The scrollbar's column is not the transcript's, so it is not copied.
        let above: String = rows[usize::from(y) - 1].chars().take(79).collect();
        let above = above.trim();
        update(&mut app, mouse(MouseKind::Down, 0, y - 1, 0));
        update(&mut app, mouse(MouseKind::Drag, x + 5, y, 10));
        let copied = update(&mut app, mouse(MouseKind::Up, x + 5, y, 20));
        let text = format!("{above} rejects it before");
        assert_eq!(copied, [Effect::Copy(text)]);
        // A click copies nothing.
        update(&mut app, mouse(MouseKind::Down, x, y, 1000));
        assert!(update(&mut app, mouse(MouseKind::Up, x, y, 1010)).is_empty());
        // The indicator distinguishes confirmed copy, best-effort OSC 52, and
        // failure, at the right, then goes back.
        update(&mut app, Msg::Copied(crate::state::CopyOutcome::Copied));
        let (rows, _) = draw(&mut app, 80, 24);
        // The gap row right above the box.
        let gap = row_index(&rows, "❯") - 2;
        assert!(rows[gap].trim_end().ends_with("Copied"), "{:?}", rows[gap]);
        assert_eq!(app.next_change(), Some(COPIED));
        update(&mut app, Msg::Tick(COPIED));
        update(
            &mut app,
            Msg::Copied(crate::state::CopyOutcome::SentToTerminal),
        );
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(
            rows[gap].trim_end().ends_with("Sent to terminal"),
            "{:?}",
            rows[gap]
        );
        // Narrow width falls back to the short OSC 52 label without clipping.
        let (narrow, _) = draw(&mut app, 14, 24);
        let narrow_gap = row_index(&narrow, "❯") - 2;
        assert!(
            narrow[narrow_gap].trim_end().ends_with("Sent"),
            "{:?}",
            narrow[narrow_gap]
        );
        update(&mut app, Msg::Tick(COPIED * 2));
        update(&mut app, Msg::Copied(crate::state::CopyOutcome::Failed));
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(
            rows[gap].trim_end().ends_with("Copy failed"),
            "{:?}",
            rows[gap]
        );
        // Very narrow widths stay within bounds without panicking.
        let _ = draw(&mut app, 6, 24);
        update(&mut app, Msg::Tick(COPIED * 3));
        let (rows, _) = draw(&mut app, 80, 24);
        assert_eq!(rows[gap].trim(), "");
    }

    #[test]
    fn copy_outcomes_distinguish_tones_and_fit_narrow_widths() {
        use crate::state::CopyOutcome;

        let draw_buf = |app: &mut State, width: u16, height: u16| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| render(app, f)).unwrap();
            let buf = terminal.backend().buffer().clone();
            let rows: Vec<String> = (0..height)
                .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
                .collect();
            (rows, buf)
        };

        for (outcome, expected_wide, expected_fg) in [
            (CopyOutcome::Copied, "Copied", Color::Rgb(0x22, 0xc5, 0x5e)),
            (
                CopyOutcome::SentToTerminal,
                "Sent to terminal",
                Color::Rgb(0x38, 0xbd, 0xf8),
            ),
            (
                CopyOutcome::Failed,
                "Copy failed",
                Color::Rgb(0xef, 0x44, 0x44),
            ),
        ] {
            let mut app = State::new(FrameStyle::default(), Tones::TrueColor);
            update(&mut app, Msg::Copied(outcome));
            let (rows, buf) = draw_buf(&mut app, 60, 24);
            let gap = row_index(&rows, "❯") - 2;
            let trimmed = rows[gap].trim_end();
            assert!(trimmed.ends_with(expected_wide), "{:?}", rows[gap]);
            let col = trimmed.len().saturating_sub(1) as u16;
            assert_eq!(buf[(col, gap as u16)].fg, expected_fg);
        }

        // ANSI and NO_COLOR modes map cleanly without panicking on narrow rows.
        for tones in [Tones::Ansi, Tones::None] {
            let mut app = State::new(FrameStyle::default(), tones);
            update(&mut app, Msg::Copied(CopyOutcome::SentToTerminal));
            let (rows, buf) = draw_buf(&mut app, 40, 24);
            let gap = row_index(&rows, "❯") - 2;
            let trimmed = rows[gap].trim_end();
            assert!(trimmed.ends_with("Sent to terminal"), "{:?}", rows[gap]);
            let col = trimmed.len().saturating_sub(1) as u16;
            let expected = match tones {
                Tones::Ansi => Color::Cyan,
                Tones::None => Color::Reset,
                Tones::TrueColor => unreachable!(),
            };
            assert_eq!(buf[(col, gap as u16)].fg, expected);
            // Very narrow rows never panic or underflow.
            for width in [1, 4, 10, 15] {
                let _ = draw(&mut app, width, 24);
            }
        }
    }

    #[test]
    fn a_double_click_takes_a_word_and_a_triple_its_line() {
        let mut app = State::default();
        let (rows, _) = draw(&mut app, 80, 24);
        let (y, x) = find(&rows, "splitting.");
        let click = |app: &mut State, at: u64| {
            update(app, mouse(MouseKind::Down, x + 2, y, at));
            update(app, mouse(MouseKind::Up, x + 2, y, at + 5));
        };
        click(&mut app, 0);
        click(&mut app, 100);
        assert_eq!(reversed(&mut app, 80, 24)[usize::from(y)], "splitting");
        click(&mut app, 200);
        // A line runs from its first cell to the end of its text.
        let line = reversed(&mut app, 80, 24)[usize::from(y)].clone();
        assert_eq!(line, "  rejects it before splitting.");
        // Too slow, it starts over as a click.
        click(&mut app, 2000);
        click(&mut app, 2600);
        assert!(app.selecting.range().is_none());
    }

    #[test]
    fn esc_and_a_new_width_drop_the_selection_before_anything_else() {
        let mut app = State::default();
        update(
            &mut app,
            Msg::Key(KeyInput::new(Key::Char('t'), Mods::CTRL)),
        );
        let (rows, _) = draw(&mut app, 80, 24);
        let (y, x) = find(&rows, "before splitting.");
        let select = |app: &mut State| {
            update(app, mouse(MouseKind::Down, x, y, 0));
            update(app, mouse(MouseKind::Drag, x + 3, y, 10));
            update(app, mouse(MouseKind::Up, x + 3, y, 20));
        };
        select(&mut app);
        assert!(app.selecting.range().is_some());
        key(&mut app, Key::Esc);
        assert!(app.selecting.range().is_none());
        // The sample turn still runs: Esc only dropped the selection.
        assert!(app.activity.is_some());
        select(&mut app);
        update(&mut app, Msg::Resize { cols: 80, rows: 24 });
        update(&mut app, Msg::Resize { cols: 80, rows: 30 });
        assert!(app.selecting.range().is_some(), "a new height keeps it");
        update(
            &mut app,
            Msg::Resize {
                cols: 100,
                rows: 30,
            },
        );
        assert!(app.selecting.range().is_none());
    }

    #[test]
    fn a_drag_held_at_the_top_scrolls_the_selection_on() {
        let mut app = State::default();
        let (rows, _) = draw(&mut app, 80, 24);
        let (y, x) = find(&rows, "before splitting.");
        update(&mut app, mouse(MouseKind::Down, x, y, 0));
        update(&mut app, mouse(MouseKind::Drag, 4, 0, 10));
        assert!(app.transcript.following());
        // The loop wakes for the edge, and each step scrolls a line.
        assert_eq!(
            app.next_change(),
            Some(EDGE_SCROLL + Duration::from_millis(10))
        );
        update(
            &mut app,
            Msg::Tick(Duration::from_millis(10) + EDGE_SCROLL * 3),
        );
        assert!(!app.transcript.following());
        let top = app.transcript.top();
        assert_eq!(app.selecting.range().map(|r| r.start.at), Some(top));
        // Released, the edge stops.
        update(&mut app, mouse(MouseKind::Up, 4, 0, 200));
        assert_eq!(app.next_change(), None);
    }

    /// The scrollbar column of a drawn screen, top to bottom.
    fn bar(rows: &[String], track: ScrollTrack) -> String {
        rows[usize::from(track.top)..usize::from(track.top + track.rows)]
            .iter()
            .map(|r| r.chars().nth(usize::from(track.column)).unwrap())
            .collect()
    }

    #[test]
    fn the_scrollbar_shows_where_the_viewport_is() {
        let mut app = State::default();
        let (rows, _) = draw(&mut app, 80, 24);
        let track = app.track.expect("the history outgrows the viewport");
        assert_eq!(track.column, 79);
        // Following: the thumb rests at the foot of the track.
        let column = bar(&rows, track);
        assert!(column.ends_with('┃') && column.starts_with('│'), "{column}");
        // At the start, at its head; reading, the hint counts what is below.
        update(&mut app, Msg::Key(KeyInput::new(Key::Home, Mods::CTRL)));
        let (rows, _) = draw(&mut app, 80, 24);
        let column = bar(&rows, track);
        assert!(column.starts_with('┃') && column.ends_with('│'), "{column}");
        let below = app.transcript.total() - app.transcript.height;
        let pill = format!("↓ {below} lines below · Ctrl+End");
        assert!(rows.iter().any(|r| r.contains(&pill)), "{pill}");
        // The classic frame draws it in ASCII.
        let mut classic = State::new(FrameStyle::Classic, Tones::None);
        let (rows, _) = draw(&mut classic, 80, 24);
        let column = bar(&rows, classic.track.unwrap());
        assert!(column.chars().all(|c| c == '#' || c == '|'), "{column}");
    }

    #[test]
    fn the_wheel_scrolls_the_transcript_and_steps_the_list() {
        let mut app = tasked(State::default());
        draw(&mut app, 80, 24);
        update(&mut app, mouse(MouseKind::WheelUp, 10, 5, 1_000));
        assert!(!app.transcript.following());
        let one = app.transcript.offset();
        update(&mut app, mouse(MouseKind::WheelUp, 10, 5, 2_000));
        assert_eq!(
            app.transcript.offset(),
            one - 1,
            "a lone notch moves one row"
        );
        // Alt moves five times as far.
        update(
            &mut app,
            Msg::Mouse(Mouse {
                alt: true,
                ..match mouse(MouseKind::WheelUp, 10, 5, 3_000) {
                    Msg::Mouse(m) => m,
                    _ => unreachable!(),
                }
            }),
        );
        assert_eq!(app.transcript.offset(), one - 6);
        for at in 0..20 {
            update(
                &mut app,
                mouse(MouseKind::WheelDown, 10, 5, 4_000 + at * 1_000),
            );
        }
        assert!(
            app.transcript.following(),
            "down to the bottom follows again"
        );
        // In the tasks list, the wheel over the tray steps the selection
        // across both groups, and over the transcript above it still
        // scrolls the transcript.
        use crate::tasks::TaskId;
        let chosen = |app: &State| app.selected_task().map(crate::tasks::Task::id);
        ctrl_g(&mut app);
        draw(&mut app, 80, 24);
        update(&mut app, mouse(MouseKind::WheelDown, 10, 22, 40_000));
        assert_eq!(chosen(&app), Some(TaskId::Agent("tester".into())));
        update(&mut app, mouse(MouseKind::WheelUp, 10, 22, 41_000));
        assert_eq!(chosen(&app), Some(TaskId::Agent("explorer".into())));
        for at in 0..3 {
            update(
                &mut app,
                mouse(MouseKind::WheelDown, 10, 22, 42_000 + at * 1_000),
            );
            draw(&mut app, 80, 24);
        }
        assert_eq!(chosen(&app), Some(TaskId::Shell("bash-2".into())));
        update(&mut app, mouse(MouseKind::WheelUp, 10, 5, 46_000));
        assert_eq!(chosen(&app), Some(TaskId::Shell("bash-2".into())));
        assert!(!app.transcript.following());
    }

    #[test]
    fn pressing_and_dragging_the_scrollbar_moves_the_transcript() {
        let mut app = State::default();
        app.draft.type_text("keep");
        draw(&mut app, 80, 24);
        let track = app.track.unwrap();
        // A press at the head of the track goes to the start.
        update(&mut app, mouse(MouseKind::Down, track.column, track.top, 0));
        assert_eq!(app.transcript.offset(), 0);
        // Dragging follows the pointer, even off the bar, and the thumb is
        // accented while it is held.
        update(
            &mut app,
            mouse(MouseKind::Drag, 3, track.top + track.rows / 2, 10),
        );
        let middle = app.transcript.offset();
        assert!(middle > 0 && !app.transcript.following());
        app.tones = Tones::TrueColor;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(&mut app, f)).unwrap();
        let thumb = app.transcript.thumb(usize::from(track.rows)).unwrap();
        let y = track.top + thumb.start as u16;
        assert_eq!(
            terminal.backend().buffer()[(track.column, y)].fg,
            Color::Rgb(0x0e, 0xa5, 0xe9)
        );
        update(
            &mut app,
            mouse(MouseKind::Drag, 3, track.top + track.rows + 10, 20),
        );
        assert!(app.transcript.following(), "dragged past the foot");
        // Released, a drag does nothing; a press off the bar does nothing.
        update(&mut app, mouse(MouseKind::Up, 3, 0, 30));
        update(&mut app, mouse(MouseKind::Drag, 3, track.top, 40));
        assert!(app.transcript.following());
        update(&mut app, mouse(MouseKind::Down, 3, track.top, 50));
        assert!(app.transcript.following());
        assert_eq!(app.draft.text(), "keep");
    }

    fn screen(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn reading_puts_a_centred_pill_just_above_the_box() {
        let mut app = State::default();
        let (rows, _) = draw(&mut app, 80, 24);
        // The gap row right above the box; following, it stays clear.
        let gap = row_index(&rows, "❯") - 2;
        assert_eq!(rows[gap].trim(), "");
        key(&mut app, Key::PageUp);
        let (rows, _) = draw(&mut app, 80, 24);
        let pill = &rows[gap];
        let below = app.transcript.total() - app.transcript.offset() - app.transcript.height;
        let text = format!(" ↓ {below} lines below · Ctrl+End ");
        let start = pill.find(&text).expect(pill);
        // Centred on the row the box spans.
        let left = pill[..start].chars().count();
        let right = 78 - left - text.chars().count();
        assert!(left.abs_diff(right) <= 1, "{left} {right}");
        // Its spot is recorded, and a press there follows output again.
        let spot = app.latest.unwrap();
        assert_eq!(
            (usize::from(spot.row), usize::from(spot.column)),
            (gap, left)
        );
        update(
            &mut app,
            mouse(MouseKind::Down, spot.column + 2, spot.row, 0),
        );
        assert!(app.transcript.following());
        let (rows, _) = draw(&mut app, 80, 24);
        assert_eq!(app.latest, None);
        assert_eq!(rows[gap].trim(), "");
    }

    #[test]
    fn output_arriving_while_reading_turns_the_pill_yellow() {
        let mut app = State::default();
        app.tones = Tones::TrueColor;
        draw(&mut app, 80, 24);
        key(&mut app, Key::PageUp);
        draw(&mut app, 80, 24);
        // A sample turn appends its call below what is being read.
        ctrl_t(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(&mut app, f)).unwrap();
        let rows = screen(&terminal);
        let y = rows
            .iter()
            .position(|r| r.contains("↓ New output · "))
            .unwrap();
        let x = rows[y][..rows[y].find('↓').unwrap()].chars().count() as u16;
        let cell = &terminal.backend().buffer()[(x, y as u16)];
        assert_eq!(cell.fg, Color::Rgb(0xfd, 0xe6, 0x8a));
        assert_eq!(cell.bg, Color::Rgb(0x3a, 0x34, 0x16));
        // Following again clears it.
        update(&mut app, Msg::Key(KeyInput::new(Key::End, Mods::CTRL)));
        draw(&mut app, 80, 24);
        assert!(!app.transcript.new_below());
    }

    #[test]
    fn the_pill_gives_up_its_key_then_its_count_before_it_is_cut() {
        let pill = |below, fresh, width| {
            scroll_pill(below, fresh, Tones::None, width).map(|l| l.to_string())
        };
        assert_eq!(
            pill(12, false, 80).unwrap(),
            " ↓ 12 lines below · Ctrl+End "
        );
        assert_eq!(pill(12, false, 20).unwrap(), " ↓ 12 lines below ");
        assert_eq!(pill(12, false, 8).unwrap(), " ↓ 12 ");
        assert_eq!(
            pill(12, true, 80).unwrap(),
            " ↓ New output · 12 lines below · Ctrl+End "
        );
        assert_eq!(pill(12, true, 30).unwrap(), " ↓ New output · Ctrl+End ");
        assert_eq!(pill(12, true, 15).unwrap(), " ↓ New output ");
        assert_eq!(pill(12, false, 4), None);
    }

    #[test]
    fn home_reaches_the_drawn_row_before_the_line() {
        let mut app = State::default();
        for c in "alpha beta gamma delta".chars() {
            key(&mut app, Key::Char(c));
        }
        // At 20 columns the draft wraps at 15: "alpha beta " / "gamma delta".
        draw(&mut app, 20, 12);
        key(&mut app, Key::Home);
        assert_eq!(&app.draft.text()[app.draft.caret()..], "gamma delta");
        key(&mut app, Key::Home);
        assert_eq!(app.draft.caret(), 0);
    }

    #[test]
    fn staged_images_are_listed_in_a_panel_above_the_bar() {
        use crate::paste::Image;
        use crate::state::ImageSource;
        let mut app = State::default();
        for name in ["a.png", "b.png", "c.png", "d.png", "e.png"] {
            let image = Image {
                name: name.into(),
                media_type: "image/png",
                bytes: 10,
                size: Some((2, 1)),
                data: crate::paste::ImageData::default(),
            };
            update(
                &mut app,
                Msg::ImageRead {
                    source: ImageSource::Clipboard,
                    image: Some(image),
                },
            );
        }
        let (rows, _) = draw(&mut app, 80, 24);
        let title = row_index(&rows, "Staged attachments: 5");
        assert_eq!(
            rows[title + 1].trim_end(),
            "  1. a.png · image/png · 10 B · 2×1"
        );
        assert_eq!(rows[title + 4].trim_end(), "  +2 more lines");
        assert!(rows[title + 5].contains("Erase a placeholder"));
        // With nothing on the bar, the panel sits right over the box.
        assert_eq!(title + 6, row_index(&rows, "❯") - 1);
        // Erasing every placeholder takes the panel away.
        update(
            &mut app,
            Msg::Key(KeyInput::new(Key::Char('u'), Mods::CTRL)),
        );
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(!rows.iter().any(|r| r.contains("Staged attachments")));
    }

    fn found(app: &mut State, query: &str, found: Result<Vec<Candidate>, String>) {
        update(
            app,
            Msg::FilesFound {
                query: query.into(),
                found,
            },
        );
    }

    fn candidate(path: &str, kind: PathKind) -> Candidate {
        Candidate {
            path: path.into(),
            kind,
        }
    }

    #[test]
    fn the_file_menu_lists_mentions_and_says_when_it_looks_or_fails() {
        let mut app = State::default();
        key(&mut app, Key::Char('@'));
        let (rows, _) = draw(&mut app, 80, 30);
        // The box's top edge; with nothing on the bar, the menu is over it.
        let bar = row_index(&rows, "❯") - 1;
        assert_eq!(rows[bar - 1].trim_end(), "    Finding paths…");
        // One kind: no kind column. The box's edge names Tab.
        let files = (0..10)
            .map(|i| candidate(&format!("f{i}.md"), PathKind::File))
            .collect();
        found(&mut app, "", Ok(files));
        let (rows, _) = draw(&mut app, 80, 30);
        let first = row_index(&rows, "f0.md");
        assert_eq!(rows[first].trim_end(), "  ▸ f0.md");
        assert_eq!(
            rows[first + 8].trim_end(),
            "    +2 more, keep typing to narrow"
        );
        assert_eq!(first + 9, bar);
        assert!(rows.iter().any(|r| r.contains("Tab completes")));
        // Mixed kinds name each; a long path keeps its end.
        let long = format!("{}/name.rs", "deep".repeat(12));
        found(
            &mut app,
            "",
            Ok(vec![
                candidate("src", PathKind::Directory),
                candidate(&long, PathKind::File),
            ]),
        );
        let (rows, _) = draw(&mut app, 80, 30);
        assert!(rows[bar - 2].starts_with("  ▸ src/"), "{rows:#?}");
        assert!(rows[bar - 2].trim_end().ends_with("Directory"));
        assert!(rows[bar - 1].starts_with("    …"));
        assert!(rows[bar - 1].contains("deep/name.rsFile"));
        // Nothing found, and a failure, each take a row.
        found(&mut app, "", Err("denied".into()));
        let (rows, _) = draw(&mut app, 80, 30);
        assert_eq!(rows[bar - 2].trim_end(), "    No matching paths");
        assert_eq!(
            rows[bar - 1].trim_end(),
            "    File discovery failed: denied"
        );
        assert!(!rows.iter().any(|r| r.contains("Tab completes")));
    }

    #[test]
    fn the_slash_menu_sits_above_the_bar_and_keeps_its_selection_in_view() {
        // A live session's catalog, which is longer than the menu.
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        key(&mut app, Key::Char('/'));
        let (rows, _) = draw(&mut app, 80, 30);
        // The box's top edge; with nothing on the bar, the menu is over it.
        let bar = row_index(&rows, "❯") - 1;
        // Eight of twenty-one commands, the frequent ones first, then a count.
        let first = row_index(&rows, "/model");
        assert_eq!(first + 9, bar);
        assert!(rows[first].starts_with("  ▸ /model           [search]  Choose the model"));
        assert!(rows[first + 1].starts_with("    /resume          Resume a saved session"));
        assert_eq!(
            rows[first + 8].trim_end(),
            "    +13 more, keep typing to narrow"
        );
        // The box's edge names the menu's key.
        assert!(rows.iter().any(|r| r.contains("Tab completes")));
        // Up from the first wraps to the last, which scrolls into view.
        key(&mut app, Key::Up);
        let (rows, _) = draw(&mut app, 80, 30);
        assert!(rows[bar - 2].starts_with("  ▸ /spawn"));
        assert!(!rows.iter().any(|r| r.contains("/model")));
        // Nothing matching says so in one row, past the rail.
        key(&mut app, Key::Char('z'));
        let (rows, _) = draw(&mut app, 80, 30);
        assert_eq!(rows[bar - 1].trim_end(), "    No matching commands");
        assert!(!rows.iter().any(|r| r.contains("Tab completes")));
        // A typed command with a hint shows its usage once the menu closes.
        update(
            &mut app,
            Msg::Key(KeyInput::new(Key::Char('u'), Mods::CTRL)),
        );
        for c in "/model ".chars() {
            key(&mut app, Key::Char(c));
        }
        let (rows, _) = draw(&mut app, 80, 30);
        assert_eq!(
            rows[bar - 1].trim_end(),
            "  /model [search]  Choose the model"
        );
    }

    #[test]
    fn the_slash_menu_renders_skills_templates_and_stays_bounded_with_many_skills() {
        use crate::runtime::{DynamicCommand, DynamicCommandKind, RuntimeUpdate};

        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Commands(vec![
                DynamicCommand {
                    name: "review".into(),
                    hint: None,
                    description: "Review code changes".into(),
                    kind: DynamicCommandKind::Skill,
                },
                DynamicCommand {
                    name: "release-notes".into(),
                    hint: None,
                    description: "Write release notes from commits".into(),
                    kind: DynamicCommandKind::Skill,
                },
                DynamicCommand {
                    name: "deploy".into(),
                    hint: Some("<env>".into()),
                    description: "Deploy a build".into(),
                    kind: DynamicCommandKind::Template,
                },
            ])),
        );

        let (rows, _) = draw(&mut app, 80, 30);
        assert!(
            rows.iter()
                .any(|row| row.contains("Type a draft · $ mentions a skill"))
        );

        // Typing `/` shows built-ins first with the updated total count.
        key(&mut app, Key::Char('/'));
        let (rows, _) = draw(&mut app, 80, 30);
        let bar = row_index(&rows, "❯") - 1;
        let first = row_index(&rows, "/model");
        assert_eq!(first + 9, bar);
        assert_eq!(
            rows[first].trim_end(),
            "  ▸ /model                [search]  Choose the model"
        );
        assert_eq!(
            rows[first + 1].trim_end(),
            "    /resume               Resume a saved session from this directory"
        );
        assert_eq!(
            rows[first + 8].trim_end(),
            "    +16 more, keep typing to narrow"
        );

        // Typing `/skill:re` narrows to the matching skills with exact layout.
        for c in "skill:re".chars() {
            key(&mut app, Key::Char(c));
        }
        let (rows, _) = draw(&mut app, 80, 30);
        let bar = row_index(&rows, "❯") - 1;
        let first = row_index(&rows, "/skill:review");
        assert_eq!(first + 2, bar);
        assert_eq!(
            rows[first].trim_end(),
            "  ▸ /skill:review         Review code changes"
        );
        assert_eq!(
            rows[first + 1].trim_end(),
            "    /skill:release-notes  Write release notes from commits"
        );

        // The same skills can be mentioned in prose, without listing commands or templates.
        update(
            &mut app,
            Msg::Key(KeyInput::new(Key::Char('u'), Mods::CTRL)),
        );
        for c in "check $rvw".chars() {
            key(&mut app, Key::Char(c));
        }
        let (rows, _) = draw(&mut app, 80, 30);
        let first = row_index(&rows, "▸ $review");
        assert_eq!(rows[first].trim_end(), "  ▸ $review  Review code changes");
        key(&mut app, Key::Tab);
        let (rows, cursor) = draw(&mut app, 80, 30);
        let input = row_index(&rows, "❯ check $review");
        assert_eq!(cursor, Position::new(18, input as u16));
        assert!(app.menu().is_none());

        // 60 skills stay bounded to MENU_ROWS + 1 count row and wrap cleanly.
        let sixty: Vec<DynamicCommand> = (1..=60)
            .map(|n| DynamicCommand {
                name: format!("skill-{n:02}"),
                hint: None,
                description: format!("Skill number {n}"),
                kind: DynamicCommandKind::Skill,
            })
            .collect();
        update(&mut app, Msg::Runtime(RuntimeUpdate::Commands(sixty)));
        update(
            &mut app,
            Msg::Key(KeyInput::new(Key::Char('u'), Mods::CTRL)),
        );
        for c in "/skill:".chars() {
            key(&mut app, Key::Char(c));
        }
        let (rows, _) = draw(&mut app, 80, 30);
        let bar = row_index(&rows, "❯") - 1;
        let first = row_index(&rows, "/skill:skill-01");
        assert_eq!(first + 9, bar);
        assert_eq!(
            rows[first + 8].trim_end(),
            "    +52 more, keep typing to narrow"
        );
        key(&mut app, Key::Up);
        let (rows, _) = draw(&mut app, 80, 30);
        assert!(rows[bar - 2].starts_with("  ▸ /skill:skill-60"));

        // Untrusted wide chars, control chars, and long descriptions stay
        // panic-free, control-free, and within width at narrow and wide sizes.
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Commands(vec![DynamicCommand {
                name: format!("日本語{}", "x".repeat(80)),
                hint: None,
                description: format!("\x1b[31mred\x07\nline2 {}", "漢字".repeat(80)),
                kind: DynamicCommandKind::Skill,
            }])),
        );
        update(
            &mut app,
            Msg::Key(KeyInput::new(Key::Char('u'), Mods::CTRL)),
        );
        for c in "/skill:".chars() {
            key(&mut app, Key::Char(c));
        }
        for width in [20, 40, 80] {
            let (rows, _) = draw(&mut app, width, 24);
            for row in &rows {
                assert!(!row.chars().any(char::is_control), "{width}: {row:?}");
                assert!(
                    row.width() <= usize::from(width),
                    "{width}: {} > {width}: {row:?}",
                    row.width()
                );
            }
        }
    }

    #[test]
    fn an_armed_quit_asks_for_a_second_press_above_the_bar() {
        let mut app = State::default();
        app.notice = Some(Notice::NoCommands);
        let ctrl_c = Msg::Key(KeyInput::new(Key::Char('c'), Mods::CTRL));
        update(&mut app, ctrl_c.clone());
        let (rows, _) = draw(&mut app, 80, 24);
        let prompt = row_index(&rows, "Press Ctrl-C again to quit");
        assert_eq!(prompt + 2, row_index(&rows, "❯"));
        assert!(!rows.iter().any(|r| r.contains("not available")));
        // Once it lapses, the notice it covered is back.
        update(&mut app, Msg::Tick(QUIT_WINDOW));
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(!rows.iter().any(|r| r.contains("again to quit")));
        assert!(rows.iter().any(|r| r.contains("not available")));
    }

    #[test]
    fn pending_input_sits_above_the_attachments_and_cuts_long_prompts() {
        use crate::runtime::{Pending, RuntimeUpdate, Target};
        let mut app = State::default();
        let waiting = |text: &str, target| Pending {
            text: text.into(),
            target,
        };
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Pending(vec![
                waiting("first\nsecond", Target::NextStep),
                waiting(&"long ".repeat(30), Target::NextTurn),
            ])),
        );
        app.attachments.push((
            1,
            crate::paste::Image {
                name: "a.png".into(),
                media_type: "image/png",
                bytes: 1,
                size: None,
                data: crate::paste::ImageData::default(),
            },
        ));
        let (rows, _) = draw(&mut app, 60, 24);
        let title = row_index(&rows, "Pending input");
        assert!(rows[title].starts_with("  Pending input"));
        assert_eq!(rows[title + 1].trim_end(), "  Next step: first second");
        assert!(rows[title + 2].starts_with("  Next turn: long long"));
        assert!(rows[title + 2].trim_end().ends_with('…'));
        assert!(rows[title + 2].width() <= 60);
        assert_eq!(rows[title + 3].trim_end(), "  Alt+↑ sends it now");
        assert_eq!(title + 4, row_index(&rows, "Staged attachments: 1"));
        // With nothing waiting, the panel gives its rows back.
        update(&mut app, Msg::Runtime(RuntimeUpdate::Pending(Vec::new())));
        let (rows, _) = draw(&mut app, 60, 24);
        assert!(!rows.iter().any(|r| r.contains("Pending input")));
    }

    #[test]
    fn inline_keeps_fullscreen_composer_rows_and_absolute_mouse_geometry() {
        use ratatui_core::terminal::{TerminalOptions, Viewport};
        // Bake: with and without the activity on the box.
        for (width, active) in [1, 12, 40, 80]
            .into_iter()
            .flat_map(|w| [(w, false), (w, true)])
        {
            for physical_height in [1, 4, 8, 24, 40] {
                for draft_rows in [1, 2, 5, 12] {
                    let mut app = State::default();
                    if active {
                        app.activity = Some(Activity {
                            kind: ActivityKind::Turn,
                            word: "Thinking",
                            started: Duration::ZERO,
                            runtime: true,
                        });
                    }
                    app.draft.paste(&vec!["x"; draft_rows].join("\n"));
                    let height = inline_height(&app, width, physical_height);
                    let expected =
                        layout::plan(physical_height, needs(&app, width, physical_height)).composer;
                    let published = app.settled_rows();
                    let mut terminal = Terminal::with_options(
                        TestBackend::new(width, physical_height),
                        TerminalOptions {
                            viewport: Viewport::Fixed(Rect::new(
                                0,
                                physical_height - height,
                                width,
                                height,
                            )),
                        },
                    )
                    .unwrap();
                    terminal
                        .draw(|frame| render_inline(&mut app, frame, published, physical_height))
                        .unwrap();
                    let spot = app.draft_spot.unwrap();
                    assert_eq!(
                        spot.rows, expected,
                        "{width}x{physical_height}, {draft_rows} draft rows"
                    );
                    assert!(spot.top_row >= physical_height - height);
                    let expected_caret =
                        editor::layout(app.draft.text(), app.draft.caret(), spot.width).rows
                            [spot.first]
                            .start;
                    update(
                        &mut app,
                        mouse(MouseKind::Down, spot.text_x, spot.top_row, 0),
                    );
                    assert_eq!(app.draft.caret(), expected_caret);
                }
            }
        }
    }

    // Bake: an intentional byte-order mark (U+FEFF) present in source text is
    // preserved when selected and copied, rather than silently stripped.
    #[test]
    fn a_copy_preserves_intentional_source_byte_order_marks() {
        let mut app = State::default();
        app.transcript.set_live(vec![transcript::Row::Answer(
            "\u{feff}copied \u{feff}words".into(),
        )]);
        let (rows, _) = draw(&mut app, 80, 24);
        let (y, x) = find(&rows, "copied");
        update(&mut app, mouse(MouseKind::Down, x, y, 0));
        update(&mut app, mouse(MouseKind::Drag, x + 12, y, 10));
        assert_eq!(
            update(&mut app, mouse(MouseKind::Up, x + 12, y, 20)),
            vec![Effect::Copy("\u{feff}copied \u{feff}words".into())]
        );
    }

    #[test]
    fn inline_selection_copies_the_displayed_live_row_after_padding() {
        use ratatui_core::terminal::{TerminalOptions, Viewport};
        let mut app = State::default();
        // Bake: the activity on the edge under the live row is not copied
        // with it.
        app.activity = Some(Activity {
            kind: ActivityKind::Turn,
            word: "Thinking",
            started: Duration::ZERO,
            runtime: true,
        });
        let published = app.settled_rows();
        app.transcript
            .set_live(vec![transcript::Row::Answer("live words".into())]);
        let height = (inline_height(&app, 80, 24) + 3).min(24);
        let mut terminal = Terminal::with_options(
            TestBackend::new(80, 24),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 24 - height, 80, height)),
            },
        )
        .unwrap();
        terminal
            .draw(|frame| render_inline(&mut app, frame, published, 24))
            .unwrap();
        let area = app.transcript_area.unwrap();
        let displayed: Vec<_> = app
            .transcript
            .screen()
            .into_iter()
            .filter(|(at, _)| at.row >= published)
            .collect();
        let row = displayed
            .iter()
            .position(|(_, text)| text.to_string().contains("live words"))
            .unwrap();
        let column =
            u16::try_from(displayed[row].1.to_string().find("live words").unwrap()).unwrap();
        let y = area.y + row as u16;
        assert!(screen(&terminal)[usize::from(y) + 2].contains("Thinking…"));
        update(&mut app, mouse(MouseKind::Down, column, y, 0));
        update(&mut app, mouse(MouseKind::Drag, column + 10, y + 2, 10));
        assert_eq!(
            update(&mut app, mouse(MouseKind::Up, column + 10, y + 2, 20)),
            vec![Effect::Copy("live words".into())]
        );
    }

    #[test]
    fn fit_cuts_between_graphemes_and_marks_the_cut() {
        assert_eq!(fit("abc", 3), "abc");
        assert_eq!(fit("abcd", 3), "ab…");
        assert_eq!(fit("界界界", 4), "界…");
        assert_eq!(fit("e\u{301}e\u{301}e", 3), "e\u{301}e\u{301}e");
        assert_eq!(fit("e\u{301}e\u{301}e", 2), "e\u{301}…");
        assert_eq!(fit("ab", 0), "");
    }

    #[test]
    fn a_notice_sits_between_the_pill_and_the_box() {
        let mut app = State::default();
        draw(&mut app, 80, 24);
        key(&mut app, Key::PageUp);
        app.notice = Some(Notice::NoCommands);
        let (rows, _) = draw(&mut app, 80, 24);
        let top = row_index(&rows, "❯") - 1;
        assert!(rows[top - 1].contains("Commands are not available"));
        assert!(rows[top - 2].contains("lines below · Ctrl+End"));
    }

    // ---- Approvals ----

    /// An escalated `bash` request that offers every answer.
    fn escalated(generation: u64) -> crate::runtime::Approval {
        crate::runtime::Approval {
            generation,
            tool: "bash".into(),
            call_id: "call_1".into(),
            reason: "escalate sandbox to danger-full-access: The build cache lives outside the workspace.".into(),
            arguments: "timeout: 30".into(),
            access: Some("run outside the sandbox".into()),
            target: Some("touch ~/.cache/tool/stamp".into()),
            justification: Some("The build cache lives outside the workspace.".into()),
            session: true,
            full_access: true,
            ..Default::default()
        }
    }

    fn asking(reason: &str, arguments: &str) -> State {
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(&mut app, Msg::Key(KeyInput::plain(Key::Char('d'))));
        update(
            &mut app,
            Msg::Runtime(crate::runtime::RuntimeUpdate::Approvals(vec![
                crate::runtime::Approval {
                    generation: 4,
                    tool: "bash\x1b[31m".into(),
                    call_id: "call\x07-4".into(),
                    parent_call_id: None,
                    reason: reason.into(),
                    arguments: arguments.into(),
                    ..Default::default()
                },
            ])),
        );
        app
    }

    /// `app` showing [`escalated`] armed, with `chosen` typed, drawn at
    /// `width` by 20.
    fn panel_app(frame: FrameStyle, tones: Tones, width: u16, typed: &str) -> State {
        let mut app = State::live(frame, tones, Vec::new());
        update(
            &mut app,
            Msg::Runtime(crate::runtime::RuntimeUpdate::Approvals(vec![escalated(4)])),
        );
        draw(&mut app, width, 20);
        let token = app.approval_drawn().expect("shown whole");
        update(&mut app, Msg::ApprovalArmed(token));
        for c in typed.chars() {
            key(&mut app, Key::Char(c));
        }
        app
    }

    /// The panel's rows, its frame included, with trailing blanks trimmed.
    fn panel_rows(app: &mut State, width: u16) -> Vec<String> {
        let (rows, _) = draw(app, width, 20);
        sheet_lines(&rows)
    }

    /// The longest form of `keys`, as the round or the classic frame has it.
    fn keys_text(keys: DialogKeys, classic: bool) -> String {
        sheet_words(&keys.forms()[0], classic)
    }

    /// What waits for the keyboard says, and the one key it offers.
    fn preparing() -> String {
        format!(
            "{} · {}",
            copy::DIALOG_PREPARING,
            keys_text(copy::DIALOG_WAITING_KEYS, false)
        )
    }

    /// One framed row of the panel at `width` columns: two cells of
    /// margin, the frame, a space, `text` padded, a space, the frame.
    fn boxed(width: usize, text: &str, classic: bool) -> String {
        let side = if classic { "|" } else { "│" };
        let inner = width - 8;
        format!("  {side} {text:<inner$} {side}")
    }

    /// The panel's edge at `width` columns, holding `text` after its left
    /// corner and, unless empty, `count` before its right one.
    fn edge(width: usize, top: bool, classic: bool, text: &str, count: &str) -> String {
        let (left, rule, right) = match (classic, top) {
            (true, _) => ("+", "-", "+"),
            (false, true) => ("╭", "─", "╮"),
            (false, false) => ("╰", "─", "╯"),
        };
        let text = if text.is_empty() {
            String::new()
        } else {
            format!(" {text} ")
        };
        let count = if count.is_empty() {
            String::new()
        } else {
            format!(" {count} ")
        };
        let fill = rule.repeat(width - 8 - text.width() - count.width());
        format!("  {left}{rule}{text}{fill}{count}{rule}{right}")
    }

    // Bake: the approval panel says in words what the call wants, shows
    // the command and the model's justification apart from the other
    // arguments, and lists the answers with their keys, the hints lined up
    // where they fit.
    #[test]
    fn the_approval_panel_reads_as_this_at_two_widths_and_in_the_classic_frame() {
        let expected = |width: usize, classic: bool, hints: bool, choices: [&str; 4]| {
            let quote = if classic {
                "\"The build cache lives outside the workspace.\""
            } else {
                "“The build cache lives outside the workspace.”"
            };
            let mark = if classic { "?" } else { "◆" };
            // At 60 columns the call's id takes a row of its own.
            let id = if width >= 80 { "  call_1" } else { "" };
            let hint = |label: &str, hint: &str| {
                if hints {
                    format!("{label:<27}  {hint}")
                } else {
                    label.to_owned()
                }
            };
            let mut rows = vec![
                edge(
                    width,
                    true,
                    classic,
                    &format!("{mark} bash wants to run outside the sandbox{id}"),
                    "",
                ),
                boxed(width, "  $ touch ~/.cache/tool/stamp", classic),
                boxed(width, &format!("  {quote}"), classic),
                boxed(width, "  Arguments:", classic),
                boxed(width, "  timeout: 30", classic),
                boxed(width, choices[0], classic),
                boxed(
                    width,
                    &hint(choices[1], copy::APPROVAL_SESSION_HINT),
                    classic,
                ),
                boxed(
                    width,
                    &hint(choices[2], copy::APPROVAL_FULL_ACCESS_HINT),
                    classic,
                ),
                boxed(width, &hint(choices[3], copy::APPROVAL_DENY_HINT), classic),
                edge(
                    width,
                    false,
                    classic,
                    &keys_text(copy::APPROVAL_KEYS, classic),
                    "",
                ),
            ];
            if id.is_empty() {
                rows.insert(1, boxed(width, "  call_1", classic));
            }
            rows
        };
        let round = [
            "  y  Allow once",
            "▸ a  Allow for this session",
            "  f  Switch to full access",
            "  n  Deny",
        ];
        for width in [80, 60] {
            let mut app = panel_app(FrameStyle::Round, Tones::TrueColor, width, "a");
            assert_eq!(
                panel_rows(&mut app, width),
                expected(usize::from(width), false, true, round),
                "{width} columns"
            );
        }
        // Too narrow for the hints and for the title in the edge: the labels
        // stand alone, and the title wraps whole inside the frame.
        let mut app = panel_app(FrameStyle::Round, Tones::TrueColor, 40, "a");
        assert_eq!(
            panel_rows(&mut app, 40),
            [
                "  ╭──────────────────────────────────╮",
                "  │ ◆ bash wants to run outside the  │",
                "  │   sandbox  call_1                │",
                "  │   $ touch ~/.cache/tool/stamp    │",
                "  │   “The build cache lives outside │",
                "  │   the workspace.”                │",
                "  │   Arguments:                     │",
                "  │   timeout: 30                    │",
                "  │   y  Allow once                  │",
                "  │ ▸ a  Allow for this session      │",
                "  │   f  Switch to full access       │",
                "  │   n  Deny                        │",
                "  ╰─ ↑↓ · Enter select · Esc cancel ─╯",
            ]
        );
        let classic = [
            "  y  Allow once",
            "> a  Allow for this session",
            "  f  Switch to full access",
            "  n  Deny",
        ];
        let mut app = panel_app(FrameStyle::Classic, Tones::None, 80, "a");
        assert_eq!(panel_rows(&mut app, 80), expected(80, true, true, classic));
    }

    #[test]
    fn a_deny_note_takes_the_answers_rows_and_keeps_the_panels_height() {
        for frame in [FrameStyle::Round, FrameStyle::Classic] {
            let classic = frame == FrameStyle::Classic;
            let mut app = panel_app(frame, Tones::None, 80, "");
            let height = panel_rows(&mut app, 80).len();
            let mut app = panel_app(frame, Tones::None, 80, "nuse the cache");
            let rows = panel_rows(&mut app, 80);
            assert_eq!(rows.len(), height);
            let label = sheet_words(copy::APPROVAL_NOTE, classic);
            assert_eq!(rows[5], boxed(80, &label, classic));
            assert_eq!(rows[6], boxed(80, "> use the cache", classic));
            assert_eq!(rows[7], boxed(80, "", classic));
            assert_eq!(rows[8], boxed(80, "", classic));
            let keys = keys_text(copy::APPROVAL_NOTE_KEYS, classic);
            assert_eq!(rows[9], edge(80, false, classic, &keys, ""));
        }
        // A note longer than its row shows its end, where the caret is.
        let long = format!("n{}end", "x".repeat(100));
        let mut app = panel_app(FrameStyle::Round, Tones::None, 60, &long);
        let (rows, _) = draw(&mut app, 60, 20);
        let note = row_index(&rows, "xxxend");
        let cells = row_cells(&mut app, 60, u16::try_from(note).unwrap());
        assert!(
            style_at(&cells, "end", 3)
                .add_modifier
                .contains(Modifier::REVERSED),
            "{}",
            rows[note]
        );
    }

    /// The cells of row `y` of a `width` by 20 screen, the reset colour
    /// read as none.
    fn row_cells(app: &mut State, width: u16, y: u16) -> Vec<(String, Style)> {
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        terminal.draw(|f| render(app, f)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..width)
            .map(|x| &buffer[(x, y)])
            .filter(|cell| !cell.symbol().is_empty())
            .map(|cell| {
                let mut style = cell.style();
                style.fg = style.fg.filter(|&fg| fg != Color::Reset);
                style.bg = style.bg.filter(|&bg| bg != Color::Reset);
                (cell.symbol().to_owned(), style)
            })
            .collect()
    }

    // Bake: the panel's colours under each colour level: the title's mark in
    // the waiting yellow and its words bold, the chosen answer in the accent
    // a list's selection has, the command in the code colour of Markdown
    // answers, the justification dim and italic, the frame, keys, and hints
    // dim. Under NO_COLOR only the modifiers stay.
    #[test]
    fn the_approval_panel_colours_follow_the_palette_under_every_level() {
        let rgb = |r, g, b| Some(Color::Rgb(r, g, b));
        for (tones, notice, code, accent) in [
            (
                Tones::TrueColor,
                rgb(0xfa, 0xcc, 0x15),
                rgb(0xc4, 0xb5, 0xfd),
                Some(Color::Cyan),
            ),
            (
                Tones::Ansi,
                Some(Color::Yellow),
                Some(Color::Magenta),
                Some(Color::Cyan),
            ),
            (Tones::None, None, None, None),
        ] {
            let mut app = panel_app(FrameStyle::Round, tones, 80, "a");
            let (rows, _) = draw(&mut app, 80, 20);
            let title = u16::try_from(row_index(&rows, "bash wants to")).unwrap();
            let plain = Modifier::empty();
            for (row, needle, fg, modifiers) in [
                (0, "╭", None, Modifier::DIM),
                (0, "◆", notice, plain),
                (0, "bash wants", None, Modifier::BOLD),
                (0, "call_1", None, Modifier::DIM),
                (1, "$ touch", code, plain),
                (2, "“The", None, Modifier::DIM | Modifier::ITALIC),
                (3, "Arguments:", None, Modifier::DIM),
                (4, "timeout", None, plain),
                (5, "y ", None, Modifier::DIM),
                (5, "Allow once", None, plain),
                (6, "▸", accent, Modifier::BOLD),
                (6, "a ", accent, Modifier::BOLD),
                (6, "Allow for", accent, Modifier::BOLD),
                (6, "same tool", None, Modifier::DIM),
                (9, "↑↓", None, Modifier::DIM),
            ] {
                let style = style_at(&row_cells(&mut app, 80, title + row), needle, 0);
                assert_eq!(
                    (style.fg, style.add_modifier),
                    (fg, modifiers),
                    "{tones:?} {needle}"
                );
            }
        }
    }

    // Bake: a hook's `ask` has no access or justification: the title says
    // the tool needs confirmation, the hook's reason stands in the detail,
    // and only allow once and deny are offered.
    #[test]
    fn a_hooks_ask_shows_its_reason_and_offers_once_and_deny() {
        let mut app = State::live(FrameStyle::Round, Tones::None, Vec::new());
        update(
            &mut app,
            Msg::Runtime(crate::runtime::RuntimeUpdate::Approvals(vec![
                crate::runtime::Approval {
                    generation: 2,
                    tool: "write".into(),
                    call_id: "call_9".into(),
                    reason: "PreToolUse hook asks: writes to the release notes".into(),
                    target: Some("NOTES.md".into()),
                    arguments: "content: hi".into(),
                    ..Default::default()
                },
            ])),
        );
        let (rows, _) = draw(&mut app, 80, 20);
        assert_eq!(
            sheet_lines(&rows),
            [
                edge(
                    80,
                    true,
                    false,
                    "◆ write needs your confirmation  call_9",
                    ""
                ),
                boxed(80, "  NOTES.md", false),
                boxed(
                    80,
                    "  PreToolUse hook asks: writes to the release notes",
                    false
                ),
                boxed(80, "  Arguments:", false),
                boxed(80, "  content: hi", false),
                boxed(80, "  y  Allow once", false),
                boxed(
                    80,
                    &format!("  n  Deny{:<6}  {}", "", copy::APPROVAL_DENY_HINT),
                    false
                ),
                edge(80, false, false, &preparing(), ""),
            ]
        );
    }

    #[test]
    fn the_approval_panel_shows_the_call_its_reason_and_arguments_without_escapes() {
        let mut app = asking(
            "escalate sandbox to danger-full-access: \x1b]52;c;aGk=\x07fetch",
            "command: curl -fsS https://example.com",
        );
        let (rows, _) = draw(&mut app, 80, 24);
        let screen = rows.join("\n");
        assert!(
            !screen.contains('\x1b') && !screen.contains('\x07'),
            "{screen}"
        );
        assert!(
            screen.contains("◆ bash[31m needs your confirmation  call-4"),
            "{screen}"
        );
        assert!(screen.contains("escalate sandbox to danger-full-access: ]52;c;aGk=fetch"));
        assert!(screen.contains("Arguments:"));
        assert!(screen.contains("command: curl -fsS https://example.com"));
        // Not armed yet: no key but Esc is offered.
        assert!(screen.contains(&preparing()), "{screen}");
        assert!(
            !screen.contains(&keys_text(copy::APPROVAL_KEYS, false)),
            "{screen}"
        );
        // The draft stays, dimmed, below the panel.
        assert!(screen.contains("❯ d"), "{screen}");
        assert_eq!(app.approval_drawn(), Some(1), "a new showing");
        // The preparing frame counts as shown; once armed, the keys show.
        update(&mut app, Msg::ApprovalArmed(1));
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(
            rows.join("\n")
                .contains(&keys_text(copy::APPROVAL_KEYS, false))
        );
        assert_eq!(app.approval_drawn(), None, "still the same showing");
        app.draft = crate::editor::Draft::default();
        update(
            &mut app,
            Msg::Runtime(crate::runtime::RuntimeUpdate::TurnStarted {
                seed: "approval".into(),
            }),
        );
        let (rows, _) = draw(&mut app, 80, 24);
        let screen = rows.join("\n");
        assert!(screen.contains("Approval pending"));
        assert!(screen.contains(copy::HINT_APPROVAL));
        assert!(!screen.contains("Enter steers") && !screen.contains(copy::HINT_INTERRUPT));
    }

    #[test]
    fn an_approval_a_script_asked_for_names_its_codemode_call() {
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        let approval = |parent: &str| crate::runtime::Approval {
            generation: 1,
            tool: "bash".into(),
            call_id: format!("{parent}/2"),
            parent_call_id: Some(parent.into()),
            reason: "escalate sandbox to danger-full-access: needs the network".into(),
            arguments: "command: curl -fsS https://example.com".into(),
            ..Default::default()
        };
        update(
            &mut app,
            Msg::Runtime(crate::runtime::RuntimeUpdate::Approvals(vec![approval(
                "call_1",
            )])),
        );
        let (rows, _) = draw(&mut app, 80, 24);
        let screen = rows.join("\n");
        assert!(
            screen.contains("◆ bash needs your confirmation  call_1/2  from codemode call_1"),
            "{screen}"
        );
        // A long id is cut, since the call's own id holds all of it.
        update(
            &mut app,
            Msg::Runtime(crate::runtime::RuntimeUpdate::Approvals(vec![approval(
                "call_abcdefghijklmnop",
            )])),
        );
        let (rows, _) = draw(&mut app, 100, 24);
        let screen = rows.join("\n");
        assert!(
            screen.contains("call_abcdefghijklmnop/2  from codemode call_abcdef…"),
            "{screen}"
        );
        // A provider's 30-character id stays whole at 80 columns, on a row of
        // its own under the title, and a queue leaves both where they are.
        let id = "toolu_01abcdefghijklmnopqrstuv";
        assert_eq!(id.chars().count(), 30);
        let shown = |app: &mut State, queue: Vec<crate::runtime::Approval>, width| {
            update(
                app,
                Msg::Runtime(crate::runtime::RuntimeUpdate::Approvals(queue)),
            );
            sheet_lines(&draw(app, width, 24).0)
        };
        let alone = shown(&mut app, vec![approval(id)], 80);
        let queued = shown(&mut app, vec![approval(id), approval("call_2")], 80);
        assert_eq!(
            queued[0],
            edge(80, true, false, "◆ bash needs your confirmation", "1/2")
        );
        assert_eq!(
            queued[1],
            boxed(80, &format!("  {id}/2  from codemode toolu_01abc…"), false)
        );
        assert_eq!(alone[1..], queued[1..]);
        // Where the id fits after the title it stays there.
        let mut queue = vec![approval(id), approval("call_2")];
        queue[0].parent_call_id = None;
        let queued = shown(&mut app, queue, 100);
        assert!(
            queued[0].contains(&format!("needs your confirmation  {id}/2 ─"))
                && queued[0].ends_with("─ 1/2 ─╮"),
            "{}",
            queued[0]
        );
    }

    #[test]
    fn a_long_detail_scrolls_on_a_narrow_terminal_and_a_short_one_does_not_arm() {
        let content: Vec<String> = (1..=40).map(|n| format!("  line {n}")).collect();
        let arguments = format!("path: notes.txt\ncontent:\n{}", content.join("\n"));
        let mut app = asking(&"needs it ".repeat(20), &arguments);
        let (rows, _) = draw(&mut app, 40, 30);
        let screen = rows.join("\n");
        // Seven detail rows, then where they are in the whole.
        assert!(screen.contains("1-7/"), "{screen}");
        assert_eq!(app.approval_drawn(), Some(1));
        // Paging reaches the last line, and no further.
        for _ in 0..20 {
            update(&mut app, Msg::Key(KeyInput::plain(Key::PageDown)));
        }
        let (rows, _) = draw(&mut app, 40, 30);
        let screen = rows.join("\n");
        assert!(screen.contains("line 40"), "{screen}");
        let total = approval_detail(&app, 30).len();
        assert_eq!(app.approval_scroll, total - 7);
        assert_eq!(app.approval_drawn(), None, "still the same showing");
        // Title, answers, and keys alone, without a detail row, are not
        // shown whole.
        let mut short = asking("why", "command: x");
        let (rows, _) = draw(&mut short, 80, 2);
        assert!(rows.join("\n").contains("needs your confirmation"));
        assert_eq!(short.approval_drawn(), None);
        // Six rows: the draft's first row, then title, one detail row, two
        // answers, and keys.
        let (_, _) = draw(&mut short, 80, 5);
        assert_eq!(short.approval_drawn(), None);
        let (_, _) = draw(&mut short, 80, 6);
        assert_eq!(short.approval_drawn(), Some(1));
    }

    fn running_shell(id: &str, command: &str, seconds: u64) -> crate::jobs::BackgroundJob {
        crate::jobs::BackgroundJob {
            id: id.into(),
            command: command.into(),
            state: crate::jobs::JobState::Running,
            elapsed: Duration::from_secs(seconds),
            output: String::new(),
            omitted_bytes: 0,
        }
    }

    // The tasks' row sits under the composer box while the runtime reports
    // a shell, and the list and a shell open in the tray under it with
    // their keys on the bar.
    #[test]
    fn background_shells_draw_under_the_box_and_in_the_body() {
        use crate::runtime::RuntimeUpdate;
        use crate::state::{Msg, update};
        let mut app = State::live(FrameStyle::Round, Tones::None, Vec::new());
        let (rows, _) = draw(&mut app, 60, 12);
        assert!(!rows.iter().any(|row| row.contains("Tasks")), "{rows:#?}");
        let mut job = running_shell("bash-1", "bun run build", 72);
        job.output = "compiling\nerror: boom\n".into();
        update(&mut app, Msg::Runtime(RuntimeUpdate::Jobs(vec![job])));
        let (rows, _) = draw(&mut app, 60, 12);
        let standing = &rows[rows.len() - 2];
        assert_eq!(
            standing, "  Tasks  1 running │ ● bash-1  bun run bu…  1m 12s  Ctrl+G  ",
            "{rows:#?}"
        );
        assert!(
            rows[rows.len() - 3].contains('╰'),
            "the row is under the box: {rows:#?}"
        );
        assert_eq!(rows[rows.len() - 1].trim_end(), "  ◆ no model", "{rows:#?}");
        update(&mut app, Msg::Key(KeyInput::plain(Key::Down)));
        let (rows, _) = draw(&mut app, 60, 12);
        assert!(
            rows.iter()
                .any(|row| row.contains("▸ ● bash-1  bun run build")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.starts_with("  Shells 1 · they stop when Bake exits")),
            "{rows:#?}"
        );
        // The selected shell's newest line of output, dim, under it.
        assert!(
            rows.iter().any(|row| row.trim_end() == "    error: boom"),
            "{rows:#?}"
        );
        assert!(!rows.iter().any(|row| row.contains("Ctrl+G")), "{rows:#?}");
        update(&mut app, Msg::Key(KeyInput::plain(Key::Enter)));
        let (rows, _) = draw(&mut app, 60, 14);
        assert!(
            rows.iter().any(|row| row.contains("$ bun run build")),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("error: boom")),
            "{rows:#?}"
        );
        // The bar names where the view is, with its keys, which no status
        // crowds; they give way whole on a bar too narrow for them.
        assert!(
            rows.iter()
                .any(|row| row
                    .starts_with("  Tasks / bash-1  ↑↓ PgUp/PgDn scroll · x stop · Esc back")),
            "{rows:#?}"
        );
        let (rows, _) = draw(&mut app, 40, 14);
        assert!(
            rows.iter().any(|row| row.trim_end() == "  Tasks / bash-1"),
            "{rows:#?}"
        );
        // The status line stays last under the open shell.
        assert_eq!(rows[13].trim_end(), "  ◆ no model", "{rows:#?}");
    }

    // Bake: the tasks list opens under the input bar and leaves the
    // transcript where it was, at every size: no body row the transcript
    // drew goes blank, the list starts right under the standing row, and on
    // a short terminal the selected shell stays in view.
    #[test]
    fn the_shells_list_opens_under_the_input_and_keeps_the_transcript() {
        use crate::runtime::RuntimeUpdate;
        use crate::state::{Msg, update};
        let rows: Vec<transcript::Row> = (1..=40)
            .map(|n| transcript::Row::Answer(format!("answer line {n}")))
            .collect();
        let jobs: Vec<_> = (1..=12)
            .map(|n| running_shell(&format!("bash-{n}"), &format!("sleep {n}"), n))
            .collect();
        for (width, height) in [(80, 40), (80, 24), (60, 16), (40, 12), (100, 30)] {
            let mut app = State::live(FrameStyle::Round, Tones::None, rows.clone());
            update(&mut app, Msg::Runtime(RuntimeUpdate::Jobs(jobs.clone())));
            let (before, _) = draw(&mut app, width, height);
            update(&mut app, Msg::Key(KeyInput::plain(Key::Down)));
            let (open, _) = draw(&mut app, width, height);
            let size = format!("{width}x{height}");
            assert!(
                open.iter().any(|row| row.contains("answer line 40")),
                "{size}: the newest transcript line is gone: {open:#?}"
            );
            let edge = open
                .iter()
                .position(|row| row.contains('╰'))
                .unwrap_or_else(|| panic!("{size}: no box: {open:#?}"));
            let list = open
                .iter()
                .position(|row| row.starts_with("  Shells"))
                .unwrap_or_else(|| panic!("{size}: no list: {open:#?}"));
            assert_eq!(list, edge + 2, "{size}: under the standing row: {open:#?}");
            assert!(
                open[list..].iter().any(|row| row.contains("▸ ● bash-12")),
                "{size}: the selection is in the tray: {open:#?}"
            );
            // The rows above the transcript's last line hold transcript
            // text, as before the list opened, not blanks.
            let newest = open
                .iter()
                .position(|row| row.contains("answer line 40"))
                .unwrap_or(0);
            let shown = open[..newest]
                .iter()
                .filter(|row| row.contains("answer line"))
                .count();
            assert!(
                shown + 1 >= newest.saturating_sub(1).min(3),
                "{size}: blank rows over the controls: {open:#?}"
            );
            assert!(before.iter().any(|row| row.contains("answer line 40")));
            // The standing row counts what the tray leaves out, at every
            // width, giving way to the count; the 13 list rows fit only a
            // tray of 13.
            let short = sheet_body_cap(height) < 13;
            assert_eq!(
                open[edge + 1].contains(copy::BELOW),
                short,
                "{size}: {}",
                open[edge + 1]
            );
            // The oldest shell is last; stepping to it keeps it in view.
            for _ in 0..11 {
                update(&mut app, Msg::Key(KeyInput::plain(Key::Down)));
            }
            let (open, _) = draw(&mut app, width, height);
            assert!(
                open[edge + 1..]
                    .iter()
                    .any(|row| row.contains("▸ ● bash-1 ")),
                "{size}: the selection scrolled out: {open:#?}"
            );
            // The count is of tasks: the group's label scrolling out of
            // view leaves no task out.
            let listed = open[edge + 2..]
                .iter()
                .filter(|row| row.trim_start_matches(['▸', '●', ' ']).starts_with("bash-"))
                .count();
            assert_eq!(
                open[edge + 1].contains(&format!("+{} {}", 12 - listed, copy::ABOVE)),
                listed < 12,
                "{size}: {}",
                open[edge + 1]
            );
            for row in &open {
                assert_eq!(row.chars().count(), usize::from(width), "{size}");
            }
            // Esc closes the tray; the transcript takes its rows again.
            update(&mut app, Msg::Key(KeyInput::plain(Key::Esc)));
            let (closed, _) = draw(&mut app, width, height);
            assert!(
                !closed.iter().any(|row| row.starts_with("  Shells")),
                "{size}: {closed:#?}"
            );
            assert_eq!(closed.last(), before.last(), "{size}");
        }
    }

    // Bake: one standing row says what is in flight, across both kinds:
    // how many run, how many failed or finished, and the one running task
    // with what it does and its time. Narrower, it gives up its parts one
    // at a time, the least needed first, and never cuts a count.
    #[test]
    fn the_standing_row_gives_way_part_by_part() {
        use crate::agents::{Agent, AgentState, Ended};
        use crate::runtime::RuntimeUpdate;
        use crate::state::{Msg, update};
        let mut app = State::live(FrameStyle::Round, Tones::None, Vec::new());
        let child = |id: &str, state| Agent {
            id: id.into(),
            name: format!("Child {id}"),
            state,
            route: Some("faux/faux-2".into()),
            detail: Some("Counted 12 files.".into()),
            elapsed: None,
            file: Some(format!("/s/subagents/{id}.jsonl")),
        };
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Agents(vec![
                child("c1", AgentState::Working),
                child("c2", AgentState::Idle(Some(Ended::Completed))),
            ])),
        );
        let key = |row: &str, columns: usize| {
            let room = columns - 4 - row.chars().count() - "Ctrl+G".len();
            format!("{row}{}Ctrl+G", " ".repeat(room + 2))
        };
        // A running agent shows its activity; the runtime gave this one no
        // time.
        // The standing row is the one above the status line.
        let (rows, _) = draw(&mut app, 80, 14);
        assert_eq!(
            rows[rows.len() - 2].trim_end(),
            key(
                "  Tasks  1 running · 1 done │ ● Child c1  Counted 12 files.",
                80
            ),
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Agents(vec![child(
                "c2",
                AgentState::Idle(Some(Ended::Completed)),
            )])),
        );
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Jobs(vec![running_shell(
                "bash-1",
                "bun run build --release --workspace",
                72,
            )])),
        );
        let mut seen = Vec::new();
        for columns in [160, 120, 80, 64, 60, 59, 48, 40, 30, 20] {
            let (rows, _) = draw(&mut app, columns, 14);
            let row = rows[rows.len() - 2].clone();
            assert_eq!(row.chars().count(), usize::from(columns), "{row}");
            seen.push((columns, row.trim_end().to_owned()));
        }
        let expected = [
            (
                160,
                key(
                    "  Tasks  1 running · 1 done │ ● bash-1  bun run build --release --workspace  1m 12s",
                    160,
                ),
            ),
            (
                120,
                key(
                    "  Tasks  1 running · 1 done │ ● bash-1  bun run build --release --workspace  1m 12s",
                    120,
                ),
            ),
            // The command shrinks first...
            (
                80,
                key(
                    "  Tasks  1 running · 1 done │ ● bash-1  bun run build --relea…  1m 12s",
                    80,
                ),
            ),
            // ...down to FLEX_MIN, then drops whole while keeping all counts...
            (
                64,
                key("  Tasks  1 running · 1 done │ ● bash-1  1m 12s", 64),
            ),
            (
                60,
                key("  Tasks  1 running · 1 done │ ● bash-1  1m 12s", 60),
            ),
            // ...and without the key, which needs 60 columns, the command fits again.
            (
                59,
                "  Tasks  1 running · 1 done │ ● bash-1  bun run…  1m 12s".into(),
            ),
            // Then the counts give up their words, the task its time, and
            // the task goes.
            (48, "  Tasks  1 running · 1 done │ ● bash-1  1m 12s".into()),
            (40, "  Tasks  ● 1  ✓ 1 │ ● bash-1  1m 12s".into()),
            (30, "  Tasks  ● 1  ✓ 1 │ ● bash-1".into()),
            (20, "  Tasks  ● 1  ✓ 1".into()),
        ];
        assert_eq!(seen, expected);
    }

    /// `app` with `agents` working agents and `shells` running shells.
    fn busy(mut app: State, agents: u64, shells: u64) -> State {
        use crate::agents::AgentState;
        use crate::runtime::RuntimeUpdate;
        let agents = (1..=agents)
            .map(|n| {
                let mut agent = crate::tasks::samples::agent(
                    &format!("c{n}"),
                    &format!("Child {n}"),
                    AgentState::Working,
                );
                agent.detail = Some("bash · running the tests".into());
                agent.elapsed = Some(Duration::from_secs(30 + n));
                agent
            })
            .collect();
        let shells = (1..=shells)
            .map(|n| running_shell(&format!("bash-{n}"), "bun run dev", 60 + n))
            .collect();
        update(&mut app, Msg::Runtime(RuntimeUpdate::Agents(agents)));
        update(&mut app, Msg::Runtime(RuntimeUpdate::Jobs(shells)));
        app
    }

    /// The rows from the one under the composer's box to the screen's last.
    fn under_the_box(app: &mut State, width: u16, height: u16) -> Vec<String> {
        let (rows, _) = draw(app, width, height);
        let edge = rows
            .iter()
            .rposition(|row| row.starts_with(['╰', '+']))
            .expect("the box");
        rows[edge + 1..]
            .iter()
            .map(|row| row.trim_end().to_owned())
            .collect()
    }

    // Several running tasks take a row each under the counts, at most
    // three, the rest counted; the open tray lists them itself.
    #[test]
    fn running_tasks_are_listed_under_the_counts_until_the_tray_opens() {
        let live = || State::live(FrameStyle::Round, Tones::None, Vec::new());
        let mut app = busy(live(), 1, 1);
        assert_eq!(
            under_the_box(&mut app, 60, 24),
            [
                "  Tasks  2 running                                  Ctrl+G",
                "  ● bash-1   bun run dev                            1m 01s",
                "  ● Child 1  bash · running the tests                  31s",
                "  ◆ no model",
            ]
        );
        // The clocks go on without a new report.
        update(&mut app, Msg::Tick(Duration::from_secs(5)));
        let later = under_the_box(&mut app, 60, 24);
        assert!(later[1].ends_with("  1m 06s"), "{later:#?}");
        assert!(later[2].ends_with("     36s"), "{later:#?}");
        let mut app = busy(live(), 2, 3);
        let rows = under_the_box(&mut app, 60, 24);
        assert_eq!(rows.len(), 5, "{rows:#?}");
        assert!(
            rows[0].starts_with("  Tasks  5 running  +2 more"),
            "{rows:#?}"
        );
        app.frame = FrameStyle::Classic;
        let rows = under_the_box(&mut app, 60, 24);
        assert!(rows[1].starts_with("  * bash-3  bun run dev"), "{rows:#?}");
        ctrl_g(&mut app);
        let rows = under_the_box(&mut app, 60, 24);
        assert_eq!(rows[0], "  Tasks  5 running", "{rows:#?}");
        assert_eq!(rows[1], "  Agents 2", "{rows:#?}");
    }

    // Short of rows, the running tasks' rows give way one by one before the
    // transcript's minimum, the header counting what they leave out; with
    // none left it names the newest again.
    #[test]
    fn the_running_rows_give_way_on_a_short_terminal() {
        let mut app = busy(
            State::live(FrameStyle::Round, Tones::None, Vec::new()),
            0,
            3,
        );
        let mut at = |height| under_the_box(&mut app, 60, height);
        assert_eq!(at(12).len(), 5);
        let two = at(11);
        assert!(
            two[0].starts_with("  Tasks  3 running  +1 more"),
            "{two:#?}"
        );
        assert!(two[1].starts_with("  ● bash-3 "), "{two:#?}");
        assert_eq!(two.len(), 4);
        let one = at(10);
        assert!(
            one[0].starts_with("  Tasks  3 running  +2 more"),
            "{one:#?}"
        );
        assert_eq!(one.len(), 3);
        let none = at(9);
        assert!(
            none[0].starts_with("  Tasks  3 running │ ● bash-3  bun run dev  1m 03s"),
            "{none:#?}"
        );
        assert_eq!(none.len(), 2);
    }

    // Bake: the crew panel and the tasks speak alike: a bold label, the
    // same words for the counts, one mark for each state, the key at the
    // right, and times that end in one column.
    #[test]
    fn the_crew_and_the_tasks_share_one_vocabulary() {
        use crate::crew::{CrewMember, CrewState};
        use crate::runtime::RuntimeUpdate;
        let mut app = busy(
            State::live(FrameStyle::Round, Tones::None, Vec::new()),
            1,
            1,
        );
        let member = |id, state| CrewMember {
            id,
            name: format!("alpha-{id}"),
            state,
            model: None,
            tool: Some("bash".into()),
            line: Some("running the tests".into()),
            task: "write tests".into(),
            age: Duration::from_secs(65),
        };
        let mut agents = app.agents.clone();
        agents.push(crate::tasks::samples::mixed().remove(0));
        update(&mut app, Msg::Runtime(RuntimeUpdate::Agents(agents)));
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Crew(vec![
                member(1, CrewState::Working),
                member(2, CrewState::Idle),
            ])),
        );
        let (rows, _) = draw(&mut app, 60, 24);
        let crew = row_index(&rows, "  Crew");
        let tasks = row_index(&rows, "  Tasks");
        assert_eq!(
            rows[crew..crew + 3],
            [
                "  Crew  1 running · 1 done                          Ctrl+X  ",
                "  ● alpha-1  bash · running the tests               1m 05s  ",
                "  ✓ alpha-2  running the tests                      1m 05s  ",
            ]
        );
        assert_eq!(
            rows[tasks..tasks + 3],
            [
                "  Tasks  2 running · 1 done                         Ctrl+G  ",
                "  ● bash-1   bun run dev                            1m 01s  ",
                "  ● Child 1  bash · running the tests                  31s  ",
            ]
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        terminal.draw(|f| render(&mut app, f)).unwrap();
        let buffer = terminal.backend().buffer();
        for y in [crew, tasks] {
            assert!(buffer[(2, y as u16)].modifier.contains(Modifier::BOLD));
            assert!(buffer[(52, y as u16)].modifier.contains(Modifier::DIM));
        }
    }

    // Once nothing runs, the row names the task that failed last, until
    // something runs again or the tray opens.
    #[test]
    fn the_standing_row_names_the_last_failure_while_nothing_runs() {
        use crate::jobs::JobState;
        use crate::runtime::RuntimeUpdate;
        let mut app = tasked(State::live(FrameStyle::Round, Tones::None, Vec::new()));
        let agents = app.agents[..2].to_vec();
        let mut jobs = app.jobs.clone();
        jobs[1].state = JobState::Killed(None);
        update(&mut app, Msg::Runtime(RuntimeUpdate::Agents(agents)));
        update(&mut app, Msg::Runtime(RuntimeUpdate::Jobs(jobs.clone())));
        assert!(
            under_the_box(&mut app, 100, 24)[0].starts_with(
                "  Tasks  1 failed · 2 done · 1 stopped │ ✗ Run the tests failed  The request failed."
            ),
            "{:#?}",
            under_the_box(&mut app, 100, 24)
        );
        jobs[1].state = JobState::Completed(Some("exit code: 2".into()));
        update(&mut app, Msg::Runtime(RuntimeUpdate::Jobs(jobs)));
        assert!(
            under_the_box(&mut app, 80, 24)[0]
                .starts_with("  Tasks  2 failed · 2 done │ ✗ bash-2 failed  bun run dev"),
        );
        ctrl_g(&mut app);
        assert_eq!(
            under_the_box(&mut app, 80, 24)[0],
            "  Tasks  2 failed · 2 done"
        );
    }

    // A failed task's count stays longer than the dim ones, in red, as the
    // one that asks for a look; under NO_COLOR it is plain, not dim.
    #[test]
    fn a_failed_count_outlasts_the_dim_counts_and_reads_without_colour() {
        let mut app = tasked(State::live(FrameStyle::Round, Tones::None, Vec::new()));
        let mut terminal = Terminal::new(TestBackend::new(48, 14)).unwrap();
        terminal.draw(|f| render(&mut app, f)).unwrap();
        let (rows, _) = draw(&mut app, 48, 14);
        let y = row_index(&rows, "Tasks  ");
        let row = &rows[y];
        assert!(row.contains("2 running · 1 failed · 2 done"), "{row}");
        let y = y as u16;
        let x = row
            .find("1 failed")
            .map(|byte| row[..byte].chars().count())
            .unwrap() as u16;
        let cell = &terminal.backend().buffer()[(x, y)];
        assert!(!cell.modifier.contains(Modifier::DIM));
        assert_eq!(cell.fg, Color::Reset);
        app.tones = Tones::Ansi;
        terminal.draw(|f| render(&mut app, f)).unwrap();
        assert_eq!(terminal.backend().buffer()[(x, y)].fg, Color::Red);
        // Even at a very narrow width where dim counts drop, the failed count stays.
        let (narrow, _) = draw(&mut app, 14, 14);
        assert!(
            narrow.iter().any(|row| row.trim_end() == "  ● 2  ✗ 1"),
            "{narrow:#?}"
        );
    }

    // A live session's subagents list under Ctrl+G with the shells, and
    // Enter shows one's ledger with the list's keys on the bar.
    #[test]
    fn live_subagents_open_as_a_ledger_from_the_tasks_list() {
        use crate::agents::{Agent, AgentState, Ended};
        use crate::runtime::RuntimeUpdate;
        use crate::state::{Msg, update};
        let mut app = State::live(FrameStyle::Round, Tones::None, Vec::new());
        let child = |id: &str, state| Agent {
            id: id.into(),
            name: format!("Child {id}"),
            state,
            route: Some("faux/faux-2".into()),
            detail: Some("Counted 12 files.".into()),
            elapsed: None,
            file: Some(format!("/s/subagents/{id}.jsonl")),
        };
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Agents(vec![
                child("c1", AgentState::Working),
                child("c2", AgentState::Idle(Some(Ended::Completed))),
            ])),
        );
        ctrl_g(&mut app);
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(
            rows.iter().any(|row| row.contains(copy::TASKS_LIST_KEYS)),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("▸ ● Child c1")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("Counted 12 files.") && row.trim_end().ends_with("done")),
            "{rows:#?}"
        );
        update(&mut app, Msg::Key(KeyInput::plain(Key::Down)));
        update(&mut app, Msg::Key(KeyInput::plain(Key::Enter)));
        let (rows, _) = draw(&mut app, 80, 24);
        for expected in [
            "Tasks / Child c2  Esc back",
            "  ✓ Child c2",
            "Model   faux/faux-2",
            "State   done · idle",
            "File    /s/subagents/c2.jsonl",
            "Last    Counted 12 files.",
        ] {
            assert!(
                rows.iter().any(|row| row.contains(expected)),
                "{expected}: {rows:#?}"
            );
        }
    }

    // Untrusted names, commands, and output reach the screen with their
    // escape sequences and control characters taken out, on the standing
    // row, in the list, on the bar, and in a shell's view.
    #[test]
    fn untrusted_task_text_never_reaches_the_terminal_raw() {
        use crate::agents::{Agent, AgentState};
        use crate::runtime::RuntimeUpdate;
        use crate::state::{Msg, update};
        let mut app = State::live(FrameStyle::Round, Tones::None, Vec::new());
        let mut job = running_shell("bash-1", "echo \x1b[31mred\x1b[0m\x07\r\nrm", 3);
        job.output = "\x1b]0;title\x07ok\x1b[2J\r\n".into();
        update(&mut app, Msg::Runtime(RuntimeUpdate::Jobs(vec![job])));
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Agents(vec![Agent {
                id: "a\x1b[2Jb".into(),
                name: "Evil\x1b[31m\x08 name\x00".into(),
                state: AgentState::Working,
                route: Some("x\ty".into()),
                detail: None,
                elapsed: None,
                file: None,
            }])),
        );
        let clean = |rows: &[String]| {
            for row in rows {
                assert!(!row.chars().any(|c| c.is_control()), "{row:?}");
            }
        };
        let (rows, _) = draw(&mut app, 80, 24);
        clean(&rows);
        ctrl_g(&mut app);
        let (rows, _) = draw(&mut app, 80, 24);
        clean(&rows);
        assert!(
            rows.iter().any(|row| row.contains("Evil name")),
            "{rows:#?}"
        );
        update(&mut app, Msg::Key(KeyInput::plain(Key::Enter)));
        let (rows, _) = draw(&mut app, 80, 24);
        clean(&rows);
        update(&mut app, Msg::Key(KeyInput::plain(Key::Esc)));
        update(&mut app, Msg::Key(KeyInput::plain(Key::Down)));
        update(&mut app, Msg::Key(KeyInput::plain(Key::Enter)));
        let (rows, _) = draw(&mut app, 80, 24);
        clean(&rows);
        assert!(rows.iter().any(|row| row.contains("ok")), "{rows:#?}");
    }

    // Bake: the sign-in's fields put their step at the title's right, the
    // hint under the field, a placeholder in the empty key field, and what
    // Enter does in the keys; once answered, the address stays shown, the
    // key stays masked, and the footer says what the answer waits on.
    #[test]
    fn a_field_shows_its_step_hint_placeholder_action_and_work() {
        use crate::dialog::{DialogKind, DialogRequest, FieldDialog};
        use crate::runtime::RuntimeUpdate;
        let open = |secret: bool, initial: &str| {
            let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
            update(
                &mut app,
                Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                    id: 1 + u64::from(secret),
                    kind: DialogKind::Field(Box::new(FieldDialog {
                        title: "Sign in · CLIProxyAPI".into(),
                        prompt: if secret { "API key" } else { "Base URL" }.into(),
                        secret,
                        initial: initial.into(),
                        error: secret.then(|| "The proxy refused the key".into()),
                        hint: Some("Where the key is kept".into()),
                        step: Some((1 + usize::from(secret), 2)),
                        placeholder: secret.then(|| "Paste the key".into()),
                        action: secret.then(|| "sign in".into()),
                        working: secret.then(|| "Checking the key".into()),
                    })),
                }))),
            );
            let _ = draw(&mut app, 80, 24);
            if let Some(token) = app.approval_drawn() {
                update(&mut app, Msg::ApprovalArmed(token));
            }
            app
        };
        let row = |rows: &[String], text: &str| {
            rows.iter()
                .position(|r| r.contains(text))
                .unwrap_or_else(|| panic!("{text}: {rows:#?}"))
        };

        let mut app = open(false, "http://127.0.0.1:8317");
        let (rows, _) = draw(&mut app, 80, 24);
        let title = row(&rows, "Sign in · CLIProxyAPI");
        assert!(rows[title].trim_end().ends_with("─ Step 1 of 2 ─╮"));
        assert_eq!(row(&rows, "Base URL"), title + 1);
        assert_eq!(row(&rows, "> http://127.0.0.1:8317"), title + 2);
        assert_eq!(row(&rows, "Where the key is kept"), title + 3);
        assert_eq!(
            row(&rows, "Enter continue · ^U clear · Esc cancel"),
            title + 4
        );
        key(&mut app, Key::Enter);
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(
            rows.iter().any(|r| r.contains("> http://127.0.0.1:8317")),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|r| r.contains(copy::DIALOG_WAITING)),
            "{rows:#?}"
        );

        let mut app = open(true, "");
        let (rows, _) = draw(&mut app, 80, 24);
        let title = row(&rows, "Step 2 of 2");
        assert_eq!(row(&rows, "Paste the key"), title + 2);
        assert_eq!(row(&rows, "The proxy refused the key"), title + 3);
        assert_eq!(row(&rows, "Where the key is kept"), title + 4);
        assert_eq!(
            row(&rows, "Enter sign in · ^U clear · Esc cancel"),
            title + 5
        );
        update(&mut app, Msg::Paste("sk-fake".into()));
        let (rows, _) = draw(&mut app, 80, 24);
        assert!(
            !rows.iter().any(|r| r.contains("Paste the key")),
            "{rows:#?}"
        );
        key(&mut app, Key::Enter);
        let (rows, _) = draw(&mut app, 80, 24);
        let screen = rows.join("\n");
        assert!(screen.contains("> •••••••"), "{screen}");
        assert!(!screen.contains("sk-fake"), "{screen}");
        assert!(screen.contains("Checking the key · Esc cancel"), "{screen}");
        // Where the title and the step do not both fit in the edge, the title
        // takes a row and the step keeps the edge.
        let (rows, _) = draw(&mut app, 30, 24);
        let title = row(&rows, "│ Sign in · CLIProxyAPI");
        assert!(
            rows[title - 1].trim_end().ends_with("─ Step 2 of 2 ─╮"),
            "{rows:#?}"
        );
    }

    fn open_question(app: &mut State, q: crate::dialog::QuestionDialog) {
        use crate::dialog::{DialogKind, DialogRequest};
        use crate::runtime::RuntimeUpdate;
        update(
            app,
            Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                id: 1,
                kind: DialogKind::Question(Box::new(q)),
            }))),
        );
    }

    fn sheet_lines(rows: &[String]) -> Vec<String> {
        let start = rows
            .iter()
            .position(|r| r.contains('╭') || r.contains('+'))
            .expect("sheet top border");
        let end = rows[start..]
            .iter()
            .position(|r| {
                r.contains('╰')
                    || (r.contains('+') && rows[start..].iter().position(|x| x == r) != Some(0))
            })
            .map(|i| start + i)
            .expect("sheet bottom border");
        rows[start..=end]
            .iter()
            .map(|r| r.trim_end().to_owned())
            .collect()
    }

    #[test]
    fn question_single_select_expected_output_wide_and_narrow() {
        use crate::dialog::{QuestionChoice, QuestionDialog};
        let opt = |label: &str, desc: &str| QuestionChoice {
            value: label.into(),
            label: label.into(),
            description: (!desc.is_empty()).then(|| desc.into()),
        };
        let q = QuestionDialog {
            header: "Auth method".into(),
            from: None,
            progress: None,
            question: "Which authentication method should the service use for API clients?".into(),
            options: vec![
                opt("OAuth 2.0", "Browser login with refresh tokens and PKCE"),
                opt("API key", "Static bearer token stored in ~/.bake/auth.json"),
                opt(
                    "mTLS certificate",
                    "Client certificate pair signed by internal CA",
                ),
                opt("None", "Local unauthenticated development endpoint"),
            ],
            multi_select: false,
            ticked: Vec::new(),
            selected: None,
        };

        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_question(&mut app, q.clone());
        arm(&mut app, 100, 30);
        let (rows, _) = draw(&mut app, 100, 30);
        assert_eq!(
            sheet_lines(&rows),
            vec![
                "  ╭─ Auth method ────────────────────────────────────────────────────────────────────────────────╮",
                "  │ Which authentication method should the service use for API clients?                          │",
                "  │                                                                                              │",
                "  │ ▸ 1. OAuth 2.0         Browser login with refresh tokens and PKCE                            │",
                "  │   2. API key           Static bearer token stored in ~/.bake/auth.json                       │",
                "  │   3. mTLS certificate  Client certificate pair signed by internal CA                         │",
                "  │   4. None              Local unauthenticated development endpoint                            │",
                "  │ ──────────────────────────────────────────────────────────────────────────────────────────── │",
                "  │   Other: type an answer…                                                                     │",
                "  ╰─ ↑↓ move · Enter/1-9 select · Esc decline ───────────────────────────────────────────────────╯",
            ]
        );

        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_question(&mut app, q);
        arm(&mut app, 60, 24);
        let (rows, _) = draw(&mut app, 60, 24);
        assert_eq!(
            sheet_lines(&rows),
            vec![
                "  ╭─ Auth method ────────────────────────────────────────╮",
                "  │ Which authentication method should the service use   │",
                "  │ for API clients?                                     │",
                "  │                                                      │",
                "  │ ▸ 1. OAuth 2.0                                       │",
                "  │      Browser login with refresh tokens and PKCE      │",
                "  │   2. API key                                         │",
                "  │      Static bearer token stored in ~/.bake/auth.json │",
                "  │   3. mTLS certificate                                │",
                "  │      Client certificate pair signed by internal CA   │",
                "  │   4. None                                            │",
                "  │      Local unauthenticated development endpoint      │",
                "  │ ──────────────────────────────────────────────────── │",
                "  │   Other: type an answer…                             │",
                "  ╰─ ↑↓ move · Enter/1-9 select · Esc decline ───────────╯",
            ]
        );
    }

    #[test]
    fn question_multi_select_expected_output_wide_and_narrow() {
        use crate::dialog::{QuestionChoice, QuestionDialog};
        let opt = |label: &str, desc: &str| QuestionChoice {
            value: label.into(),
            label: label.into(),
            description: (!desc.is_empty()).then(|| desc.into()),
        };
        let q = QuestionDialog {
            header: "Checks".into(),
            from: None,
            progress: None,
            question: "Which checks should run before tagging the release?".into(),
            options: vec![
                opt("Format", "Run cargo fmt --check across the workspace"),
                opt("Clippy", "Deny all warnings on every target"),
                opt("Tests", "Execute unit and integration test suites"),
                opt("Fuzz", "Run short parser fuzz smoke pass"),
            ],
            multi_select: true,
            ticked: vec![true, false, true, false],
            selected: Some(2),
        };

        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_question(&mut app, q.clone());
        arm(&mut app, 100, 30);
        let (rows, _) = draw(&mut app, 100, 30);
        assert_eq!(
            sheet_lines(&rows),
            vec![
                "  ╭─ Checks ─────────────────────────────────────────────────────────────────────────────────────╮",
                "  │ Which checks should run before tagging the release?                                          │",
                "  │                                                                                              │",
                "  │   1. [x] Format  Run cargo fmt --check across the workspace                                  │",
                "  │   2. [ ] Clippy  Deny all warnings on every target                                           │",
                "  │ ▸ 3. [x] Tests   Execute unit and integration test suites                                    │",
                "  │   4. [ ] Fuzz    Run short parser fuzz smoke pass                                            │",
                "  │ ──────────────────────────────────────────────────────────────────────────────────────────── │",
                "  │   Other: type an answer…                                                                     │",
                "  │   Done (2 chosen)                                                                            │",
                "  ╰─ ↑↓ move · Enter submit · Space/1-9 toggle · Esc decline ────────────────────────────────────╯",
            ]
        );

        // Pressing '2' toggles Clippy on and updates the Done count live.
        key(&mut app, Key::Char('2'));
        let (rows, _) = draw(&mut app, 100, 30);
        let screen = rows.join("\n");
        assert!(screen.contains("▸ 2. [x] Clippy"), "{screen}");
        assert!(screen.contains("Done (3 chosen)"), "{screen}");

        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_question(&mut app, q);
        arm(&mut app, 60, 24);
        let (rows, _) = draw(&mut app, 60, 24);
        assert_eq!(
            sheet_lines(&rows),
            vec![
                "  ╭─ Checks ─────────────────────────────────────────────╮",
                "  │ Which checks should run before tagging the release?  │",
                "  │                                                      │",
                "  │   1. [x] Format                                      │",
                "  │          Run cargo fmt --check across the workspace  │",
                "  │   2. [ ] Clippy                                      │",
                "  │          Deny all warnings on every target           │",
                "  │ ▸ 3. [x] Tests                                       │",
                "  │          Execute unit and integration test suites    │",
                "  │   4. [ ] Fuzz                                        │",
                "  │          Run short parser fuzz smoke pass            │",
                "  │ ──────────────────────────────────────────────────── │",
                "  │   Other: type an answer…                             │",
                "  │   Done (2 chosen)                                    │",
                "  ╰─ ↑↓ · Enter submit · Space/1-9 toggle · Esc decline ─╯",
            ]
        );
    }

    #[test]
    fn question_multi_question_forwarded_and_field_form_expected_output() {
        use crate::dialog::{
            DialogKind, DialogRequest, FieldDialog, QuestionChoice, QuestionDialog,
        };
        use crate::runtime::RuntimeUpdate;
        let opt = |label: &str, desc: &str| QuestionChoice {
            value: label.into(),
            label: label.into(),
            description: (!desc.is_empty()).then(|| desc.into()),
        };
        let q = QuestionDialog {
            header: "Migration".into(),
            from: Some("alpha-1".into()),
            progress: Some((2, 3)),
            question: "The sessions table has 4.2M rows and an active foreign key from events. How should we roll out the column rename without dropping in-flight writes or blocking readers?".into(),
            options: vec![
                opt(
                    "Online",
                    "Dual-write to old and new tables, backfill in batches, then cut over",
                ),
                opt(
                    "Maintenance window",
                    "Take brief write lock and migrate in a single transaction",
                ),
                opt("Skip for now", "Keep legacy schema until the next release"),
            ],
            multi_select: false,
            ticked: Vec::new(),
            selected: None,
        };

        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_question(&mut app, q.clone());
        arm(&mut app, 100, 30);
        let (rows, _) = draw(&mut app, 100, 30);
        assert_eq!(
            sheet_lines(&rows),
            vec![
                "  ╭─ Migration · alpha-1 asks ───────────────────────────────────────────────── Question 2 of 3 ─╮",
                "  │ The sessions table has 4.2M rows and an active foreign key from events. How should we roll   │",
                "  │ out the column rename without dropping in-flight writes or blocking readers?                 │",
                "  │                                                                                              │",
                "  │ ▸ 1. Online                                                                                  │",
                "  │      Dual-write to old and new tables, backfill in batches, then cut over                    │",
                "  │   2. Maintenance window                                                                      │",
                "  │      Take brief write lock and migrate in a single transaction                               │",
                "  │   3. Skip for now                                                                            │",
                "  │      Keep legacy schema until the next release                                               │",
                "  │ ──────────────────────────────────────────────────────────────────────────────────────────── │",
                "  │   Other: type an answer…                                                                     │",
                "  ╰─ ↑↓ move · Enter/1-9 select · Esc decline ───────────────────────────────────────────────────╯",
            ]
        );

        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        open_question(&mut app, q);
        arm(&mut app, 60, 24);
        let (rows, _) = draw(&mut app, 60, 24);
        assert_eq!(
            sheet_lines(&rows),
            vec![
                "  ╭─ Migration · alpha-1 asks ───────── Question 2 of 3 ─╮",
                "  │ The sessions table has 4.2M rows and an active       │",
                "  │ foreign key from events. How should we roll out the  │",
                "  │ column rename without dropping in-flight writes or   │",
                "  │ blocking readers?                                    │",
                "  │                                                      │",
                "  │ ▸ 1. Online                                          │",
                "  │      Dual-write to old and new tables, backfill in   │",
                "  │      batches, then cut over                          │",
                "  │   2. Maintenance window                              │",
                "  │      Take brief write lock and migrate in a single   │",
                "  │      transaction                                     │",
                "  │   3. Skip for now                                    │",
                "  │      Keep legacy schema until the next release       │",
                "  │ ──────────────────────────────────────────────────── │",
                "  │   Other: type an answer…                             │",
                "  ╰─ ↑↓ move · Enter/1-9 select · Esc decline ───────────╯",
            ]
        );

        // Field form for option-less questions or custom "Other" answers.
        let mut app = State::live(FrameStyle::default(), Tones::None, Vec::new());
        update(
            &mut app,
            Msg::Runtime(RuntimeUpdate::Dialog(Some(DialogRequest {
                id: 2,
                kind: DialogKind::Field(Box::new(FieldDialog {
                    title: "Branch name".into(),
                    prompt: "What should the new release branch be named?".into(),
                    placeholder: Some("Type your answer…".into()),
                    action: Some("answer".into()),
                    ..FieldDialog::default()
                })),
            }))),
        );
        arm(&mut app, 60, 24);
        let (rows, _) = draw(&mut app, 60, 24);
        assert_eq!(
            sheet_lines(&rows),
            vec![
                "  ╭─ Branch name ────────────────────────────────────────╮",
                "  │ What should the new release branch be named?         │",
                "  │ >  Type your answer…                                 │",
                "  ╰─ Enter answer · ^U clear · Esc cancel ───────────────╯",
            ]
        );
    }

    /// One of each surface that asks over the composer, armed: an approval
    /// with its second answer chosen, and a list, a question, a field, and
    /// an information sheet, the first two with their second row selected.
    fn asking_surfaces(
        frame: FrameStyle,
        tones: Tones,
        w: u16,
        h: u16,
    ) -> Vec<(&'static str, State)> {
        use crate::dialog::{
            DialogKind, DialogRequest, FieldDialog, InfoDialog, ListDialog, ListItem,
            QuestionChoice, QuestionDialog,
        };
        use crate::runtime::RuntimeUpdate;
        let list = ListDialog {
            title: "Thinking level".into(),
            items: ["low", "high", "max"]
                .map(|level| ListItem {
                    value: level.into(),
                    label: level.into(),
                    detail: Some("a hint".into()),
                    ..ListItem::default()
                })
                .into(),
            current: Some(0),
            selected: Some(1),
            filterable: false,
            saves_default: true,
            note: None,
            search: None,
        };
        let question = QuestionDialog {
            progress: Some((1, 3)),
            question: "Which one?".into(),
            options: ["One", "Two"]
                .map(|label| QuestionChoice {
                    value: label.into(),
                    label: label.into(),
                    description: Some("a hint".into()),
                })
                .into(),
            selected: Some(1),
            ..QuestionDialog::default()
        };
        let field = FieldDialog {
            title: "Sign in".into(),
            prompt: "Base URL".into(),
            step: Some((1, 2)),
            ..FieldDialog::default()
        };
        let info = InfoDialog {
            title: "Session info".into(),
            lines: (1..=30)
                .map(|n| InfoLine::Field {
                    label: format!("Row {n}"),
                    value: n.to_string(),
                })
                .collect(),
        };
        let mut surfaces = Vec::new();
        let mut app = State::live(frame, tones, Vec::new());
        let queue = vec![escalated(4), escalated(5)];
        update(&mut app, Msg::Runtime(RuntimeUpdate::Approvals(queue)));
        arm(&mut app, w, h);
        key(&mut app, Key::Char('a'));
        surfaces.push(("approval", app));
        for (name, kind) in [
            ("list", DialogKind::List(list)),
            ("question", DialogKind::Question(Box::new(question))),
            ("field", DialogKind::Field(Box::new(field))),
            ("info", DialogKind::Info(info)),
        ] {
            let mut app = State::live(frame, tones, Vec::new());
            let request = DialogRequest { id: 1, kind };
            update(&mut app, Msg::Runtime(RuntimeUpdate::Dialog(Some(request))));
            arm(&mut app, w, h);
            surfaces.push((name, app));
        }
        surfaces
    }

    // Bake: the approval panel and every sheet draw one frame, no wider than
    // the cap: the title and its count in the top edge, the keys in the
    // bottom one, in one order and one wording, ASCII in the classic frame.
    #[test]
    fn approvals_and_sheets_share_one_frame_and_one_key_row() {
        let tops = [
            ("◆ bash wants to run outside the sandbox", "1/2"),
            ("Thinking level", "2/3"),
            ("Question", "1 of 3"),
            ("Sign in", "Step 1 of 2"),
            ("Session info", "1-14/30"),
        ];
        let wide = [
            "↑↓ move · Enter select · Esc cancel",
            "↑↓ move · Enter select · ^S save as default · Esc cancel",
            "↑↓ move · Enter/1-9 select · Esc decline",
            "Enter continue · ^U clear · Esc cancel",
            "↑↓ scroll · Enter/Esc close",
        ];
        let narrow = [
            "↑↓ · Enter select · Esc",
            "↑↓ · Enter · ^S save · Esc",
            "↑↓ · Enter/1-9 select · Esc",
            "Enter · ^U clear · Esc",
            "↑↓ scroll · Enter/Esc close",
        ];
        let narrow_classic = [
            "Up/Down, Enter select, Esc",
            "Up/Down, Enter, ^S save, Esc",
            "Up/Down, Enter/1-9, Esc",
            "Enter, ^U clear, Esc",
            "Up/Down, Enter/Esc close",
        ];
        for frame in [FrameStyle::Round, FrameStyle::Classic] {
            let classic = frame == FrameStyle::Classic;
            let narrow = if classic { narrow_classic } else { narrow };
            for (w, keys) in [(140, wide), (80, wide), (38, narrow)] {
                let columns = usize::from(w - 4).min(usize::from(SHEET_WIDTH)) + 4;
                for (at, (name, mut app)) in asking_surfaces(frame, Tones::None, w, 30)
                    .into_iter()
                    .enumerate()
                {
                    let rows = sheet_lines(&draw(&mut app, w, 30).0);
                    let case = format!("{name} at {w}, {frame:?}: {rows:#?}");
                    let (title, count) = tops[at];
                    let title = if classic {
                        title.replace('◆', "?")
                    } else {
                        title.to_owned()
                    };
                    let last = rows.len() - 1;
                    if name == "approval" && w < 80 {
                        // Its title wraps inside the frame, whole.
                        assert_eq!(rows[0], edge(columns, true, classic, "", count), "{case}");
                        let title: Vec<&str> = title.split(" the ").collect();
                        assert!(rows[1].contains(title[0]), "{case}");
                        assert!(rows[2].contains(title[1]), "{case}");
                    } else {
                        let id = if name == "approval" { "  call_1" } else { "" };
                        let title = format!("{title}{id}");
                        assert_eq!(
                            rows[0],
                            edge(columns, true, classic, &title, count),
                            "{case}"
                        );
                    }
                    let keys = sheet_words(keys[at], classic);
                    assert_eq!(
                        rows[last],
                        edge(columns, false, classic, &keys, ""),
                        "{case}"
                    );
                    let side = if classic { "|" } else { "│" };
                    for row in &rows[1..last] {
                        assert_eq!(row.width(), columns - 2, "{case}");
                        assert!(
                            row.starts_with(&format!("  {side} "))
                                && row.ends_with(&format!(" {side}")),
                            "{case}"
                        );
                        assert!(!classic || row.is_ascii(), "{case}");
                    }
                    assert!(!classic || (rows[0].is_ascii() && rows[last].is_ascii()));
                }
            }
        }
    }

    // Bake: what is selected looks the same wherever it is: the mark, the
    // accent, and a bold label, with the hint after it dim and the other
    // rows' labels plain. NO_COLOR keeps the mark and the bold.
    #[test]
    fn approvals_lists_and_questions_mark_the_selection_alike() {
        for (tones, colour) in [
            (Tones::TrueColor, Some(Color::Cyan)),
            (Tones::Ansi, Some(Color::Cyan)),
            (Tones::None, None),
        ] {
            for (frame, mark) in [(FrameStyle::Round, "▸"), (FrameStyle::Classic, ">")] {
                let surfaces = asking_surfaces(frame, tones, 80, 30);
                for ((name, mut app), (label, hint, other)) in surfaces.into_iter().zip([
                    ("Allow for this session", "same tool", "Allow once"),
                    ("high", "a hint", "max"),
                    ("Two", "a hint", "One"),
                ]) {
                    let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
                    terminal.draw(|f| render(&mut app, f)).unwrap();
                    let buffer = terminal.backend().buffer().clone();
                    let rows = screen(&terminal);
                    let style = |row: usize, needle: &str| {
                        let at = rows[row].find(needle).unwrap();
                        let x = rows[row][..at].width() as u16;
                        let style = buffer[(x, row as u16)].style();
                        (
                            style.fg.filter(|&fg| fg != Color::Reset),
                            style.add_modifier,
                        )
                    };
                    let selected = row_index(&rows, label);
                    let case = format!("{name}, {tones:?}, {frame:?}: {}", rows[selected]);
                    for needle in [mark, label] {
                        assert_eq!(style(selected, needle), (colour, Modifier::BOLD), "{case}");
                    }
                    assert_eq!(style(selected, hint), (None, Modifier::DIM), "{case}");
                    let other = (row_index(&rows, other), other);
                    assert_eq!(style(other.0, other.1), (None, Modifier::empty()), "{case}");
                    let title = rows
                        .iter()
                        .position(|row| {
                            row.contains("1 of 3") || row.contains("2/3") || row.contains("1/2")
                        })
                        .unwrap();
                    let words = ["bash wants", "Thinking level", "Question"];
                    let words = words
                        .iter()
                        .find(|words| rows[title].contains(**words))
                        .unwrap();
                    assert_eq!(style(title, words), (None, Modifier::BOLD), "{case}");
                }
            }
        }
    }

    // Bake: whatever the size, an approval that takes keys shows its tool and
    // the access it asks for whole, and one it cannot show whole takes none.
    // Neither the arming, a choice, a note, nor a longer queue changes its
    // height.
    #[test]
    fn an_approval_title_is_never_cut_and_its_height_holds_still() {
        let mut armed = 0;
        for w in 6..=130 {
            for h in [8, 10, 12, 16, 30] {
                let mut app = State::live(FrameStyle::Round, Tones::None, Vec::new());
                let ask = |queue: Vec<crate::runtime::Approval>| {
                    Msg::Runtime(crate::runtime::RuntimeUpdate::Approvals(queue))
                };
                let mut first = escalated(4);
                first.tool = "mcp__工具__deploy_everything".into();
                update(&mut app, ask(vec![first.clone()]));
                let wanted = approval_rows(&app, inner_width(w));
                let (rows, _) = draw(&mut app, w, h);
                if let Some(token) = app.approval_drawn() {
                    armed += 1;
                    let shown: String = rows
                        .concat()
                        .chars()
                        .filter(|c| !c.is_whitespace() && *c != '│')
                        .collect();
                    assert!(
                        shown.contains("◆mcp__工具__deploy_everythingwantstorunoutsidethesandbox"),
                        "{w}x{h}: {rows:#?}"
                    );
                    update(&mut app, Msg::ApprovalArmed(token));
                }
                assert_eq!(approval_rows(&app, inner_width(w)), wanted);
                update(&mut app, ask(vec![first, escalated(5), escalated(6)]));
                assert_eq!(approval_rows(&app, inner_width(w)), wanted);
                key(&mut app, Key::Char('n'));
                key(&mut app, Key::Char('x'));
                draw(&mut app, w, h);
                assert_eq!(approval_rows(&app, inner_width(w)), wanted);
            }
        }
        assert!(armed > 300, "{armed}");
    }

    // Bake: a sheet's title that does not fit beside its count takes the
    // first row inside the frame, cut only where that row is too short, and
    // the count's own width never moves it.
    #[test]
    fn a_title_too_long_for_the_edge_takes_a_row_of_the_sheet() {
        let title = "Model · 30 models from alpha, beta";
        for (w, in_edge) in [
            (80, true),
            (52, true),
            (51, false),
            (42, false),
            (30, false),
        ] {
            let mut app = State::live(FrameStyle::Round, Tones::None, Vec::new());
            open_list(&mut app, models());
            arm(&mut app, w, 30);
            key(&mut app, Key::Home);
            let first = sheet_lines(&draw(&mut app, w, 30).0);
            key(&mut app, Key::End);
            let last = sheet_lines(&draw(&mut app, w, 30).0);
            assert_eq!(first.len(), last.len(), "{w}");
            for (rows, count) in [(&first, "1/30"), (&last, "30/30")] {
                assert!(
                    rows[0].ends_with(&format!("─ {count} ─╮")),
                    "{w}: {rows:#?}"
                );
                assert_eq!(rows[0].contains(title), in_edge, "{w}: {rows:#?}");
                if !in_edge {
                    let row = format!("│ {} │", pad(title, usize::from(w) - 8));
                    assert_eq!(rows[1].trim_start(), row, "{w}");
                }
            }
        }
    }

    // Bake: with no room for the frame, a sheet and an approval keep a plain
    // title row, with the count at its right, and the keys on the last row.
    #[test]
    fn a_short_terminal_drops_the_frame_and_keeps_the_title_and_the_keys() {
        for (at, title, count, keys) in [
            (
                0,
                "◆ bash wants to run outside the sandbox  call_1",
                "1/2",
                "Enter select",
            ),
            (1, "Thinking level", "2/3", "Enter select"),
            (2, "Question", "1 of 3", "Enter/1-9 select"),
            (3, "Sign in", "Step 1 of 2", "Enter continue"),
        ] {
            // The shortest screen that hands the surface the keyboard.
            let h = (3..20)
                .find(|&h| {
                    let (name, app) =
                        asking_surfaces(FrameStyle::Round, Tones::None, 80, h).swap_remove(at);
                    if name == "approval" {
                        app.approval_armed()
                    } else {
                        app.dialog_ready()
                    }
                })
                .unwrap();
            let (name, mut app) =
                asking_surfaces(FrameStyle::Round, Tones::None, 80, h).swap_remove(at);
            let (rows, _) = draw(&mut app, 80, h);
            let top = row_index(&rows, title);
            let bottom = row_index(&rows, keys);
            if name == "approval" || name == "field" || name == "question" {
                // The frame costs these no more rows than a title row does.
                assert!(rows[top].contains(count), "{name}: {rows:#?}");
            }
            assert!(bottom > top, "{name}: {rows:#?}");
            if !rows[top].contains('╭') {
                assert!(
                    rows[top].starts_with(&format!("  {title}")),
                    "{name}: {rows:#?}"
                );
                assert!(rows[top].trim_end().ends_with(count), "{name}: {rows:#?}");
                assert!(rows[bottom].starts_with("  ↑↓") || rows[bottom].starts_with("  Enter"));
            }
        }
    }

    #[test]
    fn question_dialog_fits_width_and_strips_controls_for_untrusted_text() {
        use crate::dialog::{QuestionChoice, QuestionDialog};
        let samples = [
            QuestionDialog {
                header: "\x1b[31mRed\x1b[0m\u{0007}標題".into(),
                from: Some("\x1b]0;pwn\x07alpha-1".into()),
                progress: Some((2, 4)),
                question: "Line1\r\n\x1b[1;32m日本語の長い質問テキスト\x1b[0m\twith\u{007f}controls\u{009b}31m and emojis 🚀🎉🔥 repeated ".repeat(6),
                options: vec![
                    QuestionChoice {
                        value: "v1".into(),
                        label: "\x1b[33m超長いオプションラベル\x1b[0m_".repeat(5),
                        description: Some("説明文\n二行目\x1b[31m危険\x1b[0m 🚀".repeat(4)),
                    },
                    QuestionChoice {
                        value: "v2".into(),
                        label: "\u{0000}\u{0001}plain".into(),
                        description: None,
                    },
                ],
                multi_select: true,
                ticked: vec![true, false],
                selected: Some(0),
            },
            QuestionDialog {
                header: String::new(),
                from: None,
                progress: Some((1, 1)),
                question: "Short?".into(),
                options: Vec::new(),
                multi_select: false,
                ticked: Vec::new(),
                selected: None,
            },
        ];

        for style in [FrameStyle::default(), FrameStyle::Classic] {
            for q in &samples {
                for (w, h) in [(10, 8), (18, 12), (32, 16), (60, 24), (100, 30)] {
                    let mut app = State::live(style, Tones::None, Vec::new());
                    open_question(&mut app, q.clone());
                    arm(&mut app, w, h);
                    let (rows, _) = draw(&mut app, w, h);
                    for (idx, row) in rows.iter().enumerate() {
                        assert!(
                            row.width() <= usize::from(w),
                            "style={style:?} {w}x{h} row {idx} width {} > {w}: {row:?}",
                            row.width()
                        );
                        assert!(
                            !row.chars().any(char::is_control),
                            "style={style:?} {w}x{h} row {idx} contained control char: {row:?}"
                        );
                    }
                }
            }
        }
    }
}
