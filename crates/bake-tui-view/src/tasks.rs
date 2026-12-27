//! Tasks: the work that runs beside the conversation, the session's
//! subagents ([`crate::agents`]) and background shells ([`crate::jobs`]), as
//! one surface under the composer.
//!
//! Bake's own design. While the tray is closed, a standing row says what is
//! in flight ([`standing`]): one running task is named on the row itself,
//! several take a row each under it ([`running_rows`]), and once nothing
//! runs the task that failed last is named. Its label, counts, marks, and
//! columns are the crew panel's too ([`crate::crew`]), from the one
//! [`Header`] and [`Panel`] here. Ctrl+G, or ↓ past the draft's last row,
//! opens the tray on one list of both kinds in two groups, agents then
//! shells, with one selection that moves across them ([`list`]); Enter
//! opens the selected task's own view, an agent's [`crate::agents::ledger`]
//! or a shell's [`crate::jobs::shell`]. A task's mark is the transcript's
//! mark for a call in the same state ([`crate::transcript::mark_of`]), in
//! the same glyph and colour, and done, failed, and stopped read alike in
//! both places. A running task's dot holds still: only the transcript's
//! running call pulses, so the tasks never show a blank cell for a state.

use std::ops::Range;
use std::time::Duration;

use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::activity::{self, Tones};
use crate::agents::{self, Agent, AgentState, Ended};
use crate::copy;
use crate::jobs::{self, BackgroundJob, JobState};
use crate::render::{fit, pad_start};
use crate::shell_output;
use crate::transcript::{self, CallState, Look};

/// A task by its kind and id: a subagent's session id, or a background
/// shell's job id, such as `bash-1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskId {
    Agent(String),
    Shell(String),
}

impl TaskId {
    pub fn group(&self) -> Group {
        match self {
            Self::Agent(_) => Group::Agents,
            Self::Shell(_) => Group::Shells,
        }
    }
}

/// The list's groups, in the order it shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Agents,
    Shells,
}

/// How a task or a spawned agent is doing, as its mark and its header's
/// counts say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// At work: an agent starting or working, a shell running or stopping.
    Running,
    /// A spawned agent waiting for the person's answer.
    Asking,
    /// A spawned agent waiting for a slot to start.
    Queued,
    /// At rest after a run that completed, resident or not.
    Done,
    /// A run that failed, or a shell that exited with a code other than 0.
    Failed,
    Stopped,
    /// An agent at rest whose run in this process has not ended yet.
    Resting,
    /// An agent whose session file cannot be read.
    Unreadable,
}

impl Phase {
    /// Whether nothing is under way and nothing asks for a look.
    pub(crate) fn at_rest(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Stopped | Self::Resting | Self::Unreadable
        )
    }
}

/// The view's clock and when each kind of task was last reported on it, so
/// running times go on from their report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    pub now: Duration,
    pub agents_at: Duration,
    pub jobs_at: Duration,
}

fn agent_phase(state: AgentState) -> Phase {
    match (state, state.ended()) {
        (AgentState::Starting | AgentState::Working, _) => Phase::Running,
        (AgentState::Unavailable, _) => Phase::Unreadable,
        (_, Some(Ended::Completed)) => Phase::Done,
        (_, Some(Ended::Failed)) => Phase::Failed,
        (_, Some(Ended::Stopped)) => Phase::Stopped,
        _ => Phase::Resting,
    }
}

/// A shell's phase: a requested stop still runs, and an exit other than 0
/// failed.
pub fn shell_phase(state: &JobState) -> Phase {
    match state {
        JobState::Running | JobState::Stopping => Phase::Running,
        JobState::Killed(_) => Phase::Stopped,
        _ if state.failed() => Phase::Failed,
        _ => Phase::Done,
    }
}

/// An agent's phase, from its state.
pub fn phase_of(state: AgentState) -> Phase {
    agent_phase(state)
}

/// The mark for `phase`: a call's running dot (lit, as the caller's
/// [`Look`] holds it), its done check and failed cross, and a cancelled call's
/// mark for a stop, each in its call's colour. An asking agent takes a
/// magenta `?`, a queued one a cyan dotted dot, one at rest a dim hollow
/// dot, and an unreadable one a red `!`, so every phase keeps its own shape
/// under `NO_COLOR` and in the classic frame's ASCII.
pub fn mark(phase: Phase, look: Look) -> Span<'static> {
    let (glyph, style) = match phase {
        Phase::Running => transcript::mark_of(CallState::Running, look),
        Phase::Done => transcript::mark_of(CallState::Done, look),
        Phase::Failed => transcript::mark_of(CallState::Failed, look),
        Phase::Asking => (
            "?",
            fg(Color::Magenta, look.tones).add_modifier(Modifier::BOLD),
        ),
        Phase::Queued => (
            if look.classic { "~" } else { "◌" },
            fg(Color::Cyan, look.tones),
        ),
        Phase::Stopped => (look.marks().cancelled, transcript::yellow(look)),
        Phase::Resting => (if look.classic { "o" } else { "○" }, dim()),
        Phase::Unreadable => ("!", transcript::red(look)),
    };
    Span::styled(glyph, style)
}

/// One task as the standing row and the list draw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task<'a> {
    Agent(&'a Agent),
    Shell(&'a BackgroundJob),
}

impl<'a> Task<'a> {
    pub fn id(self) -> TaskId {
        match self {
            Self::Agent(agent) => TaskId::Agent(agent.id.clone()),
            Self::Shell(job) => TaskId::Shell(job.id.clone()),
        }
    }

    /// Whether `id` names this task.
    pub fn is(self, id: &TaskId) -> bool {
        match (self, id) {
            (Self::Agent(agent), TaskId::Agent(id)) => &agent.id == id,
            (Self::Shell(job), TaskId::Shell(id)) => &job.id == id,
            _ => false,
        }
    }

    pub fn group(self) -> Group {
        match self {
            Self::Agent(_) => Group::Agents,
            Self::Shell(_) => Group::Shells,
        }
    }

    pub fn phase(self) -> Phase {
        match self {
            Self::Agent(agent) => agent_phase(agent.state),
            Self::Shell(job) => shell_phase(&job.state),
        }
    }

    /// What a row names it by: an agent's label, a shell's id. An agent's
    /// session id is too long to scan; its ledger shows it.
    fn name(self) -> &'a str {
        match self {
            Self::Agent(agent) => &agent.name,
            Self::Shell(job) => &job.id,
        }
    }

    /// What it is: a shell's command; an agent's latest activity or closing
    /// words, falling back to its model id when none is reported.
    fn what(self) -> String {
        match self {
            Self::Shell(job) => job.command.clone(),
            Self::Agent(agent) => agent
                .detail
                .as_deref()
                .map(one_line)
                .filter(|text| !text.is_empty())
                .or_else(|| {
                    agent
                        .route
                        .as_deref()
                        .map(one_line)
                        .filter(|text| !text.is_empty())
                })
                .unwrap_or_default(),
        }
    }

    /// How it is doing in one word, the same words for both kinds where
    /// they mean the same: `running`, `exit 0`, `done`, `failed`,
    /// `stopped`, `idle`.
    fn word(self) -> String {
        match self {
            Self::Shell(job) => jobs::word(&job.state),
            Self::Agent(agent) => match (agent.state, agent.state.ended()) {
                (AgentState::Starting, _) => copy::AGENT_STARTING.to_owned(),
                (AgentState::Working, _) => copy::AGENT_WORKING.to_owned(),
                (AgentState::Unavailable, _) => copy::AGENT_UNREADABLE.to_owned(),
                (_, Some(ended)) => agents::ended_word(ended).to_owned(),
                (AgentState::Saved(None), _) => copy::AGENT_SAVED.to_owned(),
                _ => copy::AGENT_IDLE.to_owned(),
            },
        }
    }

    /// The word the standing row counts it under.
    fn count_word(self) -> &'static str {
        match (self.phase(), self) {
            (Phase::Resting, Self::Agent(agent)) if matches!(agent.state, AgentState::Saved(_)) => {
                copy::AGENT_SAVED
            }
            (phase, _) => phase_word(phase),
        }
    }

    /// How long it has run, or ran in all once finished, where the runtime
    /// reports it: a shell's time, and an agent's run it saw start.
    fn time(self, clock: Clock) -> Option<String> {
        match self {
            Self::Shell(job) => Some(jobs::elapsed(job, clock.jobs_at, clock.now)),
            Self::Agent(agent) => agents::elapsed(agent, clock.agents_at, clock.now),
        }
        .map(activity::format_elapsed)
    }

    /// The one dim row the list shows under the task while it is
    /// selected: an agent's last words once its run has ended, a shell's
    /// newest line of output. Both are untrusted, so escape sequences and
    /// control characters are taken out.
    fn detail(self) -> Option<String> {
        let text = match self {
            Self::Agent(agent) if agent_phase(agent.state) != Phase::Running => {
                one_line(agent.detail.as_deref()?)
            }
            Self::Agent(_) => return None,
            Self::Shell(job) => job
                .output
                .split('\n')
                .rev()
                .map(|line| {
                    let text = shell_output::styled(line, shell_output::Family::Other, Tones::None)
                        .text
                        .replace('\t', "    ");
                    text.trim().to_owned()
                })
                .find(|line| !line.is_empty())?,
        };
        (!text.is_empty()).then_some(text)
    }
}

