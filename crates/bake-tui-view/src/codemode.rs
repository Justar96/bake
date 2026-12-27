//! A `codemode` call as one transcript block, after Pi's codemode renderer.
//!
//! Adapted from Pi v1.3.0 (`71023aec1546d6d677a65669c5665c0927ce0dd0`, MIT;
//! see the crate's `NOTICE`): `src/extensions/codemode/renderer.ts` and the
//! cases of `test/codemode-renderer.test.ts`. The block shows the script,
//! then one row per tool call the script made, with its status, duration,
//! and error, then what went back to the model without the result's
//! `Script completed` header.
//!
//! Bake draws it in the transcript's grammar:
//!
//! - A `{} codemode` head, with no colon since no argument follows, whose
//!   status counts the calls: how many run while the script runs, and how
//!   many failed or were cancelled once it ended.
//!   It ends with how long the script took, Pi's `Took`, read from the
//!   result's `Wall time` line, so a resumed transcript reads the same.
//! - The script, numbered and coloured as JavaScript, and the box, marks,
//!   and gutter of any call.
//! - Pi's collapsed view, apart from a failed call's error, which Pi shows
//!   only expanded. Expanded with the transcript ([`Detail::Full`]), every
//!   part is drawn whole: the script, every call with its arguments uncut
//!   and its whole error, and all of the output, each part within
//!   [`EXPANDED_ROWS`] rows.
//!
//! Pi's model-call costs are left out: Bake's code mode has no `models`.
//! Nothing here keeps a clock, so a running block shows no `Elapsed`
//! time; the activity row carries the seconds.

use std::time::Duration;

use ratatui_core::style::{Modifier, Style};
use ratatui_core::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::activity::Tones;
use crate::copy;
use crate::editor;
use crate::shell_output;
use crate::syntax::{Carry, Lang};
use crate::transcript::{self, BODY, CallState, Detail, EXPANDED_ROWS, Look, RAIL};

/// Script rows the block draws before it counts the rest; Pi's
/// `CODE_PREVIEW_LINES`.
pub const CODE_PREVIEW_LINES: usize = 10;
/// Calls the block lists, the latest ones; Pi's `CALL_PREVIEW_COUNT`.
pub const CALL_PREVIEW_COUNT: usize = 8;
/// Output rows the block draws before it counts the rest; Pi's
/// `OUTPUT_PREVIEW_LINES`.
pub const OUTPUT_PREVIEW_LINES: usize = 5;
/// Characters of a call's arguments a row shows; Pi's
/// `COLLAPSED_ARGS_CHARS`.
pub const COLLAPSED_ARGS_CHARS: usize = 80;
/// Rows of a failed or cancelled call's error the block draws before it
/// counts the rest. Bake's own: Pi shows errors only expanded, so eight
/// failed calls stay a few rows each on a narrow terminal.
pub const ERROR_PREVIEW_ROWS: usize = 2;

/// How a call the script made stands; Pi's `CodemodeNestedCall` status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NestedStatus {
    Running,
    Ok,
    Error,
    /// Cut off by the script ending, a timeout, or an abort.
    Cancelled,
}

/// One call the script made, as the tool's `details.calls` records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedCall {
    /// The tool's name.
    pub name: String,
    /// Compact JSON of the arguments.
    pub args: String,
    pub status: NestedStatus,
    /// How long it ran, once it settled.
    pub duration: Option<Duration>,
    pub error: Option<String>,
}

/// The calls a result counts by status but does not list, read from a
/// session file and so summed saturating: Bake keeps the
/// last [256] in `details.calls` and counts the earlier ones in
/// `details.omittedCalls`. A result saved before that field counts none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NestedCounts {
    pub running: usize,
    pub ok: usize,
    pub error: usize,
    pub cancelled: usize,
}

impl NestedCounts {
    /// Every call counted.
    pub fn total(&self) -> usize {
        self.running
            .saturating_add(self.ok)
            .saturating_add(self.error)
            .saturating_add(self.cancelled)
    }

    /// The calls counted with `status`.
    pub fn of(&self, status: NestedStatus) -> usize {
        match status {
            NestedStatus::Running => self.running,
            NestedStatus::Ok => self.ok,
            NestedStatus::Error => self.error,
            NestedStatus::Cancelled => self.cancelled,
        }
    }
}

/// A `codemode` call and what its result says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Codemode {
    /// The script as the model wrote it, its `// @options:` line included.
    pub code: String,
    pub state: CallState,
    /// A status for the head after the calls, such as `interrupted`.
    pub summary: Option<String>,
    /// The calls the script made, in the order it made them: the latest
    /// ones, when the result counts the earlier ones in `omitted`.
    pub calls: Vec<NestedCall>,
    /// The earlier calls the result counts but does not list.
    pub omitted: NestedCounts,
    /// What went back to the model, without the result's header; empty
    /// while the script runs.
    pub output: Vec<String>,
    /// The file holding the whole output, when it was cut.
    pub full_output_path: Option<String>,
    /// How long the script ran, from the result's header.
    pub wall_time: Option<Duration>,
}

