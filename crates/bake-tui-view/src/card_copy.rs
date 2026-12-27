//! What a tool card copies: the call's own text, without the box, marks,
//! line numbers, and padding the card draws around it.
//!
//! A card's rows are drawn first, folded and framed ([`crate::transcript`]),
//! and matched here against the text they came from: a command's lines, its
//! output, a file's code, or a diff's. A matched row copies that text, so
//! tabs and trailing spaces survive and a line the card wrapped is one line
//! again. A row that matches nothing, such as a table's or one cut with
//! `…`, copies the cells drawn inside the box.

use ratatui_core::style::Modifier;
use ratatui_core::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::copy;
use crate::diff::{Change, DiffRow};
use crate::editor;
use crate::selection::{CardLine, CellSpan, CopyLine, Show, SourceLine, slice_cells};
use crate::shell_output;
use crate::transcript::{self, BODY, Look, RAIL};

/// What a card's body was drawn from.
pub(crate) enum Content {
    /// Nothing that maps to its rows: a table, a chart, a list of matches.
    Drawn,
    /// Lines of output.
    Output(Vec<String>),
    /// Numbered code, with a change mark's column when `marked`.
    Code {
        lines: Vec<String>,
        digits: usize,
        marked: bool,
    },
    /// A diff, side by side when `split` gives the cells of its left side.
    Diff {
        rows: Vec<DiffRow>,
        digits: usize,
        split: Option<usize>,
    },
    /// A code-mode script, numbered, then the calls it made and its output.
    Script { lines: Vec<String>, digits: usize },
}

/// A drawn card to copy from.
pub(crate) struct Card<'a> {
    pub(crate) look: Look,
    /// Whether the card is one that is framed when it has more than one
    /// row, which moves its cells one to the right.
    pub(crate) framed: bool,
    /// The call's argument and the column, before the frame, it starts at.
    pub(crate) argument: Option<(&'a str, usize)>,
    /// The call's status, which takes a row of its own under a long argument.
    pub(crate) status: Option<&'a str>,
    pub(crate) content: Content,
}

/// `line` without escape sequences or control characters, its tabs kept.
pub(crate) fn plain(line: &str) -> String {
    line.split('\t')
        .map(|part| shell_output::parse_sgr(part, crate::activity::Tones::None).0)
        .collect::<Vec<_>>()
        .join("\t")
}

/// Source lines matched, in order, against the rows they were drawn as.
struct Cursor {
    raw: Vec<String>,
    expanded: Vec<String>,
    next: usize,
    /// The line the last row stopped inside, and the byte it stopped at.
    open: Option<(usize, usize)>,
    /// The index in the card's rows of the last row matched.
    last: Option<usize>,
}

/// Part of a source line a row shows.
struct Match {
    line: usize,
    from: usize,
    to: usize,
    continued: bool,
    /// The card cut the rest of the line off, with `…`.
    cut: bool,
}

impl Cursor {
    fn new(raw: Vec<String>) -> Self {
        let expanded = raw.iter().map(|l| transcript::expand_tabs(l)).collect();
        Self {
            raw,
            expanded,
            next: 0,
            open: None,
            last: None,
        }
    }

    fn done(&self) -> bool {
        self.open.is_none() && self.next >= self.raw.len()
    }

    /// Where `shown` comes from. `starts` says whether the row opens a line
    /// (a number stands beside it), when the card tells.
    fn find(&mut self, shown: &str, starts: Option<bool>) -> Option<Match> {
        let shown = shown.trim_end_matches(' ');
        let (open, next) = (self.open, self.next);
        if let Some(found) = self.find_whole(shown, starts) {
            return Some(found);
        }
        (self.open, self.next) = (open, next);
        // The cut can sit past the blanks that fill a tinted row.
        let kept = shown.strip_suffix('…')?.trim_end_matches(' ');
        if kept.is_empty() {
            return None;
        }
        let mut found = self.find_whole(kept, starts)?;
        found.cut = true;
        self.open = None;
        Some(found)
    }

    fn find_whole(&mut self, shown: &str, starts: Option<bool>) -> Option<Match> {
        if let Some((line, from)) = self.open.take()
            && starts != Some(true)
            && !shown.is_empty()
            && self.expanded[line][from..].starts_with(shown)
        {
            return Some(self.matched(line, from, shown.len(), true));
        }
        if starts == Some(false) {
            return None;
        }
        let line = if shown.is_empty() {
            (self.next < self.raw.len() && self.expanded[self.next].trim().is_empty())
                .then_some(self.next)?
        } else {
            (self.next..self.raw.len()).find(|&i| self.expanded[i].starts_with(shown))?
        };
        self.next = line + 1;
        Some(self.matched(line, 0, shown.len(), false))
    }