/// `text` from the runtime on one row: escape sequences and other control
/// characters, which could move the cursor or restyle the terminal, taken
/// out, and each run of white space one space.
pub(crate) fn one_line(text: &str) -> String {
    let plain = shell_output::parse_sgr(&text.replace(['\n', '\r', '\t'], " "), Tones::None).0;
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The tasks in the order the list shows them: the agents, then the
/// shells, and in each group the running ones before the rest, newest
/// first. The runtime reports both kinds in start order.
pub fn order<'a>(agents: &'a [Agent], jobs: &'a [BackgroundJob]) -> Vec<Task<'a>> {
    let groups = [
        agents.iter().rev().map(Task::Agent).collect::<Vec<_>>(),
        jobs.iter().rev().map(Task::Shell).collect(),
    ];
    let mut tasks = Vec::with_capacity(agents.len() + jobs.len());
    for group in groups {
        let (running, rest): (Vec<_>, Vec<_>) = group
            .into_iter()
            .partition(|task| task.phase() == Phase::Running);
        tasks.extend(running);
        tasks.extend(rest);
    }
    tasks
}

/// The task `id` names, else the first listed.
pub fn selected<'a>(tasks: &[Task<'a>], id: Option<&TaskId>) -> Option<Task<'a>> {
    id.and_then(|id| tasks.iter().copied().find(|task| task.is(id)))
        .or_else(|| tasks.first().copied())
}

/// The first task of `group` as listed, else the first task.
pub fn first_of<'a>(tasks: &[Task<'a>], group: Group) -> Option<Task<'a>> {
    tasks
        .iter()
        .copied()
        .find(|task| task.group() == group)
        .or_else(|| tasks.first().copied())
}

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// `colour` as a foreground, or none under `NO_COLOR`.
pub(crate) fn fg(colour: Color, tones: Tones) -> Style {
    match tones {
        Tones::None => Style::new(),
        _ => Style::new().fg(colour),
    }
}

/// The tray's one accent: cyan, or bold without colour.
fn accent(tones: Tones) -> Style {
    match tones {
        Tones::None => Style::new().add_modifier(Modifier::BOLD),
        _ => Style::new().fg(Color::Cyan),
    }
}

/// The standing row's and the bar's name for the tasks: the preview says
/// its tasks are samples.
pub fn label(live: bool) -> &'static str {
    if live {
        copy::TASKS
    } else {
        copy::SAMPLE_TASKS
    }
}

/// Each phase's word, the same on both headers.
pub(crate) fn phase_word(phase: Phase) -> &'static str {
    match phase {
        Phase::Running => copy::TASK_RUNNING,
        Phase::Asking => copy::TASK_ASKING,
        Phase::Queued => copy::TASK_QUEUED,
        Phase::Done => copy::AGENT_DONE,
        Phase::Failed => copy::AGENT_FAILED,
        Phase::Stopped => copy::AGENT_STOPPED,
        Phase::Resting => copy::AGENT_IDLE,
        Phase::Unreadable => copy::AGENT_UNREADABLE,
    }
}

/// One count of a header: `2 running`, `1 failed`, or compactly `● 2`,
/// `✗ 1`.
#[derive(Clone, Debug)]
pub(crate) struct Count {
    phase: Phase,
    n: usize,
    word: &'static str,
    style: Style,
}

/// How many of `words` say each state, in the order a header shows them:
/// what runs, in the terminal's foreground; who asks, in magenta; what
/// failed, in red, as the one that asks for a look; then, dim, what is
/// queued, done, stopped, idle, saved, or unreadable. Counts of none are
/// left out.
pub(crate) fn counts(words: impl Iterator<Item = &'static str>, look: Look) -> Vec<Count> {
    let slot = |phase, style| Count {
        phase,
        n: 0,
        word: phase_word(phase),
        style,
    };
    let mut slots = [
        slot(Phase::Running, Style::new()),
        slot(Phase::Asking, fg(Color::Magenta, look.tones)),
        slot(Phase::Failed, transcript::red(look)),
        slot(Phase::Queued, dim()),
        slot(Phase::Done, dim()),
        slot(Phase::Stopped, dim()),
        slot(Phase::Resting, dim()),
        Count {
            word: copy::AGENT_SAVED,
            ..slot(Phase::Resting, dim())
        },
        slot(Phase::Unreadable, dim()),
    ];
    for word in words {
        if let Some(slot) = slots.iter_mut().find(|slot| slot.word == word) {
            slot.n += 1;
        }
    }
    slots.into_iter().filter(|slot| slot.n > 0).collect()
}

/// Counts merged by [`Phase`] so compact mark counts (`● 2  ✗ 1  ✓ 2`)
/// never repeat the same mark (such as idle and saved both using `○`).
fn mark_counts(counts: &[Count]) -> Vec<Count> {
    let mut merged: Vec<Count> = Vec::with_capacity(counts.len());
    for count in counts {
        if let Some(prev) = merged.iter_mut().find(|c| c.phase == count.phase) {
            prev.n += count.n;
        } else {
            merged.push(count.clone());
        }
    }
    merged
}

/// Fewest cells a header keeps of the named task's command or activity, or
/// of its name; with less, they give way whole.
const FLEX_MIN: usize = 8;

/// The task a header names after its counts.
#[derive(Clone, Debug)]
struct Named {
    phase: Phase,
    name: String,
    what: String,
    time: Option<String>,
}

/// A header row, the standing row's or the crew panel's.
#[derive(Clone, Debug)]
pub(crate) struct Header<'a> {
    pub label: &'static str,
    /// The model every listed agent runs, after the label.
    pub model: Option<String>,
    pub counts: Vec<Count>,
    /// Tasks at work, or agents, that the rows under the header leave out.
    pub hidden: usize,
    named: Option<Named>,
    /// What stands at the right end, such as the key that opens the rest.
    pub tail: Option<&'a str>,
}

impl<'a> Header<'a> {
    /// A header that names no task.
    pub(crate) fn new(label: &'static str, counts: Vec<Count>, tail: Option<&'a str>) -> Self {
        Self {
            label,
            model: None,
            counts,
            hidden: 0,
            named: None,
            tail,
        }
    }
}

/// The parts of a header a width keeps.
#[derive(Clone, Copy, Debug)]
struct Kept {
    label: bool,
    model: bool,
    /// When true, counts render as compact marks (`● 2  ✗ 1  ✓ 2`) instead
    /// of words (`2 running · 1 failed · 2 done`).
    marks: bool,
    /// Counts other than the first and the failed one kept in marks mode.
    extras: usize,
    hidden: bool,
    named: bool,
    /// The named task's command or activity, and its time.
    what: bool,
    time: bool,
    /// Whether the named task's name may be cut to fit.
    cut_name: bool,
    /// Whether the first count is kept alongside a failed count. Only set
    /// false as a last resort when both cannot fit in the terminal width.
    first: bool,
}