/// How long the script ran, when `text` is the header a codemode result
/// opens with, Pi's `SCRIPT_HEADER`:
/// `Script completed|failed\nWall time N seconds\nOutput:\n`. A result
/// without it, such as rejected options, has `None`.
pub fn wall_time(text: &str) -> Option<Duration> {
    let rest = text
        .strip_prefix("Script completed\n")
        .or_else(|| text.strip_prefix("Script failed\n"))?;
    let (seconds, rest) = rest.strip_prefix("Wall time ")?.split_once(" seconds\n")?;
    if rest != "Output:\n" || !seconds.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    Duration::try_from_secs_f64(seconds.parse().ok()?).ok()
}

/// A call's duration, Pi's renderer `formatDuration`: `5ms` under a second,
/// `1.2s` from one.
pub fn call_duration(duration: Duration) -> String {
    let ms = duration.as_secs_f64() * 1000.0;
    if ms < 1000.0 {
        format!("{}ms", ms.round())
    } else {
        format!("{}s", fixed1(ms / 1000.0))
    }
}

/// `value` with one decimal, a tie rounded up as JavaScript's `toFixed(1)`
/// rounds it.
fn fixed1(value: f64) -> String {
    format!("{:.1}", (value * 10.0).round() / 10.0)
}

/// How long a script took, Pi's `formatToolDuration`: `5.1s`, `2m 5s`, or
/// `1h 2m 5s`.
pub fn took(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    if seconds < 60.0 {
        return format!("{}s", fixed1(seconds));
    }
    let total = duration.as_secs();
    let (minutes, remainder) = (total / 60, total % 60);
    if minutes < 60 {
        format!("{minutes}m {remainder}s")
    } else {
        format!("{}h {}m {remainder}s", minutes / 60, minutes % 60)
    }
}

/// `text` without escape sequences or control characters, its tabs as
/// spaces, so it cannot change the terminal or the cells it is drawn in.
fn clean(text: &str) -> String {
    shell_output::parse_sgr(text, Tones::None).0
}

/// The lines of `text`, each cleaned.
fn clean_lines(text: &str) -> Vec<String> {
    text.lines().map(clean).collect()
}

/// `lines` without the blank lines at either end.
fn trimmed(lines: &[String]) -> &[String] {
    let blank = |line: &String| line.trim().is_empty();
    let start = lines
        .iter()
        .position(|line| !blank(line))
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !blank(line))
        .map_or(start, |i| i + 1);
    &lines[start..end]
}

/// The block's rows: its head, the script, the calls, and the output.
pub(crate) fn present(
    script: &Codemode,
    width: usize,
    look: Look,
    detail: Detail,
) -> Vec<Line<'static>> {
    let limit = |preview: usize| match detail {
        Detail::Preview => preview,
        Detail::Full => EXPANDED_ROWS,
    };
    let quiet = if script.state == CallState::Failed {
        transcript::red(look)
    } else {
        transcript::dim()
    };
    let glyph = transcript::gutter(look);
    let gutter = || {
        vec![
            transcript::pad(RAIL),
            Span::styled(format!("{glyph} "), quiet),
        ]
    };
    let mut lines = head(script, width, look);
    let code_rows = limit(CODE_PREVIEW_LINES);
    lines.extend(source(&script.code, code_rows, width, look, &gutter));
    let calls = calls(
        &script.calls,
        script.omitted.total(),
        detail,
        width,
        look,
        &gutter,
    );
    if !calls.is_empty() {
        lines.push(Line::from(gutter()));
        lines.extend(calls);
    }
    // Pi draws no output while the result is partial.
    if script.state != CallState::Running {
        let output = output(script, limit(OUTPUT_PREVIEW_LINES), width, look, &gutter);
        if !output.is_empty() {
            lines.push(Line::from(gutter()));
            lines.extend(output);
        }
    }
    lines
}

/// `{} codemode`, named as every call is by its tool, then its status.
fn head(script: &Codemode, width: usize, look: Look) -> Vec<Line<'static>> {
    let (mark, style) = transcript::script_mark(script.state, look);
    let mut lines = vec![Line::from(vec![
        transcript::pad(RAIL),
        Span::styled(mark, style),
        transcript::pad(1),
        Span::styled(copy::CODEMODE, Style::new().add_modifier(Modifier::BOLD)),
    ])];
    let under = vec![transcript::pad(RAIL + mark.width() + 1)];
    transcript::ride(&mut lines, status(script, look), under, width);
    lines
}