    fn matched(&mut self, line: usize, from: usize, cells: usize, continued: bool) -> Match {
        let text = &self.expanded[line];
        // The spaces after a row belong to it: a wrap hangs them past the
        // edge, and a line's end keeps them.
        let after = &text[from + cells..];
        let to = from + cells + (after.len() - after.trim_start_matches(' ').len());
        self.open = (to < text.len()).then_some((line, to));
        Match {
            line,
            from,
            to,
            continued,
            cut: false,
        }
    }

    /// The source of the row at `index` whose cells `from..to` read `shown`,
    /// joined to the row before it when both show one line.
    #[allow(clippy::too_many_arguments)]
    fn source(
        &mut self,
        index: usize,
        shown: &str,
        (from, to): (usize, usize),
        gutter: usize,
        starts: Option<bool>,
        out: &mut [CopyLine],
        old: bool,
    ) -> Option<SourceLine> {
        let found = self.find(shown, starts)?;
        if found.continued
            && let Some(before) = self.last
            && let Some(line) = out.get_mut(before)
        {
            let source = if old {
                line.card.as_mut().and_then(|card| card.old_mut())
            } else {
                line.source.as_mut()
            };
            if let Some(source) = source {
                source.wrapped_to_next = true;
            }
        }
        self.last = Some(index);
        let raw = &self.raw[found.line];
        let limit = to.saturating_sub(from);
        let mut column = 0;
        let mut start = None;
        let mut end = 0;
        let mut spans = Vec::new();
        for (raw_from, raw_to, shown_from, shown_to) in transcript::mapped_graphemes(raw, 0) {
            if shown_from < found.from || shown_from >= found.to {
                continue;
            }
            let base = *start.get_or_insert(raw_from);
            end = raw_to;
            let grapheme = &raw[raw_from..raw_to];
            let cells = match grapheme {
                "\t" => (shown_to - shown_from).min(limit.saturating_sub(column)),
                " " => usize::from(column < limit),
                _ => editor::cell_width(grapheme),
            };
            spans.push(CellSpan {
                byte_start: raw_from - base,
                byte_end: raw_to - base,
                from: from + column,
                to: from + column + cells,
            });
            column += cells;
        }
        let mut text = start.map_or(String::new(), |start| raw[start..end].to_owned());
        if found.cut {
            spans.push(CellSpan {
                byte_start: text.len(),
                byte_end: text.len() + 3,
                from: from + column,
                to: from + column + 1,
            });
            text.push_str("...");
        }
        Some(SourceLine {
            gutter_cells: gutter,
            content_col: from,
            text,
            spans,
            wrapped_from_prev: found.continued,
            wrapped_to_next: false,
        })
    }
}

/// The cells of `text` in `from..to`.
fn cells(text: &str, from: usize, to: usize) -> String {
    if from >= to {
        String::new()
    } else {
        slice_cells(text, from, to.min(text.width()))
    }
}

/// The column where the spaces that end `text` before `to` start.
fn trimmed(text: &str, from: usize, to: usize) -> usize {
    from + cells(text, from, to).trim_end_matches(' ').width()
}

/// Whether `span` is only a box's edge.
fn is_edge(span: &Span) -> bool {
    !span.content.is_empty() && span.content.chars().all(|c| c == '─')
}

/// A head row's cells: the title's and, when it rides on the row, the
/// status's.
fn head_regions(line: &Line, boxed: bool, first: bool, text: &str) -> [(usize, usize); 2] {
    let widths = |n: usize| line.spans[..n].iter().map(Span::width).sum::<usize>();
    let width = text.width();
    if boxed && first {
        // `╭─ title ─── status ─╮`: the first run of edge after the title.
        let fill = (2..line.spans.len()).find(|&i| is_edge(&line.spans[i]));
        let Some(fill) = fill else {
            return [(2, width.saturating_sub(3)), (width, width)];
        };
        let title = trimmed(text, 0, widths(fill));
        let status = (widths(fill + 1), width.saturating_sub(2));
        return [(2, title), status];
    }
    let end = if boxed {
        width.saturating_sub(1)
    } else {
        width
    };
    match transcript::status_gap_at(line) {
        Some(gap) => [
            (0, trimmed(text, 0, widths(gap))),
            (widths(gap + 2), trimmed(text, 0, end)),
        ],
        None => [(0, trimmed(text, 0, end)), (width, width)],
    }
}