/// The header's left part and its tail, which ends the row, `width` cells
/// between them; nothing but the tail with nothing to count.
///
/// Narrower, it gives up its parts whole in a defined order: the model;
/// then the named task's command or activity, which first shrinks to
/// [`FLEX_MIN`] cells; then the counts' words, for marks (`● 2  ✗ 1  ✓ 2`);
/// then the named task's time, and the task itself, its name cut before it
/// goes. Without it the counts have their words again where those fit; then
/// marks; then `+N more` goes; then the label; then counts from the end,
/// but for the first and the failed one. The failed count is never lost
/// while it fits: on a row too narrow for it beside the tail, the tail
/// gives way first.
pub(crate) fn header(header: &Header, width: usize, look: Look) -> (Line<'static>, Line<'static>) {
    let tail = header
        .tail
        .map_or_else(Line::default, |text| Line::styled(one_line(text), dim()));
    if header.counts.is_empty() {
        return (Line::default(), tail);
    }
    let compact = mark_counts(&header.counts);
    let failed_at = compact
        .iter()
        .position(|count| count.phase == Phase::Failed)
        .filter(|at| *at > 0);
    let mut kept = Kept {
        label: true,
        model: header.model.is_some(),
        marks: false,
        extras: compact.len() - 1 - usize::from(failed_at.is_some()),
        hidden: header.hidden > 0,
        named: header.named.is_some(),
        what: true,
        time: true,
        cut_name: false,
        first: true,
    };
    let mut levels = vec![kept];
    if kept.model {
        kept.model = false;
        levels.push(kept);
    }
    if kept.named {
        kept.what = false;
        levels.push(kept);
        let mut brief = Kept {
            marks: true,
            ..kept
        };
        levels.push(brief);
        brief.time = false;
        levels.push(brief);
        brief.cut_name = true;
        levels.push(brief);
        kept.named = false;
        levels.push(kept);
    }
    kept.marks = true;
    levels.push(kept);
    if kept.hidden {
        kept.hidden = false;
        levels.push(kept);
    }
    kept.label = false;
    levels.push(kept);
    while kept.extras > 0 {
        kept.extras -= 1;
        levels.push(kept);
    }
    let beside = match tail.width() {
        0 => width,
        cells => width.saturating_sub(cells + 2),
    };
    let fitted = |kept: Kept, room: usize| {
        let (counts, failed_at) = if kept.marks {
            (&compact, failed_at)
        } else {
            (&header.counts, None)
        };
        header_row(header, counts, failed_at, kept, room, look)
    };
    for (room, tail) in [(beside, tail), (width, Line::default())] {
        if let Some(line) = levels.iter().find_map(|kept| fitted(*kept, room)) {
            return (line, tail);
        }
    }
    // Last resort when even first + failed cannot fit in `width`: keep the
    // failed count alone.
    kept.first = failed_at.is_none();
    (fitted(kept, width).unwrap_or_default(), Line::default())
}

/// The header with the parts `kept` keeps, or `None` when they do not fit
/// in `room`.
fn header_row(
    header: &Header,
    counts: &[Count],
    failed_at: Option<usize>,
    kept: Kept,
    room: usize,
    look: Look,
) -> Option<Line<'static>> {
    let mut head = Vec::new();
    if kept.label {
        // Once nothing runs or asks for a look, the whole row is dim: what
        // finished stays in reach.
        let quiet = counts.iter().all(|count| count.phase.at_rest());
        head.push(Span::styled(
            header.label,
            if quiet { dim() } else { bold() },
        ));
    }
    if kept.model
        && let Some(model) = &header.model
    {
        head.push(Span::styled(format!("{}{model}", copy::STATUS_SEP), dim()));
    }
    let mut extras = kept.extras;
    let mut shown = 0;
    for (i, count) in counts.iter().enumerate() {
        let keep = if !kept.marks {
            true
        } else if i == 0 {
            kept.first
        } else if Some(i) == failed_at {
            true
        } else if extras > 0 {
            extras -= 1;
            true
        } else {
            false
        };
        if !keep {
            continue;
        }
        if shown > 0 && !kept.marks {
            head.push(Span::styled(copy::STATUS_SEP, dim()));
        } else if !head.is_empty() {
            head.push(Span::raw("  "));
        }
        if kept.marks {
            head.push(mark(count.phase, look));
            head.push(Span::raw(" "));
            head.push(Span::styled(count.n.to_string(), count.style));
        } else {
            head.push(Span::styled(
                format!("{} {}", count.n, count.word),
                count.style,
            ));
        }
        shown += 1;
    }
    if kept.hidden {
        head.push(Span::styled(
            format!("  +{} {}", header.hidden, copy::MORE),
            dim(),
        ));
    }
    // The named task, separated visually from the counts: its mark and
    // name, `failed` for a failure, its command or activity, and its time.
    // One of them takes what room the others leave.
    let mut tail = Vec::new();
    let mut flex: Option<(String, Style)> = None;
    if let Some(named) = header.named.as_ref().filter(|_| kept.named) {
        let sep = if look.classic { " | " } else { " │ " };
        head.extend([
            Span::styled(sep, dim()),
            mark(named.phase, look),
            Span::raw(" "),
        ]);
        let word = (named.phase == Phase::Failed).then(|| {
            Span::styled(
                format!(" {}", phase_word(Phase::Failed)),
                transcript::red(look),
            )
        });
        let name = cut(&named.name, NAME_MAX);
        if kept.cut_name {
            flex = Some((name, bold()));
            tail.extend(word);
        } else {
            head.push(Span::styled(name, bold()));
            head.extend(word);
            if kept.what && !named.what.is_empty() {
                head.push(Span::raw("  "));
                flex = Some((named.what.clone(), Style::new()));
            }
        }
        if kept.time
            && let Some(time) = &named.time
        {
            tail.push(Span::styled(format!("  {time}"), dim()));
        }
    }
    let fixed = Line::from(head.clone()).width() + Line::from(tail.clone()).width();
    if fixed > room {
        return None;
    }
    if let Some((text, style)) = flex {
        let cells = room - fixed;
        if cells < FLEX_MIN.min(text.width()) {
            return None;
        }
        head.push(Span::styled(cut(&text, cells), style));
    }
    head.extend(tail);
    Some(Line::from(head))
}

/// The row under the composer: the label, how many tasks run and how many
/// failed or finished, then (separated by a dim bar) the `named` task, its
/// mark, name or id, command or activity, and time; with `tail`, such as
/// the key that opens the tray, dim at the right ([`header`] says how it
/// gives way). `hidden` running tasks are at work but have no row under it.
#[allow(clippy::too_many_arguments)]
pub fn standing(
    tasks: &[Task],
    named: Option<Task>,
    hidden: usize,
    clock: Clock,
    width: usize,
    look: Look,
    live: bool,
    tail: Option<&str>,
) -> (Line<'static>, Line<'static>) {
    let counts = counts(tasks.iter().map(|task| task.count_word()), look);
    let named = named.map(|task| Named {
        phase: task.phase(),
        name: one_line(task.name()),
        what: one_line(&task.what()),
        // A failure says what went wrong; how long it took is the list's.
        time: task.time(clock).filter(|_| task.phase() == Phase::Running),
    });
    header(
        &Header {
            hidden,
            named,
            ..Header::new(label(live), counts, tail)
        },
        width,
        look,
    )
}

/// `text` cut to `cells`, its ellipsis right after the last cell kept that
/// is not a space.
pub(crate) fn cut(text: &str, cells: usize) -> String {
    let cut = fit(text, cells);
    match cut.strip_suffix('…') {
        Some(kept) if kept.ends_with(' ') => format!("{}…", kept.trim_end()),
        _ => cut,
    }
}

/// `text` cut to `cells` as [`cut`] cuts it, then padded to them.
fn padded(text: &str, cells: usize) -> String {
    let cut = cut(text, cells);
    let fill = cells.saturating_sub(cut.width());
    format!("{cut}{}", " ".repeat(fill))
}