/// The head's status: how many calls the script made, those its result
/// lists and those it only counts; while it runs, how many are running;
/// once it ended, how many failed or were cancelled and how long it took;
/// then its own status, such as an interruption, or, while it runs, that
/// it waits for a worker.
fn status(script: &Codemode, look: Look) -> Vec<Span<'static>> {
    let mut parts: Vec<Span<'static>> = Vec::new();
    let mut push = |text: String, style: Style| {
        if !parts.is_empty() {
            parts.push(Span::styled(copy::STATUS_SEP, transcript::dim()));
        }
        parts.push(Span::styled(text, style));
    };
    let calls = &script.calls;
    let count = |status| {
        calls
            .iter()
            .filter(|call| call.status == status)
            .count()
            .saturating_add(script.omitted.of(status))
    };
    let total = calls.len().saturating_add(script.omitted.total());
    if total > 0 {
        let noun = if total == 1 { copy::CALL } else { copy::CALLS };
        push(format!("{total} {noun}"), transcript::dim());
    }
    if script.state == CallState::Running {
        let running = count(NestedStatus::Running);
        if running > 0 {
            push(format!("{running} {}", copy::RUNNING), transcript::dim());
        }
    } else {
        for (status, word, style) in [
            (NestedStatus::Error, copy::FAILED, transcript::red(look)),
            (
                NestedStatus::Cancelled,
                copy::CANCELLED,
                transcript::yellow(look),
            ),
        ] {
            let n = count(status);
            if n > 0 {
                push(format!("{n} {word}"), style);
            }
        }
    }
    if let Some(wall_time) = script.wall_time {
        push(
            format!("{} {}", copy::TOOK, took(wall_time)),
            transcript::dim(),
        );
    }
    if let Some(summary) = &script.summary {
        if !parts.is_empty() {
            parts.push(transcript::pad(2));
        }
        // A running script's status, such as waiting, is not a failure.
        let quiet = if script.state == CallState::Running {
            transcript::dim()
        } else {
            transcript::red(look)
        };
        parts.extend(transcript::status_spans(summary, quiet, look));
    }
    parts
}

/// The first `limit` rows `build` makes of `lines`, and a count of the
/// rest on a row opening with `lead`, as Pi's `VisualLinePreview` keeps a
/// start: it counts wrapped rows, not lines, since one long line can fill a
/// screen. A count that would stand for one row is that row, as in the
/// transcript's other previews.
///
/// `build` makes the rows of line `i`, wrapped at `width` less `indent`, and
/// is called in order, so a lexer it carries sees every line before the
/// one it draws. Once the rows run past what is shown it is not called
/// again: the lines after are only measured, so a long script or output
/// costs its count, not its drawing.
fn keep(
    lines: &[String],
    limit: usize,
    width: usize,
    indent: usize,
    look: Look,
    lead: &dyn Fn() -> Vec<Span<'static>>,
    mut build: impl FnMut(usize, &str) -> Vec<Line<'static>>,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    let mut built = 0;
    while built < lines.len() && rows.len() <= limit + 1 {
        rows.extend(build(built, &lines[built]));
        built += 1;
    }
    let total = rows.len()
        + lines[built..]
            .iter()
            .map(|line| transcript::hang_rows(line, width, indent))
            .sum::<usize>();
    if total > limit + 1 {
        rows.truncate(limit);
        let mut spans = lead();
        spans.push(Span::styled(
            format!(
                "{} {}",
                look.marks().more,
                crate::cards::count(total - limit, copy::MORE_LINE_NOUNS)
            ),
            transcript::dim(),
        ));
        rows.push(Line::from(spans));
    }
    rows
}

/// The script, numbered and coloured, its first `limit` rows.
fn source(
    code: &str,
    limit: usize,
    width: usize,
    look: Look,
    gutter: &dyn Fn() -> Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let lines = clean_lines(code.trim_end());
    if lines.is_empty() {
        return Vec::new();
    }
    let digits = lines.len().to_string().len();
    // Code starts after the gutter, the number, and two cells.
    let column = BODY + digits + 2;
    // Lexed in order, every line drawn, so a comment opened on one line
    // still colours the lines after it.
    let mut carry = Carry::default();
    keep(&lines, limit, width, column, look, gutter, |i, line| {
        let runs = transcript::code_runs(line, Some(Lang::TypeScript), &mut carry, look.tones);
        let mut lead = gutter();
        lead.push(Span::styled(
            format!("{:>digits$}  ", i + 1),
            transcript::dim(),
        ));
        let mut rest = gutter();
        rest.push(transcript::pad(digits + 2));
        transcript::hang_runs(line, &runs, Style::new(), width, column, lead, rest)
    })
}

/// A call's mark: a running dot that blinks, a check, a cross, or the
/// cancelled mark in the interruption's yellow.
fn nested_mark(status: NestedStatus, look: Look) -> (&'static str, Style) {
    match status {
        NestedStatus::Running => transcript::mark_of(CallState::Running, look),
        NestedStatus::Ok => transcript::mark_of(CallState::Done, look),
        NestedStatus::Error => transcript::mark_of(CallState::Failed, look),
        NestedStatus::Cancelled => (look.marks().cancelled, transcript::yellow(look)),
    }
}

/// A call's arguments as its row shows them, cut at
/// [`COLLAPSED_ARGS_CHARS`] as Pi's collapsed row cuts them.
fn args_preview(args: &str) -> String {
    let args = clean(args);
    if args.chars().count() <= COLLAPSED_ARGS_CHARS {
        return args;
    }
    let kept: String = args.chars().take(COLLAPSED_ARGS_CHARS - 3).collect();
    format!("{kept}...")
}