/// The count a fold leaves, in plain characters: `... 9 more lines`.
fn fold(line: &Line, content: &str, look: Look) -> Option<String> {
    let more = look.marks().more;
    let rest = content.trim_start().strip_prefix(more)?.strip_prefix(' ')?;
    let drawn = line.spans.iter().any(|span| {
        span.style.add_modifier.contains(Modifier::DIM) && span.content.starts_with(more)
    });
    let hint = format!("{}{}", copy::STATUS_SEP, copy::EXPAND_HINT);
    let rest = rest.trim_end();
    drawn.then(|| format!("... {}", rest.strip_suffix(&hint).unwrap_or(rest)))
}

/// The cells a leading state mark takes, its space included.
fn mark_cells(text: &str, from: usize, look: Look) -> usize {
    let marks = look.marks();
    let rest = cells(text, from, text.width());
    [
        marks.done,
        marks.failed,
        marks.running,
        marks.cancelled,
        "{}",
        " ",
        "  ",
    ]
    .iter()
    .find(|mark| {
        rest.strip_prefix(**mark)
            .is_some_and(|r| r.starts_with(' '))
    })
    .map_or(0, |mark| mark.width() + 1)
}

/// One [`CopyLine`] for each of a card's drawn rows.
pub(crate) fn lines(block: &[Line<'static>], card: Card<'_>) -> Vec<CopyLine> {
    let look = card.look;
    let boxed = card.framed && block.len() > 1;
    let shift = usize::from(card.framed);
    let base = BODY + shift;
    let blank = |text: &str| text.trim().is_empty();
    let mut head = card.argument.map(|(argument, column)| {
        let lines = argument.split('\n').map(plain).collect();
        (Cursor::new(lines), column + shift)
    });
    let (mut new, mut old) = match &card.content {
        Content::Drawn => (None, None),
        Content::Output(lines) | Content::Code { lines, .. } | Content::Script { lines, .. } => (
            Some(Cursor::new(lines.iter().map(|l| plain(l)).collect())),
            None,
        ),
        Content::Diff { rows, split, .. } => {
            let side = |left_out: Option<Change>| {
                Cursor::new(
                    rows.iter()
                        .filter_map(|row| match row {
                            DiffRow::Line(line) if Some(line.change) != left_out => {
                                Some(plain(&line.code))
                            }
                            _ => None,
                        })
                        .collect(),
                )
            };
            if split.is_some() {
                (
                    Some(side(Some(Change::Removed))),
                    Some(side(Some(Change::Added))),
                )
            } else {
                (Some(side(None)), None)
            }
        }
    };
    let mut script = matches!(card.content, Content::Script { .. });
    let mut out: Vec<CopyLine> = Vec::with_capacity(block.len());
    for (index, line) in block.iter().enumerate() {
        let text = line.to_string();
        let width = text.width();
        let mut entry = CopyLine::visual(text.clone());
        if boxed && index + 1 == block.len() {
            entry.card = Some(CardLine::never());
            out.push(entry);
            continue;
        }
        let [title, status] = head_regions(line, boxed, index == 0, &text);
        if index == 0 {
            let mark = RAIL + shift;
            let from = (mark + mark_cells(&text, mark, look)).min(title.1);
            let mut drawn = CardLine::new((from, title.1));
            drawn.status = status;
            entry.card = Some(drawn);
            if let Some((cursor, column)) = &mut head {
                let shown = cells(&text, *column, title.1);
                let at = (*column, title.1);
                entry.source = cursor.source(index, &shown, at, from, Some(true), &mut out, false);
            }
            out.push(entry);
            continue;
        }
        // The rows an argument wraps or breaks to, under its first.
        if let Some((cursor, column)) = &mut head {
            let at = (*column, title.1);
            let shown = cells(&text, at.0, at.1);
            let under = blank(&cells(&text, shift, at.0)) && !blank(&shown);
            let source = if under && !cursor.done() {
                cursor.source(index, &shown, at, at.0, None, &mut out, false)
            } else {
                None
            };
            if source.is_some() {
                let mut drawn = CardLine::new(at);
                drawn.status = status;
                entry.card = Some(drawn);
                entry.source = source;
                out.push(entry);
                continue;
            }
            head = None;
            // Under the argument, the status takes a row when it does not
            // fit beside it.
            let words = |text: &str| text.split_whitespace().collect::<String>();
            if under
                && card
                    .status
                    .is_some_and(|status| words(status) == words(&shown))
            {
                let mut drawn = CardLine::new((at.0, at.0));
                drawn.status = at;
                drawn.show = Show::Status;
                entry.card = Some(drawn);
                out.push(entry);
                continue;
            }
        }
        let end = trimmed(
            &text,
            0,
            if boxed {
                width.saturating_sub(1)
            } else {
                width
            },
        );
        let content = cells(&text, base, end);
        let mut drawn = CardLine::new((base.min(end), end));
        if let Some(count) = fold(line, &content, look) {
            drawn.literal = Some(count);
            entry.card = Some(drawn);
            out.push(entry);
            continue;
        }
        match &card.content {
            Content::Drawn => {}
            Content::Output(_) => {
                if let Some(cursor) = &mut new {
                    entry.source =
                        cursor.source(index, &content, (base, end), base, None, &mut out, false);
                }
            }
            Content::Code { digits, marked, .. } => {
                let at = base + digits + if *marked { 3 } else { 2 };
                let starts = !blank(&cells(&text, base, base + digits));
                drawn.region = (at.min(end.max(base)), end);
                if let Some(cursor) = &mut new {
                    let shown = cells(&text, at, end);
                    let cols = (at, end.max(at));
                    entry.source =
                        cursor.source(index, &shown, cols, at, Some(starts), &mut out, false);
                }
            }
            Content::Diff {
                digits,
                split: None,
                ..
            } => {
                let at = base + digits + 3;
                let starts = !blank(&cells(&text, base, base + digits));
                drawn.region = (at.min(end.max(base)), end);
                drawn.show = match transcript::change_of(line, look) {
                    Change::Removed => Show::Old,
                    Change::Added => Show::New,
                    Change::Context => Show::Always,
                };
                if let Some(cursor) = &mut new {
                    let shown = cells(&text, at, end);
                    let cols = (at, end.max(at));
                    entry.source =
                        cursor.source(index, &shown, cols, at, Some(starts), &mut out, false);
                }
            }
            Content::Diff {
                digits,
                split: Some(left),
                ..
            } => {
                let divider = base + left + 1;
                let sides = [(base, base + left), (divider + 2, end.max(divider + 2))];
                let mut sources = [None, None];
                let mut regions = [(0, 0); 2];
                for (k, (cursor, (from, to))) in
                    [&mut old, &mut new].into_iter().zip(sides).enumerate()
                {
                    let at = from + digits + 3;
                    let to = trimmed(&text, 0, to).max(at);
                    let shown = cells(&text, at, to);
                    let starts = !blank(&cells(&text, from, from + digits));
                    regions[k] = (at, to);
                    // A side its partner outgrows is blank there.
                    if (starts || !blank(&shown))
                        && let Some(cursor) = cursor
                    {
                        let cols = (at, to);
                        sources[k] = cursor
                            .source(index, &shown, cols, at, Some(starts), &mut out, k == 0)
                            .or(Some(SourceLine::drawn(&shown, at)));
                    }
                }
                let [left, right] = sources;
                drawn.region = regions[1];
                if right.is_none() {
                    drawn.show = Show::Old;
                }
                drawn.old = Some((divider, left));
                entry.source = right;
            }
            Content::Script { digits, .. } => {
                let number = cells(&text, base, base + digits);
                if script && blank(&content) {
                    script = false;
                } else if script {
                    let at = base + digits + 2;
                    drawn.region = (at.min(end), end);
                    if let Some(cursor) = &mut new {
                        let shown = cells(&text, at, end);
                        let starts = Some(!blank(&number));
                        let cols = (at, end.max(at));
                        entry.source =
                            cursor.source(index, &shown, cols, at, starts, &mut out, false);
                    }
                } else if transcript::state_marked(line, look) {
                    let from = base + mark_cells(&text, base, look);
                    drawn.region = (from.min(end), end);
                }
            }
        }
        entry.card = Some(drawn);
        out.push(entry);
    }
    out
}