/// Cells between a row's end and the terminal's, where the headers and the
/// box's contents end too.
pub(crate) const MARGIN: usize = 2;
/// Cells before a row's name: the selection pointer, or the margin, and
/// the mark, each with the cell after it.
const LEAD: usize = 4;
const GAP: usize = 2;
/// The name column's fewest cells before the state word and the time give
/// way, its fewest before the command or model gives way, and its most.
const NAME_MIN: usize = 6;
const NAME_SHARE: usize = 12;
const NAME_MAX: usize = 24;
/// The fewest cells of a command or model worth showing.
const WHAT_MIN: usize = 6;

/// Rows listed at most under a header; more are counted on it.
pub const MAX_ROWS: usize = 3;
/// The fewest columns that take rows under a header.
pub(crate) const MIN_COLUMNS: usize = 12;
const MODEL_MAX: usize = 24;
/// The fewest cells of activity beside a model column.
const MODEL_WHAT_MIN: usize = 20;

/// The columns of the rows under a header, the crew's agents or the running
/// tasks: the mark, the name, the model when agents differ in it, what it
/// is doing now, and the time, flush right; each `None` once it has given
/// way. The model goes first, then what it is doing, then the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Panel {
    /// The cells a row takes, its margin left out.
    end: usize,
    pub name: usize,
    pub model: Option<usize>,
    pub what: Option<usize>,
    time: Option<usize>,
}

impl Panel {
    pub(crate) fn new(
        names: &[String],
        models: &[Option<String>],
        times: &[Option<String>],
        width: usize,
    ) -> Self {
        let widest =
            |texts: &[Option<String>]| texts.iter().flatten().map(|text| text.width()).max();
        let end = width.saturating_sub(MARGIN);
        let time = widest(times).filter(|cells| end >= LEAD + 4 + GAP + cells);
        let avail = end.saturating_sub(LEAD + time.map_or(0, |cells| GAP + cells));
        let name_full = names
            .iter()
            .map(|name| name.width())
            .max()
            .unwrap_or(0)
            .min(NAME_MAX)
            .min(avail);
        let mut name = name_full;
        if avail >= 12 {
            name = name.min((avail / 2).max(NAME_MIN));
        }
        let rest = avail - name;
        let model = widest(models)
            .map(|cells| cells.min(MODEL_MAX))
            .filter(|cells| rest >= GAP + cells + GAP + MODEL_WHAT_MIN);
        let what = (rest - model.map_or(0, |cells| GAP + cells))
            .checked_sub(GAP)
            .filter(|cells| *cells >= WHAT_MIN);
        if what.is_none() {
            name = name_full;
        }
        Self {
            end,
            name,
            model,
            what,
            time,
        }
    }

    /// One row. `name` and `what` are already cut to their columns.
    pub(crate) fn row(
        &self,
        mark: Span<'static>,
        name: Vec<Span<'static>>,
        model: &str,
        what: Vec<Span<'static>>,
        time: Option<&str>,
    ) -> Line<'static> {
        let mut line = Line::from(vec![Span::raw("  "), mark, Span::raw(" ")]);
        let to = |line: &mut Line<'static>, cells: usize| {
            let fill = cells.saturating_sub(line.width());
            line.push_span(Span::raw(" ".repeat(fill)));
        };
        line.extend(name);
        let mut at = LEAD + self.name;
        if let Some(cells) = self.model {
            to(&mut line, at + GAP);
            line.push_span(Span::styled(cut(model, cells), dim()));
            at += GAP + cells;
        }
        if self.what.is_some() {
            to(&mut line, at + GAP);
            line.extend(what);
        }
        if let (Some(_), Some(time)) = (self.time, time) {
            to(&mut line, self.end.saturating_sub(time.width()));
            line.push_span(Span::styled(time.to_owned(), dim()));
        }
        line
    }
}

/// The rows the running tasks want under the standing row: one each up to
/// [`MAX_ROWS`], and none for a single one, which the standing row names.
pub fn wanted_rows(running: usize, width: usize) -> usize {
    if running < 2 || width < MIN_COLUMNS {
        0
    } else {
        running.min(MAX_ROWS)
    }
}

/// The first `rows` of the `running` tasks, one row each in the crew
/// panel's columns ([`Panel`]).
pub fn running_rows(
    running: &[Task],
    rows: usize,
    clock: Clock,
    width: usize,
    look: Look,
) -> Vec<Line<'static>> {
    let shown = &running[..rows.min(running.len())];
    let names: Vec<String> = shown.iter().map(|task| one_line(task.name())).collect();
    let times: Vec<Option<String>> = shown.iter().map(|task| task.time(clock)).collect();
    let panel = Panel::new(&names, &[], &times, width);
    shown
        .iter()
        .zip(names.iter().zip(&times))
        .map(|(task, (name, time))| {
            let what = cut(&one_line(&task.what()), panel.what.unwrap_or(0));
            panel.row(
                mark(task.phase(), look),
                vec![Span::styled(cut(name, panel.name), bold())],
                "",
                vec![Span::raw(what)],
                time.as_deref(),
            )
        })
        .collect()
}

/// The list's columns: the name's cells, then the command or model's, the
/// state word's, and the time's, each `None` once it has given way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Columns {
    name: usize,
    what: Option<usize>,
    word: Option<usize>,
    time: Option<usize>,
}

/// The columns every row shares at `end` cells. The name takes what its
/// longest needs, up to [`NAME_MAX`], and the command or model the rest;
/// short of room, the name gives up cells down to half the room, but not
/// below [`NAME_SHARE`], then the command gives way and the name takes its
/// room, then the time and the state word go, so a name keeps
/// [`NAME_MIN`] cells where any fit. Once the state word has gone, the
/// name takes the row: the mark still says how the task is doing.
fn columns(tasks: &[Task], clock: Clock, end: usize) -> Columns {
    let widest = |cells: &mut dyn Iterator<Item = usize>| cells.max().unwrap_or(0);
    let name_full = widest(&mut tasks.iter().map(|task| one_line(task.name()).width()));
    let word_full = widest(&mut tasks.iter().map(|task| task.word().width()));
    let time_full = tasks
        .iter()
        .filter_map(|task| task.time(clock))
        .map(|time| time.width())
        .max();
    let name_least = NAME_MIN.min(name_full);
    let right = |word: Option<usize>, time: Option<usize>| {
        word.map_or(0, |w| w + GAP) + time.map_or(0, |w| w + GAP)
    };
    let (word, time) = [(true, true), (true, false)]
        .into_iter()
        .map(|(with_word, with_time)| {
            (
                with_word.then_some(word_full),
                time_full.filter(|_| with_time),
            )
        })
        .find(|(word, time)| end.saturating_sub(LEAD + right(*word, *time)) >= name_least)
        .unwrap_or((None, None));
    let avail = end.saturating_sub(LEAD + right(word, time));
    let mut name = name_full.min(NAME_MAX);
    if avail < name + GAP + WHAT_MIN {
        name = name.min((avail.saturating_sub(GAP) / 2).max(NAME_SHARE));
    }
    let what = word
        .and(avail.checked_sub(name + GAP))
        .filter(|cells| *cells >= WHAT_MIN);
    if what.is_none() {
        name = avail;
    }
    Columns {
        name,
        what,
        word,
        time,
    }
}

/// The tray's list, its rows, and what the tray keeps in view.
#[derive(Debug, Default)]
pub struct Listed {
    pub lines: Vec<Line<'static>>,
    /// The rows that hold the selected task: its row, its detail row, and
    /// its group's label when it is first in its group.
    pub selected: Option<Range<usize>>,
    /// Blank rows the tray keeps under the list, so its height holds while
    /// the selection moves onto a task without a detail row.
    pub reserve: usize,
    /// The line of each task's row, so a tray too short for the list counts
    /// the tasks it leaves out rather than its labels and detail rows.
    pub rows: Vec<usize>,
}