/// `text` on the row `first` opens, after its cells, then wrapped at
/// `width` less `indent` on rows opening with `rest`; so a call's arguments
/// go on beside a name that runs past the shared column, and keep the
/// column's room on the rows after.
fn hang_beside(
    text: &str,
    width: usize,
    indent: usize,
    mut first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
    style: Style,
) -> Vec<Line<'static>> {
    let used: usize = first.iter().map(Span::width).sum();
    let room = width.saturating_sub(used);
    let end = if room == 0 {
        0
    } else {
        editor::layout(text, 0, room + 1)
            .rows
            .first()
            .map_or(0, |row| row.end)
    };
    let (beside, after) = (text[..end].trim_end(), text[end..].trim_start());
    if !beside.is_empty() {
        first.push(Span::styled(beside.to_owned(), style));
    }
    let mut lines = vec![Line::from(first)];
    if !after.is_empty() {
        lines.extend(transcript::hang(
            after,
            width,
            indent,
            rest.clone(),
            rest,
            style,
        ));
    }
    lines
}

/// The latest [`CALL_PREVIEW_COUNT`] calls, one row each: its mark, its
/// name, its arguments, and its duration, and a failed or cancelled call's
/// first [`ERROR_PREVIEW_ROWS`] rows of error under its name. Expanded, the
/// latest calls within [`EXPANDED_ROWS`] rows, each with its arguments
/// uncut and its whole error. Earlier calls, `omitted` of them not listed
/// at all, are counted above them.
fn calls(
    calls: &[NestedCall],
    omitted: usize,
    detail: Detail,
    width: usize,
    look: Look,
    gutter: &dyn Fn() -> Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let full = detail == Detail::Full;
    // A count that would stand for one call is that call.
    let shown = if !full && calls.len() > CALL_PREVIEW_COUNT + 1 {
        &calls[calls.len() - CALL_PREVIEW_COUNT..]
    } else {
        calls
    };
    let names: Vec<String> = shown.iter().map(|call| clean(&call.name)).collect();
    // The arguments of every row start in one column, at most a third of
    // the width wide, so one long name such as an MCP tool's leaves the
    // other rows their room. A name past it takes one space, as Pi's
    // `name args`.
    let longest = names.iter().map(|name| name.width()).max().unwrap_or(0);
    let column = (longest + 2).min(width / 3);
    // Built from the latest back, so expanded only the calls drawn are.
    let mut blocks: Vec<Vec<Line<'static>>> = Vec::new();
    let mut built = 0;
    for (call, name) in shown.iter().zip(names).rev() {
        if full && built >= EXPANDED_ROWS {
            break;
        }
        let (mark, mark_style) = nested_mark(call.status, look);
        let mut first = gutter();
        first.extend([Span::styled(mark, mark_style), transcript::pad(1)]);
        let name_at = BODY + mark.width() + 1;
        let indent = name_at + column;
        let gap = column.saturating_sub(name.width()).max(1);
        first.push(Span::styled(
            name.clone(),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        first.push(transcript::pad(gap));
        let mut rest = gutter();
        rest.push(transcript::pad(indent - BODY));
        let args = if full {
            clean(&call.args)
        } else {
            args_preview(&call.args)
        };
        let mut row = hang_beside(&args, width, indent, first, rest.clone(), transcript::dim());
        if let Some(duration) = call.duration {
            transcript::ride(
                &mut row,
                vec![Span::styled(call_duration(duration), transcript::dim())],
                rest,
                width,
            );
        }
        let mut rows = row;
        let error = call.error.as_deref().unwrap_or_default();
        let style = if call.status == NestedStatus::Cancelled {
            transcript::yellow(look)
        } else {
            transcript::red(look)
        };
        let mut under = gutter();
        under.push(transcript::pad(name_at - BODY));
        let lead = || under.clone();
        let error_rows = if full {
            EXPANDED_ROWS
        } else {
            ERROR_PREVIEW_ROWS
        };
        rows.extend(keep(
            trimmed(&clean_lines(error)),
            error_rows,
            width,
            name_at,
            look,
            &lead,
            |_, text| transcript::hang(text, width, name_at, lead(), lead(), style),
        ));
        if full {
            transcript::clip_rows(&mut rows, EXPANDED_ROWS);
        }
        built += rows.len();
        blocks.push(rows);
    }
    let hidden = (calls.len() - blocks.len()).saturating_add(omitted);
    let mut rows = Vec::new();
    if hidden > 0 {
        let mut spans = gutter();
        spans.push(Span::styled(
            format!(
                "{} {}",
                look.marks().more,
                crate::cards::count(hidden, copy::EARLIER_CALL_NOUNS)
            ),
            transcript::dim(),
        ));
        rows.push(Line::from(spans));
    }
    rows.extend(blocks.into_iter().rev().flatten());
    rows
}

/// What went back to the model: its first `limit` rows, in red when the
/// script failed, then the file holding all of it when it was cut.
fn output(
    script: &Codemode,
    limit: usize,
    width: usize,
    look: Look,
    gutter: &dyn Fn() -> Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    let lines: Vec<String> = script.output.iter().map(|line| clean(line)).collect();
    // A returned object or array reads a member a line, as a tool's JSON
    // output does, rather than one line wrapped through its tokens; a
    // failed script's output stays as it came.
    let lines = match transcript::json_lines(&lines) {
        Some(laid) if script.state != CallState::Failed => laid,
        _ => lines,
    };
    let lines = trimmed(&lines);
    if lines.is_empty() {
        return Vec::new();
    }
    let style = if script.state == CallState::Failed {
        transcript::red(look)
    } else {
        transcript::output_tone(look.tones)
    };
    let mut rows = keep(lines, limit, width, BODY, look, gutter, |_, line| {
        transcript::hang(line, width, BODY, gutter(), gutter(), style)
    });
    if let Some(path) = &script.full_output_path {
        rows.extend(transcript::hang(
            &format!("{} {}", copy::FULL_OUTPUT, clean(path)),
            width,
            BODY,
            gutter(),
            gutter(),
            transcript::dim(),
        ));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{Row, present as present_rows};

    const PLAIN: Look = Look {
        tones: Tones::None,
        classic: false,
        lit: true,
        mermaid: crate::mermaid::Mermaid::Streaming,
    };

    const HEADER: &str = "Script completed\nWall time 0.1 seconds\nOutput:\n";

    fn script(state: CallState) -> Codemode {
        Codemode {
            code: String::new(),
            state,
            summary: None,
            calls: Vec::new(),
            omitted: NestedCounts::default(),
            output: Vec::new(),
            full_output_path: None,
            wall_time: None,
        }
    }

    fn call(name: &str, args: &str, status: NestedStatus, ms: Option<u64>) -> NestedCall {
        NestedCall {
            name: name.into(),
            args: args.into(),
            status,
            duration: ms.map(Duration::from_millis),
            error: None,
        }
    }

    fn render(script: Codemode, width: usize, look: Look) -> Vec<String> {
        present_rows(&[Row::Codemode(script)], 0, width, look)
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect()
    }

    // Pi: "hides the script header and shows the output".
    #[test]
    fn hides_the_script_header_and_shows_the_output() {
        assert_eq!(wall_time(HEADER), Some(Duration::from_millis(100)));
        assert_eq!(
            wall_time("Script failed\nWall time 12.5 seconds\nOutput:\n"),
            Some(Duration::from_millis(12_500))
        );
        let mut done = script(CallState::Done);
        done.calls = vec![call("read", r#"{"path":"a"}"#, NestedStatus::Ok, Some(5))];
        done.output = vec!["hello".into()];
        done.wall_time = wall_time(HEADER);
        assert_eq!(
            render(done, 60, PLAIN),
            [
                "  ✓ codemode  1 call · took 0.1s",
                "  │",
                r#"  │ ✓ read  {"path":"a"}  5ms"#,
                "  │",
                "  │ hello",
            ]
        );
    }

    #[test]
    fn a_returned_json_value_reads_a_member_a_line() {
        let mut done = script(CallState::Done);
        done.output = vec![r#"[["read","bash"],{"name":"telecom","limit":10}]"#.into()];
        assert_eq!(
            render(done.clone(), 60, PLAIN),
            [
                "  ✓ codemode",
                "  │",
                "  │ [",
                "  │   [",
                r#"  │     "read","#,
                r#"  │     "bash""#,
                "  │   ],",
                "  │ ⋯ 5 more lines",
            ]
        );
        // A failed script's output is its error, kept as it came.
        done.state = CallState::Failed;
        done.output = vec![r#"{"error":"boom"}"#.into()];
        assert_eq!(render(done, 60, PLAIN)[2], r#"  │ {"error":"boom"}"#);
    }

    // Pi's "shows the cost of model calls and their total" is not ported:
    // Bake's code mode has no `models`, so no call has a cost.

    // Pi: "shows results without a header, such as rejected options".
    #[test]
    fn shows_results_without_a_header_such_as_rejected_options() {
        let text = "The @options line must be followed by JavaScript source";
        assert_eq!(wall_time(text), None);
        let mut rejected = script(CallState::Failed);
        rejected.code = "// @options: {}".into();
        rejected.output = vec![text.into()];
        assert_eq!(
            render(rejected, 80, PLAIN),
            [
                "  ✗ codemode",
                "  │ 1  // @options: {}",
                "  │",
                "  │ The @options line must be followed by JavaScript source",
            ]
        );
    }

    // Pi: "limits collapsed output to wrapped lines, not logical lines".
    #[test]
    fn limits_collapsed_output_to_wrapped_lines_not_logical_lines() {
        let mut long = script(CallState::Done);
        long.output = vec!["x".repeat(1000)];
        long.full_output_path = Some("/tmp/out.txt".into());
        // Output starts at the body column, so 54 cells leave it Pi's 50.
        let lines = render(long, BODY + 50, PLAIN);
        assert_eq!(lines.len(), 1 + 1 + 7);
        let output = &lines[2..];
        assert!(
            output[..5]
                .iter()
                .all(|line| *line == format!("  │ {}", "x".repeat(50)))
        );
        assert_eq!(output[5], "  │ ⋯ 15 more lines");
        assert_eq!(output[6], "  │ Full output: /tmp/out.txt");
    }

    // Pi: "shows the elapsed time while the script runs and the total once
    // it finished" (#10708). The view keeps no clock, so a running block
    // says what runs, and a finished one how long the script took.
    #[test]
    fn shows_what_runs_while_the_script_runs_and_the_total_once_it_finished() {
        let mut running = script(CallState::Running);
        running.calls = vec![call(
            "bash",
            r#"{"command":"sleep 3"}"#,
            NestedStatus::Running,
            None,
        )];
        let lines = render(running.clone(), 60, PLAIN);
        assert_eq!(lines[0], "  ● codemode  1 call · 1 running");
        assert_eq!(lines[2], r#"  │ ● bash  {"command":"sleep 3"}"#);
        let mut done = running;
        done.state = CallState::Done;
        done.calls[0].status = NestedStatus::Ok;
        done.calls[0].duration = Some(Duration::from_millis(3_004));
        done.wall_time = Some(Duration::from_millis(5_100));
        let lines = render(done, 60, PLAIN);
        assert_eq!(lines[0], "  ✓ codemode  1 call · took 5.1s");
        assert_eq!(lines[2], r#"  │ ✓ bash  {"command":"sleep 3"}  3.0s"#);
        assert!(lines.iter().all(|line| !line.contains("running")));
    }

    #[test]
    fn a_long_script_keeps_its_first_rows_and_counts_the_rest() {
        let mut long = script(CallState::Done);
        long.code = (1..=12)
            .map(|n| format!("step{n}();"))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = render(long, 40, PLAIN);
        assert_eq!(lines.len(), 1 + CODE_PREVIEW_LINES + 1);
        assert_eq!(lines[1], "  │  1  step1();");
        assert_eq!(lines[10], "  │ 10  step10();");
        assert_eq!(lines[11], "  │ ⋯ 2 more lines");
    }

    #[test]
    fn rows_show_the_latest_calls_with_errors_and_cancellations() {
        let mut ran = script(CallState::Failed);
        ran.calls = (1..=10)
            .map(|n| {
                call(
                    "read",
                    &format!(r#"{{"path":"f{n}"}}"#),
                    NestedStatus::Ok,
                    Some(n),
                )
            })
            .collect();
        ran.calls[8] = NestedCall {
            error: Some("ENOENT: no such file\nat read".into()),
            ..call("read", r#"{"path":"f9"}"#, NestedStatus::Error, Some(2))
        };
        ran.calls[9] = NestedCall {
            error: Some("This operation was aborted".into()),
            ..call(
                "bash",
                &format!(r#"{{"command":"{}"}}"#, "y".repeat(90)),
                NestedStatus::Cancelled,
                Some(1_500),
            )
        };
        let lines = render(ran, 120, PLAIN);
        assert_eq!(
            lines[..4],
            [
                "  ✗ codemode  10 calls · 1 failed · 1 cancelled",
                "  │",
                "  │ ⋯ 2 earlier calls",
                r#"  │ ✓ read  {"path":"f3"}  3ms"#,
            ]
        );
        assert_eq!(
            lines[9..],
            [
                r#"  │ ✗ read  {"path":"f9"}  2ms"#,
                "  │   ENOENT: no such file",
                "  │   at read",
                format!(
                    r#"  │ ⊘ bash  {{"command":"{}...  1.5s"#,
                    "y".repeat(COLLAPSED_ARGS_CHARS - 3 - 12)
                )
                .as_str(),
                "  │   This operation was aborted",
            ]
        );
        let classic = render(
            Codemode {
                calls: vec![call("bash", "{}", NestedStatus::Cancelled, None)],
                ..script(CallState::Failed)
            },
            40,
            Look {
                classic: true,
                ..PLAIN
            },
        );
        assert_eq!(classic[2], "  | / bash  {}");
    }

    #[test]
    fn a_failed_calls_error_keeps_its_first_rows_on_a_narrow_terminal() {
        let mut failed = script(CallState::Failed);
        failed.calls = (0..CALL_PREVIEW_COUNT)
            .map(|_| NestedCall {
                error: Some(format!("{}\n\nat run", "x".repeat(500))),
                ..call("bash", "{}", NestedStatus::Error, None)
            })
            .collect();
        let lines = render(failed, 40, PLAIN);
        // Errors start under the name, 34 cells wide: the 500 characters
        // wrap into 15 rows, and the blank and the stack line add two.
        assert_eq!(
            lines[2..6],
            [
                "  │ ✗ bash  {}".to_owned(),
                format!("  │   {}", "x".repeat(34)),
                format!("  │   {}", "x".repeat(34)),
                "  │ ⋯ more rows".to_owned(),
            ]
        );
        // The total card limit also applies across calls.
        assert_eq!(lines.len(), 14);
        assert_eq!(lines.last().unwrap(), "  │   ⋯ 15 more lines");
        // A count that would stand for one row is that row.
        let mut short = script(CallState::Failed);
        short.calls = vec![NestedCall {
            error: Some("one\ntwo\nthree".into()),
            ..call("bash", "{}", NestedStatus::Error, None)
        }];
        assert_eq!(
            render(short, 40, PLAIN)[3..],
            ["  │   one", "  │   two", "  │   three"]
        );
    }

    #[test]
    fn a_long_name_takes_one_space_and_leaves_the_other_rows_their_column() {
        let mut ran = script(CallState::Done);
        ran.calls = vec![
            call("read", r#"{"path":"a"}"#, NestedStatus::Ok, Some(5)),
            call(
                "mcp__github__list_issues",
                r#"{"repo":"bake","state":"open"}"#,
                NestedStatus::Ok,
                Some(12),
            ),
        ];
        let lines = render(ran, 40, PLAIN);
        // The column is a third of 40 cells, so `read` keeps one row.
        assert_eq!(lines[2], r#"  │ ✓ read         {"path":"a"}  5ms"#);
        // The long name takes one space, its arguments go on beside it, and
        // the rows after keep the column.
        assert_eq!(
            lines[3..],
            [
                r#"  │ ✓ mcp__github__list_issues {"repo":""#,
                r#"  │                bake","state":"open"}"#,
                "  │                12ms",
            ]
        );
        // A name wider than the row puts its arguments under it.
        let mut wide = script(CallState::Done);
        wide.calls = vec![call(&"n".repeat(50), "{}", NestedStatus::Ok, None)];
        let lines = render(wide, 40, PLAIN);
        assert_eq!(
            lines[2..],
            [
                format!("  │ ✓ {}", "n".repeat(50)),
                "  │                {}".to_owned()
            ]
        );
    }

    #[test]
    fn a_long_script_and_output_draw_only_what_they_show() {
        let mut long = script(CallState::Done);
        long.code = std::iter::once("/* opened".to_owned())
            .chain((2..=10_000).map(|n| format!("step{n}();")))
            .collect::<Vec<_>>()
            .join("\n");
        // Each output line wraps into two rows of 36 cells.
        long.output = (1..=10_000).map(|n| format!("{n:0>40}")).collect();
        long.full_output_path = Some("/tmp/out.txt".into());
        let lines = render(long.clone(), 40, PLAIN);
        assert_eq!(lines.len(), 14);
        assert_eq!(lines[1], "  │     1  /* opened");
        assert_eq!(lines[5], "  │     5  step5();");
        assert_eq!(lines[6], "  │ ⋯ more rows");
        assert_eq!(lines[7], format!("  │ {}", "0".repeat(36)));
        assert_eq!(lines[8], "  │ 0001");
        assert_eq!(lines[10], "  │ 0002");
        assert_eq!(lines[12], "  │ ⋯ 19995 more lines");
        assert_eq!(lines[13], "  │ Full output: /tmp/out.txt");
        // Lexed in order: the comment the first line opens colours the next.
        let colour = Look {
            tones: Tones::TrueColor,
            ..PLAIN
        };
        let drawn = present_rows(&[Row::Codemode(long)], 0, 40, colour);
        let style = |row: usize| drawn[row].spans.last().map(|span| span.style);
        assert_eq!(style(2), style(1));
        // Lines past the shown rows are measured, never drawn.
        let lines: Vec<String> = (0..10_000).map(|n| n.to_string()).collect();
        let mut drawn = 0;
        let rows = keep(&lines, 5, 40, BODY, PLAIN, &Vec::new, |_, line| {
            drawn += 1;
            vec![Line::raw(line.to_owned())]
        });
        assert_eq!(drawn, 7);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[5].to_string(), "⋯ 9995 more lines");
    }

    #[test]
    fn the_head_takes_braces_on_colour_and_an_interruption_as_a_tag() {
        let look = Look {
            tones: Tones::TrueColor,
            ..PLAIN
        };
        let mut stopped = script(CallState::Failed);
        stopped.summary = Some(copy::INTERRUPTED_NOTE.into());
        stopped.calls = vec![call("bash", "{}", NestedStatus::Cancelled, None)];
        let lines = render(stopped, 60, look);
        assert_eq!(
            lines[0],
            "╭─ {} codemode ───── 1 call · 1 cancelled   interrupted ─╮"
        );
        // A blinking head keeps its width while hidden.
        let mut running = script(CallState::Running);
        running.code = "return 1;".into();
        let on = render(running.clone(), 40, look);
        let off = render(running, 40, Look { lit: false, ..look });
        assert_eq!(on[0].split(" ─").next(), Some("╭─ {} codemode"));
        assert_eq!(off[0].split(" ─").next(), Some("╭─    codemode"));
        assert_eq!(on[0].chars().count(), off[0].chars().count());
    }

    #[test]
    fn escapes_never_reach_the_screen() {
        let mut dirty = script(CallState::Done);
        dirty.code = "text(\"\u{1b}[31mred\")".into();
        dirty.calls = vec![NestedCall {
            error: Some("\u{1b}]0;title\u{7}bad".into()),
            ..call("re\u{1b}[2Jad", "{\u{7}}", NestedStatus::Error, None)
        }];
        dirty.output = vec!["\u{1b}[1mbold\u{1b}[0m".into()];
        let lines = render(dirty, 60, PLAIN);
        assert!(
            lines.iter().all(|line| !line.chars().any(char::is_control)),
            "{lines:?}"
        );
        assert_eq!(lines[1], "  │ 1  text(\"red\")");
        assert_eq!(lines[3], "  │ ✗ read  {}");
        assert_eq!(lines[4], "  │   bad");
        assert_eq!(lines[6], "  │ bold");
    }

    #[test]
    fn durations_read_as_pi_writes_them() {
        assert_eq!(call_duration(Duration::from_micros(4_600)), "5ms");
        assert_eq!(call_duration(Duration::from_millis(999)), "999ms");
        assert_eq!(call_duration(Duration::from_millis(1_250)), "1.3s");
        assert_eq!(took(Duration::from_millis(600)), "0.6s");
        assert_eq!(took(Duration::from_secs(125)), "2m 5s");
        assert_eq!(took(Duration::from_secs(3_725)), "1h 2m 5s");
    }

    /// Past the calls a result lists, the head counts every call by status
    /// and the earlier-calls row counts the ones not listed too.
    #[test]
    fn counts_the_calls_a_result_only_counts() {
        let mut ran = script(CallState::Failed);
        ran.calls = vec![
            call("read", r#"{"path":"a"}"#, NestedStatus::Ok, Some(5)),
            NestedCall {
                error: Some("exit 1".into()),
                ..call("bash", "{}", NestedStatus::Error, Some(9))
            },
        ];
        ran.omitted = NestedCounts {
            running: 0,
            ok: 740,
            error: 3,
            cancelled: 1,
        };
        let expected = [
            "  ✗ codemode  746 calls · 4 failed · 1 cancelled",
            "  │",
            "  │ ⋯ 744 earlier calls",
            r#"  │ ✓ read  {"path":"a"}  5ms"#,
            "  │ ✗ bash  {}  9ms",
            "  │   exit 1",
        ];
        assert_eq!(render(ran.clone(), 80, PLAIN), expected);
        let ansi = Look {
            tones: Tones::Ansi,
            ..PLAIN
        };
        // On colour the head draws its mark as braces, and on truecolour in
        // a box.
        let drawn = render(ran.clone(), 80, ansi);
        assert_eq!(
            drawn[0],
            "  {} codemode  746 calls · 4 failed · 1 cancelled"
        );
        assert_eq!(drawn[1..], expected[1..]);
        let truecolor = render(
            ran.clone(),
            80,
            Look {
                tones: Tones::TrueColor,
                ..PLAIN
            },
        );
        assert_eq!(
            truecolor[0],
            "╭─ {} codemode ───────────────────────── 746 calls · 4 failed · 1 cancelled ─╮"
        );
        assert_eq!(
            truecolor[2..],
            [
                "│    ⋯ 744 earlier calls                                                     │",
                r#"│    ✓ read  {"path":"a"}  5ms                                               │"#,
                "│    ✗ bash  {}  9ms                                                         │",
                "│      exit 1                                                                │",
                "╰────────────────────────────────────────────────────────────────────────────╯",
            ]
        );
        // Expanded, the calls not listed are still counted.
        let full = present_rows(&[Row::Codemode(ran.clone())], 0, 80, PLAIN);
        assert!(
            full.iter()
                .any(|line| line.to_string().trim_end() == "  │ ⋯ 744 earlier calls")
        );
        // While it runs, the running ones it only counts are counted too.
        ran.state = CallState::Running;
        ran.omitted.running = 4;
        assert_eq!(
            render(ran, 80, PLAIN)[0],
            "  ● codemode  750 calls · 4 running"
        );
    }

    /// Counts read back from a session file may be anything: the largest
    /// draw without overflowing.
    #[test]
    fn the_largest_counts_draw_without_overflow() {
        let mut ran = script(CallState::Failed);
        ran.calls = vec![call("bash", "{}", NestedStatus::Error, None)];
        ran.omitted = NestedCounts {
            running: usize::MAX,
            ok: usize::MAX,
            error: usize::MAX,
            cancelled: usize::MAX,
        };
        assert_eq!(ran.omitted.total(), usize::MAX);
        for detail in [Detail::Preview, Detail::Full] {
            let lines: Vec<String> = present(&ran, 80, PLAIN, detail)
                .iter()
                .map(|line| line.to_string())
                .collect();
            assert!(
                lines.join(" ").contains(&format!("{} calls", usize::MAX)),
                "{lines:?}"
            );
        }
        ran.state = CallState::Running;
        assert!(render(ran, 80, PLAIN).join(" ").contains("running"));
    }

    /// A script waiting for a worker says so in its head, as a quiet
    /// status rather than a failure's.
    #[test]
    fn a_script_waiting_for_a_worker_says_so_in_its_head() {
        let mut waiting = script(CallState::Running);
        waiting.summary = Some(copy::WAITING.into());
        assert_eq!(
            render(waiting.clone(), 60, PLAIN),
            ["  ● codemode  waiting"]
        );
        let truecolor = Look {
            tones: Tones::TrueColor,
            ..PLAIN
        };
        let drawn = present_rows(&[Row::Codemode(waiting)], 0, 60, truecolor);
        let status = drawn[0]
            .spans
            .iter()
            .find(|span| span.content == copy::WAITING)
            .expect("the status");
        assert_eq!(status.style, transcript::dim());
    }
}