/// The tasks as one list `width` cells wide: each group under a dim
/// counted label, one row per task, `selected` marked with the pointer and
/// followed by its detail row when it adds information not already shown on
/// the row. Every row shares the same columns: the pointer, the mark, the
/// name or id, the dim detail (command or agent activity/summary), and,
/// flush right, the state word and the time where one is known.
pub fn list(
    tasks: &[Task],
    selected: Option<&TaskId>,
    clock: Clock,
    width: usize,
    look: Look,
    live: bool,
) -> Listed {
    let chosen = self::selected(tasks, selected).map(Task::id);
    let end = width.saturating_sub(MARGIN);
    let cols = columns(tasks, clock, end);
    let pointer = if look.classic { ">" } else { "▸" };
    let agent_count = tasks.iter().filter(|t| t.group() == Group::Agents).count();
    let shell_count = tasks.iter().filter(|t| t.group() == Group::Shells).count();
    let mut listed = Listed::default();
    let mut group = None;
    let mut first_group = true;
    let mut detail_somewhere = false;
    let mut detail_shown = false;
    for task in tasks.iter().copied() {
        let picked = chosen.as_ref().is_some_and(|id| task.is(id));
        // A group's first task keeps its label in view with it.
        let start = listed.lines.len();
        if group != Some(task.group()) {
            group = Some(task.group());
            let count = match task.group() {
                Group::Agents => agent_count,
                Group::Shells => shell_count,
            };
            listed
                .lines
                .push(group_label(task.group(), count, first_group, end, live));
            first_group = false;
        }
        listed.rows.push(listed.lines.len());
        listed
            .lines
            .push(row(task, picked, pointer, cols, end, clock, look));
        let detail = extra_detail(task, cols, end, clock);
        detail_somewhere |= detail.is_some();
        if picked {
            if let Some(detail) = detail {
                detail_shown = true;
                listed.lines.push(Line::from(vec![
                    Span::raw(" ".repeat(LEAD)),
                    Span::styled(fit(&detail, end.saturating_sub(LEAD)), dim()),
                ]));
            }
            listed.selected = Some(start..listed.lines.len());
        }
    }
    listed.reserve = usize::from(detail_somewhere && !detail_shown);
    listed
}

/// The tasks list's key hints, dim, drawn as the tray's last row.
pub fn list_footer(width: usize) -> Option<Line<'static>> {
    let room = width.saturating_sub(MARGIN + GAP);
    if room == 0 {
        return None;
    }
    let text = if copy::TASKS_LIST_KEYS.width() <= room {
        copy::TASKS_LIST_KEYS.to_owned()
    } else if copy::TASKS_LIST_KEYS_SHORT.width() <= room {
        copy::TASKS_LIST_KEYS_SHORT.to_owned()
    } else {
        fit(copy::TASKS_LIST_KEYS_SHORT, room)
    };
    (!text.is_empty()).then(|| Line::styled(format!("  {text}"), dim()))
}

/// Extra detail shown under a selected task: a shell's newest output line,
/// or an agent's closing words when they did not fit whole in the row's
/// detail column.
fn extra_detail(task: Task, cols: Columns, end: usize, clock: Clock) -> Option<String> {
    let detail = task.detail()?;
    if let Task::Agent(_) = task
        && let Some(what_w) = row_what_width(task, cols, end, clock)
        && detail.width() <= what_w
    {
        return None;
    }
    Some(detail)
}

/// Width of the `what` column for `task`, when the list draws one.
fn row_what_width(task: Task, cols: Columns, end: usize, clock: Clock) -> Option<usize> {
    cols.what?;
    let word_w = cols.word?;
    let time_w = cols
        .time
        .filter(|_| task.time(clock).is_some())
        .map_or(0, |tw| GAP + tw);
    let right_w = word_w + time_w;
    Some(end.saturating_sub(LEAD + cols.name + GAP + GAP + right_w))
}

/// A group's dim label with its count, and a single note where needed: that
/// shells stop when Bake exits, or (on the first group only) that the
/// preview's tasks are samples.
fn group_label(
    group: Group,
    count: usize,
    first_group: bool,
    end: usize,
    live: bool,
) -> Line<'static> {
    let (base, note) = match (group, live) {
        (Group::Agents, true) => (copy::TASKS_AGENTS, None),
        (Group::Shells, true) => (copy::TASKS_SHELLS, Some(copy::TASKS_SHELLS_NOTE)),
        (Group::Agents, false) => (
            copy::TASKS_AGENTS,
            first_group.then_some(copy::TASKS_SAMPLES_NOTE),
        ),
        (Group::Shells, false) => (
            copy::TASKS_SHELLS,
            first_group.then_some(copy::TASKS_SAMPLES_NOTE),
        ),
    };
    let name = format!("{base} {count}");
    let mut text = name.clone();
    if let Some(note) = note
        && GAP + name.width() + copy::STATUS_SEP.width() + note.width() <= end
    {
        text = format!("{name}{}{note}", copy::STATUS_SEP);
    }
    Line::styled(format!("  {}", fit(&text, end.saturating_sub(GAP))), dim())
}

/// One task's row in `cols`, right-aligned flush to `end`.
#[allow(clippy::too_many_arguments)]
fn row(
    task: Task,
    picked: bool,
    pointer: &str,
    cols: Columns,
    end: usize,
    clock: Clock,
    look: Look,
) -> Line<'static> {
    let time = cols
        .time
        .and_then(|tw| task.time(clock).map(|text| (text, tw)));
    let right_w = cols
        .word
        .map_or(0, |ww| ww + time.as_ref().map_or(0, |(_, tw)| GAP + *tw));
    let name_w = if cols.what.is_some() || cols.word.is_none() {
        cols.name
    } else {
        end.saturating_sub(LEAD + GAP + right_w)
    };
    let mut spans = vec![
        if picked {
            Span::styled(format!("{pointer} "), accent(look.tones))
        } else {
            Span::raw("  ")
        },
        mark(task.phase(), look),
        Span::raw(" "),
        Span::styled(
            padded(&one_line(task.name()), name_w),
            if picked {
                accent(look.tones)
            } else {
                Style::new()
            },
        ),
    ];
    if let Some(cells) = row_what_width(task, cols, end, clock) {
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.push(Span::styled(
            padded(&one_line(&task.what()), cells),
            if picked { Style::new() } else { dim() },
        ));
    }
    if let Some(cells) = cols.word {
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.push(Span::styled(pad_start(&task.word(), cells), dim()));
    }
    if let Some((text, cells)) = time {
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.push(Span::styled(pad_start(&text, cells), dim()));
    }
    Line::from(spans)
}

#[cfg(test)]
pub(crate) mod samples {
    //! Tasks for the view's tests, as a runtime would report them.

    use std::time::Duration;

    use crate::agents::{Agent, AgentState, Ended};
    use crate::jobs::{BackgroundJob, JobState};

    pub fn agent(id: &str, name: &str, state: AgentState) -> Agent {
        Agent {
            id: id.into(),
            name: name.into(),
            state,
            route: Some("faux/faux-2".into()),
            detail: None,
            elapsed: None,
            file: None,
        }
    }

    pub fn shell(id: &str, command: &str, state: JobState, seconds: u64) -> BackgroundJob {
        BackgroundJob {
            id: id.into(),
            command: command.into(),
            state,
            elapsed: Duration::from_secs(seconds),
            output: String::new(),
            omitted_bytes: 0,
        }
    }

    /// One agent of each outcome and one at work, in start order.
    pub fn mixed() -> Vec<Agent> {
        let mut done = agent(
            "reviewer",
            "Review the diff",
            AgentState::Idle(Some(Ended::Completed)),
        );
        done.detail = Some("The change reads well.".into());
        let mut failed = agent(
            "tester",
            "Run the tests",
            AgentState::Saved(Some(Ended::Failed)),
        );
        failed.detail = Some("The request failed.".into());
        vec![
            done,
            failed,
            agent("explorer", "Explore auth", AgentState::Working),
        ]
    }

    /// A finished shell and a running one, in start order.
    pub fn shells() -> Vec<BackgroundJob> {
        let mut built = shell(
            "bash-1",
            "cargo build",
            JobState::Completed(Some("exit code: 0".into())),
            41,
        );
        built.output = "Compiling bake\nFinished release\n".into();
        let mut dev = shell("bash-2", "bun run dev", JobState::Running, 72);
        dev.output = "ready in 312 ms\n".into();
        vec![built, dev]
    }
}

#[cfg(test)]
mod tests {
    use super::samples::{agent, mixed, shell, shells};
    use super::*;

    fn look(tones: Tones, classic: bool, lit: bool) -> Look {
        Look {
            tones,
            classic,
            lit,
            mermaid: crate::mermaid::Mermaid::Streaming,
        }
    }

    fn plain() -> Look {
        look(Tones::None, false, true)
    }

    fn text(line: &Line<'_>) -> String {
        line.to_string()
    }

    // Every phase keeps its own shape without colour and in ASCII, and in
    // colour a task's mark is the transcript's call mark for that state.
    #[test]
    fn marks_are_the_transcripts_and_tell_phases_apart_without_colour() {
        let phases = [
            Phase::Running,
            Phase::Asking,
            Phase::Queued,
            Phase::Done,
            Phase::Failed,
            Phase::Stopped,
            Phase::Resting,
            Phase::Unreadable,
        ];
        for classic in [false, true] {
            let shapes: Vec<String> = phases
                .iter()
                .map(|phase| {
                    mark(*phase, look(Tones::None, classic, true))
                        .content
                        .into_owned()
                })
                .collect();
            let expected = if classic {
                ["*", "?", "~", "+", "x", "/", "o", "!"]
            } else {
                ["●", "?", "◌", "✓", "✗", "⊘", "○", "!"]
            };
            assert_eq!(shapes, expected, "classic {classic}");
            for shape in &shapes {
                assert_eq!(shape.width(), 1, "{shape}");
            }
        }
        let lit = look(Tones::TrueColor, false, true);
        for (phase, state) in [
            (Phase::Running, CallState::Running),
            (Phase::Done, CallState::Done),
            (Phase::Failed, CallState::Failed),
        ] {
            let call = transcript::mark_of(state, lit);
            let task = mark(phase, lit);
            assert_eq!((task.content.as_ref(), task.style), (call.0, call.1));
        }
    }

    #[test]
    fn phases_and_words_follow_each_kind() {
        let cases = [
            (AgentState::Starting, Phase::Running, "starting"),
            (AgentState::Working, Phase::Running, "running"),
            (AgentState::Idle(None), Phase::Resting, "idle"),
            (AgentState::Saved(None), Phase::Resting, "saved"),
            (
                AgentState::Idle(Some(Ended::Completed)),
                Phase::Done,
                "done",
            ),
            (
                AgentState::Saved(Some(Ended::Failed)),
                Phase::Failed,
                "failed",
            ),
            (
                AgentState::Idle(Some(Ended::Stopped)),
                Phase::Stopped,
                "stopped",
            ),
            (AgentState::Unavailable, Phase::Unreadable, "unreadable"),
        ];
        for (state, phase, word) in cases {
            let agent = agent("a", "A", state);
            let task = Task::Agent(&agent);
            assert_eq!(
                (task.phase(), task.word().as_str()),
                (phase, word),
                "{state:?}"
            );
        }
        let cases = [
            (JobState::Running, Phase::Running, "running"),
            (JobState::Stopping, Phase::Running, "stopping"),
            (
                JobState::Completed(Some("exit code: 0".into())),
                Phase::Done,
                "exit 0",
            ),
            (
                JobState::Completed(Some("exit code: 2".into())),
                Phase::Failed,
                "exit 2",
            ),
            (JobState::Failed(None), Phase::Failed, "failed"),
            (JobState::Killed(None), Phase::Stopped, "stopped"),
        ];
        for (state, phase, word) in cases {
            let job = shell("bash-1", "x", state.clone(), 1);
            let task = Task::Shell(&job);
            assert_eq!(
                (task.phase(), task.word().as_str()),
                (phase, word),
                "{state:?}"
            );
        }
        let done = agent("a", "A", AgentState::Idle(Some(Ended::Completed)));
        assert_eq!(Task::Agent(&done).what(), "faux/faux-2");
        let mut with_detail = done.clone();
        with_detail.detail = Some("Checked auth flow.".into());
        assert_eq!(Task::Agent(&with_detail).what(), "Checked auth flow.");
        let working = agent("a", "A", AgentState::Working);
        assert_eq!(Task::Agent(&working).what(), "faux/faux-2");
    }

    // Agents come first, then shells; in each group the running ones lead,
    // newest first, and selection falls back to the first task.
    #[test]
    fn the_order_puts_running_tasks_first_in_each_group() {
        let agents = mixed();
        let jobs = shells();
        let tasks = order(&agents, &jobs);
        let ids: Vec<TaskId> = tasks.iter().map(|task| task.id()).collect();
        assert_eq!(
            ids,
            [
                TaskId::Agent("explorer".into()),
                TaskId::Agent("tester".into()),
                TaskId::Agent("reviewer".into()),
                TaskId::Shell("bash-2".into()),
                TaskId::Shell("bash-1".into()),
            ]
        );
        let gone = TaskId::Shell("bash-9".into());
        assert_eq!(
            selected(&tasks, Some(&gone)).map(Task::id),
            Some(ids[0].clone())
        );
        assert_eq!(
            first_of(&tasks, Group::Shells).map(Task::id),
            Some(ids[3].clone())
        );
        let only_shells = order(&[], &jobs);
        assert_eq!(
            first_of(&only_shells, Group::Agents).map(Task::id),
            Some(ids[3].clone())
        );
    }

    fn lines(listed: &Listed) -> Vec<String> {
        listed.lines.iter().map(text).collect()
    }

    // Bake: one list holds both kinds under quiet group labels, every row
    // in the same columns, the selected one followed by its detail.
    #[test]
    fn the_list_aligns_both_kinds_in_one_set_of_columns() {
        let agents = mixed();
        let jobs = shells();
        let tasks = order(&agents, &jobs);
        let listed = list(&tasks, None, Clock::default(), 80, plain(), true);
        // The pointer hangs in the margin, so every mark lines up with the
        // labels, and rows end two cells short of the edge, as the box's
        // contents do.
        assert_eq!(
            lines(&listed),
            [
                "  Agents 3",
                "▸ ● Explore auth     faux/faux-2                                       running",
                "  ✗ Run the tests    The request failed.                                failed",
                "  ✓ Review the diff  The change reads well.                               done",
                "  Shells 2 · they stop when Bake exits",
                "  ● bash-2           bun run dev                               running  1m 12s",
                "  ✓ bash-1           cargo build                                exit 0     41s",
            ]
        );
        assert_eq!(listed.selected, Some(0..2));
        // A working agent has no detail row; a shell has one, so the tray
        // keeps a row for it.
        assert_eq!(listed.reserve, 1);
        let one = TaskId::Shell("bash-1".into());
        let listed = list(&tasks, Some(&one), Clock::default(), 80, plain(), true);
        let rows = lines(&listed);
        assert_eq!(
            rows[6],
            "▸ ✓ bash-1           cargo build                                exit 0     41s"
        );
        assert_eq!(rows[7], "    Finished release");
        assert_eq!((listed.selected, listed.reserve), (Some(6..8), 0));
        // A selected group's first task keeps its label in view.
        let listed = list(
            &tasks,
            Some(&TaskId::Shell("bash-2".into())),
            Clock::default(),
            80,
            plain(),
            true,
        );
        assert_eq!(listed.selected, Some(4..7));
        // The preview notes samples once on the first group only.
        let preview = lines(&list(&tasks, None, Clock::default(), 80, plain(), false));
        assert_eq!(preview[0], "  Agents 3 · samples, nothing runs");
        assert_eq!(preview[4], "  Shells 2");
    }

    // From 40 to 160 columns every row fits, keeps its columns, and gives
    // way whole: the name shrinks toward half the room, then the command or
    // model goes and the name takes its room back, then the time and the
    // state word go.
    #[test]
    fn rows_fit_every_width_and_give_way_whole() {
        let agents = mixed();
        let jobs = shells();
        let tasks = order(&agents, &jobs);
        for width in (0..=160).chain([400]) {
            for classic in [false, true] {
                let listed = list(
                    &tasks,
                    None,
                    Clock::default(),
                    width,
                    look(Tones::Ansi, classic, true),
                    true,
                );
                for line in &listed.lines {
                    assert!(
                        line.width() <= width.max(LEAD + 1),
                        "{width}: {:?}",
                        text(line)
                    );
                }
            }
        }
        let at_width = |width| lines(&list(&tasks, None, Clock::default(), width, plain(), true));
        assert_eq!(
            at_width(60)[1..4],
            [
                "▸ ● Explore auth     faux/faux-2                   running",
                "  ✗ Run the tests    The request failed.            failed",
                "  ✓ Review the diff  The change reads well.           done",
            ]
        );
        assert_eq!(
            at_width(60)[5],
            "  ● bash-2           bun run dev           running  1m 12s"
        );
        assert_eq!(at_width(40)[1], "▸ ● Explore auth               running");
        assert_eq!(at_width(40)[5], "  ● bash-2             running  1m 12s");
        assert_eq!(at_width(30)[1], "▸ ● Explore auth     running");
        assert_eq!(at_width(30)[5], "  ● bash-2   running  1m 12s");
        assert_eq!(at_width(20)[1], "▸ ● Explore auth  ");
        assert_eq!(at_width(20)[5], "  ● bash-2        ");
        assert_eq!(
            at_width(160)[1],
            format!("▸ ● Explore auth     faux/faux-2{}running", " ".repeat(119))
        );
        // A shell's id is short, so its command keeps the room an agent's
        // long name would take.
        let jobs = shells();
        let only = order(&[], &jobs);
        assert_eq!(
            lines(&list(&only, None, Clock::default(), 40, plain(), true))[1],
            "▸ ● bash-2  bun run…   running  1m 12s"
        );
        // The tray footer fits wide, short, and narrow widths without panicking.
        assert_eq!(
            text(&list_footer(60).unwrap()),
            "  ↑↓ select · Enter open · x stop · Esc close"
        );
        assert_eq!(text(&list_footer(30).unwrap()), "  ↑↓ · Enter · x · Esc");
        assert!(list_footer(0).is_none());
        for width in 0..=160 {
            if let Some(footer) = list_footer(width) {
                assert!(footer.width() <= width, "{width}: {:?}", text(&footer));
            }
        }
    }

    #[test]
    fn untrusted_names_commands_and_output_reach_no_control_character() {
        let mut job = shell(
            "bash-\u{1b}[2J1",
            "printf 'a\rb'\u{7}\u{1b}]0;x\u{7}",
            JobState::Running,
            1,
        );
        job.output = "ok\n\u{1b}[31mred\u{1b}[0m\tdone\r\n".into();
        let mut child = agent(
            "a\u{9b}",
            "name\u{1b}[H",
            AgentState::Idle(Some(Ended::Failed)),
        );
        child.detail = Some("bad\u{1b}[2J\nthing\u{7}".into());
        let jobs = [job];
        let agents = [child];
        let tasks = order(&agents, &jobs);
        for id in [
            TaskId::Agent("a\u{9b}".into()),
            TaskId::Shell("bash-\u{1b}[2J1".into()),
        ] {
            for width in [0, 10, 40, 80] {
                let listed = list(&tasks, Some(&id), Clock::default(), width, plain(), true);
                let (row, _) = standing(
                    &tasks,
                    tasks.first().copied(),
                    0,
                    Clock::default(),
                    width,
                    plain(),
                    true,
                    Some(copy::TASKS_KEY),
                );
                for line in listed.lines.iter().chain([&row]) {
                    let shown = text(line);
                    assert!(!shown.chars().any(char::is_control), "{shown:?}");
                }
            }
        }
        let listed = list(
            &tasks,
            Some(&TaskId::Shell("bash-\u{1b}[2J1".into())),
            Clock::default(),
            80,
            plain(),
            true,
        );
        assert_eq!(lines(&listed).last().unwrap(), "    red    done");
        let listed = list(
            &tasks,
            Some(&TaskId::Agent("a\u{9b}".into())),
            Clock::default(),
            80,
            plain(),
            true,
        );
        assert!(
            lines(&listed)[1].contains("bad thing"),
            "{:?}",
            lines(&listed)
        );
    }

    fn row_at(tasks: &[Task], newest: Option<Task>, width: usize, with_key: bool) -> String {
        let key = with_key.then_some(copy::TASKS_KEY);
        let (left, key) = standing(
            tasks,
            newest,
            0,
            Clock::default(),
            width,
            plain(),
            true,
            key,
        );
        if key.width() == 0 {
            return text(&left);
        }
        format!("{}|{}", text(&left), text(&key))
    }

    // Bake: the standing row reads what is in flight at a glance, and
    // narrower gives up its parts whole in order: the named task's command,
    // the counts' words, the task's time, the task, the label, then dim
    // counts — never losing the failed count while it fits.
    #[test]
    fn the_standing_row_gives_way_part_by_part() {
        let mut agents = mixed();
        agents.push(agent("old", "Old", AgentState::Idle(Some(Ended::Stopped))));
        let jobs = shells();
        let tasks = order(&agents, &jobs);
        let newest = Some(Task::Shell(&jobs[1]));
        let mut seen = Vec::new();
        for width in [80, 70, 60, 50, 40, 30, 24, 18, 12, 9, 8, 5, 3, 2, 0] {
            seen.push((width, row_at(&tasks, newest, width, false)));
        }
        let expected = [
            (
                80,
                "Tasks  2 running · 1 failed · 2 done · 1 stopped │ ● bash-2  bun run dev  1m 12s",
            ),
            (
                70,
                "Tasks  2 running · 1 failed · 2 done · 1 stopped │ ● bash-2  1m 12s",
            ),
            (60, "Tasks  ● 2  ✗ 1  ✓ 2  ⊘ 1 │ ● bash-2  1m 12s"),
            (50, "Tasks  ● 2  ✗ 1  ✓ 2  ⊘ 1 │ ● bash-2  1m 12s"),
            (40, "Tasks  ● 2  ✗ 1  ✓ 2  ⊘ 1 │ ● bash-2"),
            (30, "Tasks  ● 2  ✗ 1  ✓ 2  ⊘ 1"),
            (24, "● 2  ✗ 1  ✓ 2  ⊘ 1"),
            (18, "● 2  ✗ 1  ✓ 2  ⊘ 1"),
            (12, "● 2  ✗ 1"),
            (9, "● 2  ✗ 1"),
            (8, "● 2  ✗ 1"),
            (5, "✗ 1"),
            (3, "✗ 1"),
            (2, ""),
            (0, ""),
        ]
        .map(|(width, row)| (width, row.to_owned()));
        assert_eq!(seen, expected);
        // The key keeps its cells while the composer has the keyboard, and
        // yields before the failed count is ever lost.
        assert_eq!(
            row_at(&tasks, newest, 60, true),
            "Tasks  ● 2  ✗ 1  ✓ 2  ⊘ 1 │ ● bash-2  1m 12s|Ctrl+G"
        );
        assert_eq!(row_at(&tasks, newest, 20, true), "● 2  ✗ 1|Ctrl+G");
        assert_eq!(row_at(&tasks, newest, 12, true), "● 2  ✗ 1");
        // An agent shows what a shell does: its name, activity, and time.
        // Its name, longer than a shell's id, is cut before it drops whole.
        agents[2].detail = Some("bash · running the tests".into());
        agents[2].elapsed = Some(Duration::from_secs(34));
        let tasks = order(&agents, &jobs);
        let newest = Some(Task::Agent(&agents[2]));
        let words = "Tasks  2 running · 1 failed · 2 done · 1 stopped";
        let marks = "Tasks  ● 2  ✗ 1  ✓ 2  ⊘ 1";
        for (width, head, named) in [
            (
                120,
                words,
                " │ ● Explore auth  bash · running the tests  34s",
            ),
            (80, words, " │ ● Explore auth  bash ·…  34s"),
            (76, words, " │ ● Explore auth  34s"),
            (62, marks, " │ ● Explore auth  34s"),
            (44, marks, " │ ● Explore auth"),
            (40, marks, " │ ● Explore a…"),
            (36, marks, ""),
        ] {
            assert_eq!(
                row_at(&tasks, newest, width, false),
                format!("{head}{named}"),
                "{width}"
            );
        }
        // Nothing running: the failure leads; nothing failed either, the
        // row is a quiet count.
        let resting: Vec<Agent> = agents
            .iter()
            .filter(|a| a.state != AgentState::Working)
            .cloned()
            .collect();
        let tasks = order(&resting, &[]);
        assert_eq!(
            row_at(&tasks, None, 80, true),
            "Tasks  1 failed · 1 done · 1 stopped|Ctrl+G"
        );
        let calm = [agent("a", "A", AgentState::Idle(Some(Ended::Completed)))];
        let tasks = order(&calm, &[]);
        assert_eq!(row_at(&tasks, None, 80, true), "Tasks  1 done|Ctrl+G");
        assert_eq!(row_at(&[], None, 80, true), "|Ctrl+G");
        // The open tray's hidden rows take the tail at any width they fit
        // beside the counts, and give way where they do not.
        let tail = |width| {
            let (left, right) = standing(
                &tasks,
                None,
                0,
                Clock::default(),
                width,
                plain(),
                true,
                Some("+2 below"),
            );
            format!("{}|{}", text(&left), text(&right))
        };
        assert_eq!(tail(40), "Tasks  1 done|+2 below");
        assert_eq!(tail(20), "Tasks  ✓ 1|+2 below");
        assert_eq!(tail(14), "✓ 1|+2 below");
        assert_eq!(tail(12), "Tasks  ✓ 1|");
        assert_eq!(tail(8), "✓ 1|");
    }

    fn time_at(tasks: &[Task], rows: usize, clock: Clock, width: usize, look: Look) -> Vec<String> {
        running_rows(tasks, rows, clock, width, look)
            .iter()
            .map(text)
            .collect()
    }

    // Several running tasks take a row each, a single one none; an agent
    // and a shell share the columns, their times flush right and going on
    // from each kind's own report.
    #[test]
    fn running_tasks_take_a_row_each_in_shared_columns() {
        assert_eq!(
            [0, 1, 2, 3, 4, 9].map(|running| wanted_rows(running, 80)),
            [0, 0, 2, 3, 3, 3]
        );
        assert_eq!(wanted_rows(3, MIN_COLUMNS - 1), 0);
        let mut explorer = agent("e", "Explore auth", AgentState::Working);
        explorer.detail = Some("bash · running the tests".into());
        explorer.elapsed = Some(Duration::from_secs(34));
        let untimed = agent("u", "調査する", AgentState::Starting);
        let dev = shell("bash-2", "bun run dev --watch", JobState::Running, 72);
        let running = [
            Task::Shell(&dev),
            Task::Agent(&explorer),
            Task::Agent(&untimed),
        ];
        let clock = Clock {
            now: Duration::from_secs(10),
            agents_at: Duration::from_secs(4),
            jobs_at: Duration::from_secs(9),
        };
        let at = |width| time_at(&running, 3, clock, width, plain());
        assert_eq!(
            at(60),
            [
                "  ● bash-2        bun run dev --watch               1m 13s",
                "  ● Explore auth  bash · running the tests             40s",
                "  ● 調査する      faux/faux-2",
            ]
        );
        // Narrower, what a task does gives way, then the time; the mark and
        // the name stay.
        assert_eq!(
            at(40)[..2],
            [
                "  ● bash-2        bun run dev…  1m 13s",
                "  ● Explore auth  bash · runn…     40s",
            ]
        );
        assert_eq!(
            at(26)[..2],
            ["  ● bash-2        1m 13s", "  ● Explore auth     40s"]
        );
        assert_eq!(at(15)[1], "  ● Explore…");
        // One row fewer lists one task fewer, the newest kept.
        assert_eq!(time_at(&running, 1, clock, 60, plain()).len(), 1);
        let classic = time_at(&running, 1, clock, 60, look(Tones::None, true, true));
        assert!(classic[0].starts_with("  * bash-2"), "{classic:?}");
        for width in 0..=160 {
            for row in at(width) {
                assert!(row.width() <= width.max(LEAD + 1), "{width}: {row:?}");
            }
        }
    }

    // More running tasks than rows are counted on the header, which keeps
    // that count longer than the words of the others.
    #[test]
    fn the_header_counts_the_running_tasks_without_a_row() {
        let jobs: Vec<BackgroundJob> = (1..=5)
            .map(|n| shell(&format!("bash-{n}"), "sleep 9", JobState::Running, n))
            .collect();
        let agents = [agent("t", "Tester", AgentState::Idle(Some(Ended::Failed)))];
        let tasks = order(&agents, &jobs);
        let at = |width| {
            let (row, _) = standing(
                &tasks,
                None,
                2,
                Clock::default(),
                width,
                plain(),
                true,
                None,
            );
            text(&row)
        };
        assert_eq!(at(60), "Tasks  5 running · 1 failed  +2 more");
        assert_eq!(at(30), "Tasks  ● 5  ✗ 1  +2 more");
        assert_eq!(at(20), "Tasks  ● 5  ✗ 1");
        assert_eq!(at(10), "● 5  ✗ 1");
        assert_eq!(at(4), "✗ 1");
    }

    // Once nothing runs, the header names what failed: its name and
    // `failed` in red, then why. The counts give up their words before the
    // name goes, and the failed count outlasts it.
    #[test]
    fn a_failure_is_named_once_nothing_runs() {
        let agents: Vec<Agent> = mixed().into_iter().take(2).collect();
        let tasks = order(&agents, &[]);
        let failed = Some(Task::Agent(&agents[1]));
        let mut seen = Vec::new();
        for width in [80, 50, 40, 36, 28, 20, 8, 3] {
            seen.push((width, row_at(&tasks, failed, width, false)));
        }
        assert_eq!(
            seen,
            [
                (
                    80,
                    "Tasks  1 failed · 1 done │ ✗ Run the tests failed  The request failed."
                ),
                (50, "Tasks  1 failed · 1 done │ ✗ Run the tests failed"),
                (40, "Tasks  ✗ 1  ✓ 1 │ ✗ Run the tests failed"),
                (36, "Tasks  ✗ 1  ✓ 1 │ ✗ Run the… failed"),
                (28, "Tasks  1 failed · 1 done"),
                (20, "Tasks  ✗ 1  ✓ 1"),
                (8, "✗ 1  ✓ 1"),
                (3, "✗ 1"),
            ]
            .map(|(width, row)| (width, row.to_owned()))
        );
        let (row, _) = standing(
            &tasks,
            failed,
            0,
            Clock::default(),
            80,
            look(Tones::Ansi, false, true),
            true,
            None,
        );
        let word = row.spans.iter().find(|span| span.content == " failed");
        assert_eq!(word.expect("the word").style.fg, Some(Color::Red));
    }

    // The failed count is red in colour; without colour it is drawn plain
    // while the finished counts are dim, so it still stands out.
    #[test]
    fn the_failed_count_asks_for_a_look() {
        let agents = mixed();
        let tasks = order(&agents, &[]);
        for (tones, fg) in [
            (Tones::Ansi, Some(Color::Red)),
            (Tones::TrueColor, Some(Color::Rgb(0xef, 0x44, 0x44))),
            (Tones::None, None),
        ] {
            let (row, _) = standing(
                &tasks,
                None,
                0,
                Clock::default(),
                80,
                look(tones, false, true),
                true,
                None,
            );
            let failed = row
                .spans
                .iter()
                .find(|s| s.content == "1 failed")
                .expect("failed");
            let done = row
                .spans
                .iter()
                .find(|s| s.content == "1 done")
                .expect("done");
            assert_eq!(failed.style.fg, fg);
            assert!(!failed.style.add_modifier.contains(Modifier::DIM));
            assert!(done.style.add_modifier.contains(Modifier::DIM));
            let label = &row.spans[0];
            assert_eq!(label.content, "Tasks");
            assert!(label.style.add_modifier.contains(Modifier::BOLD));
        }
        // With nothing running or failed, the whole row is dim.
        let calm = [agent("a", "A", AgentState::Idle(Some(Ended::Completed)))];
        let tasks = order(&calm, &[]);
        let (row, _) = standing(&tasks, None, 0, Clock::default(), 80, plain(), true, None);
        assert_eq!(row.to_string(), "Tasks  1 done");
        for span in row.spans.iter().filter(|s| !s.content.trim().is_empty()) {
            assert!(span.style.add_modifier.contains(Modifier::DIM), "{span:?}");
        }
    }
}
