//! The crew panel: the headless agents the session spawned, drawn directly
//! above the composer while any is reported.
//!
//! One header line, drawn as the tasks' standing row is
//! ([`crate::tasks`]), names the crew, its shared model when all listed
//! agents run the same one, its state counts, how many agents are hidden,
//! and `Ctrl+X` at the right on a terminal wide enough for keys. Each
//! listed agent then takes one line in the columns the running tasks take
//! too: its state mark, callsign, model (when listed agents differ), its
//! current tool and last line or status detail, and its elapsed time.
//!
//! States, their words, and their marks are the tasks'
//! ([`crate::tasks::mark`]), one column wide, with an ASCII fallback under
//! the classic frame. An agent resident after a run reads `done`, as a
//! subagent does:
//!
//! | State | Counted as | Round | Classic |
//! |---|---|---|---|
//! | starting / working | `running` | `●` | `*` |
//! | asking | `asking` | `?` | `?` |
//! | failed | `failed` | `✗` | `x` |
//! | queued | `queued` | `◌` | `~` |
//! | idle | `done` | `✓` | `+` |
//! | exited | `stopped` | `⊘` | `/` |
//!
//! While an agent works its callsign shimmers; without motion
//! ([`Tones::moves`], off under `NO_COLOR`) nothing shimmers and nothing is
//! coloured. At most [`MAX_ROWS`] agents are listed, busy ones first; when
//! every agent is idle or exited only the header row shows.
//!
//! Everything here is pure: the runtime reports rows with their age when
//! sent ([`crate::runtime::RuntimeUpdate::Crew`]), and the view ages them
//! by its own clock.

use std::time::Duration;

use ratatui_core::style::{Color, Modifier, Style};
use ratatui_core::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::activity::{self, Hue, Tones};
use crate::agents::{self, AgentState, Ended};
use crate::copy;
use crate::mode::HINT_MIN_COLUMNS;
use crate::tasks::{self, Header, MARGIN, Panel, Phase, cut, fg};
use crate::transcript::{self, Look};

pub use crate::tasks::MAX_ROWS;

/// The most cells of the shared model on the header.
const MODEL_MAX: usize = 24;

/// Where an agent is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrewState {
    /// Waiting for a slot to start.
    Queued,
    Starting,
    Working,
    Asking,
    /// Resident after a run; it waits for a message.
    Idle,
    Failed(String),
    /// Stopped, or its process ended.
    Exited(Option<String>),
}

impl CrewState {
    fn moves(&self) -> bool {
        matches!(self, Self::Working)
    }

    /// How it is doing, in the tasks' terms.
    fn phase(&self) -> Phase {
        match self {
            Self::Queued => Phase::Queued,
            Self::Starting | Self::Working => Phase::Running,
            Self::Asking => Phase::Asking,
            Self::Idle => Phase::Done,
            Self::Failed(_) => Phase::Failed,
            Self::Exited(_) => Phase::Stopped,
        }
    }

    fn is_quiet(&self) -> bool {
        self.phase().at_rest()
    }

    /// Busy and attention-needing agents are listed first.
    fn rank(&self) -> u8 {
        match self {
            Self::Asking => 0,
            Self::Working => 1,
            Self::Starting => 2,
            Self::Failed(_) => 3,
            Self::Queued => 4,
            Self::Idle => 5,
            Self::Exited(_) => 6,
        }
    }

    /// Its state in words, as a subagent's ledger says it.
    fn word(&self) -> String {
        match self {
            Self::Starting => agents::word(AgentState::Starting),
            Self::Idle => agents::word(AgentState::Idle(Some(Ended::Completed))),
            state => tasks::phase_word(state.phase()).to_owned(),
        }
    }
}

/// One spawned agent as the runtime reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrewMember {
    pub id: u64,
    /// Its callsign.
    pub name: String,
    pub state: CrewState,
    /// Its current model as `provider/id`, when known.
    pub model: Option<String>,
    /// The tool call it is in.
    pub tool: Option<String>,
    /// The last line it wrote.
    pub line: Option<String>,
    /// Its task, on one line.
    pub task: String,
    /// How long it had been in its state when reported.
    pub age: Duration,
}

/// How many agent rows the panel lists for `crew`: none when empty or when
/// every agent is idle or exited, else up to [`MAX_ROWS`].
fn listed_count(crew: &[CrewMember]) -> usize {
    if crew.is_empty() || crew.iter().all(|member| member.state.is_quiet()) {
        0
    } else {
        crew.len().min(MAX_ROWS)
    }
}

/// The rows the panel takes for `crew`: none when empty, one header row
/// when every agent is idle or exited, else a header and up to
/// [`MAX_ROWS`] agents.
pub fn rows(crew: &[CrewMember]) -> u16 {
    if crew.is_empty() {
        0
    } else {
        u16::try_from(listed_count(crew) + 1).unwrap_or(0)
    }
}

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

fn mark(state: &CrewState, look: Look) -> Span<'static> {
    tasks::mark(state.phase(), Look { lit: true, ..look })
}

/// The model id without its provider prefix, sanitized to one line.
fn short_model(model: Option<&str>) -> Option<String> {
    let clean = tasks::one_line(model?);
    if clean.is_empty() {
        return None;
    }
    let id = match clean.split_once('/') {
        Some((_, id)) if !id.is_empty() => id.trim(),
        _ => clean.as_str(),
    };
    (!id.is_empty()).then(|| id.to_owned())
}

/// The agent to open first: the one the panel lists first.
pub fn first(crew: &[CrewMember]) -> Option<u64> {
    ordered(crew).first().map(|member| member.id)
}

/// The agent `step` places from `id` in start order, wrapping, so moving
/// between agents does not jump as their states reorder the panel.
pub fn step(crew: &[CrewMember], id: u64, step: isize) -> Option<u64> {
    let mut ids: Vec<u64> = crew.iter().map(|member| member.id).collect();
    ids.sort_unstable();
    let at = ids.iter().position(|&each| each == id)?;
    let len = isize::try_from(ids.len()).ok()?;
    let next = (isize::try_from(at).ok()? + step).rem_euclid(len);
    ids.get(usize::try_from(next).ok()?).copied()
}

/// One agent's transcript in the tray, at most `height` rows: a header with
/// its mark, callsign, state, and model, a rule counting the rows out of
/// view, then its rows `scroll` rows up from the newest. `rows` is `None`
/// until the runtime has read them. Returns the lines and the most it can
/// scroll.
pub fn transcript(
    member: &CrewMember,
    rows: Option<&[crate::transcript::Row]>,
    width: usize,
    height: usize,
    scroll: usize,
    _now: Duration,
    look: Look,
) -> (Vec<Line<'static>>, usize) {
    let dim = dim();
    let mut header_spans = vec![
        Span::raw("  "),
        mark(&member.state, look),
        Span::raw(" "),
        Span::styled(
            tasks::one_line(&member.name),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {}", member.state.word()), dim),
    ];
    if let Some(model) = short_model(member.model.as_deref()) {
        let used: usize = header_spans.iter().map(|span| span.content.width()).sum();
        let sep = copy::STATUS_SEP;
        let room = width.saturating_sub(used + sep.width());
        if room >= 4 {
            header_spans.push(Span::styled(format!("{sep}{}", cut(&model, room)), dim));
        }
    }
    let header = Line::from(clip(header_spans, width));
    let mut body: Vec<Line<'static>> = match rows {
        None => vec![Line::styled(format!("  {}", copy::CREW_LOADING), dim)],
        Some([]) => vec![Line::styled(format!("  {}", copy::CREW_EMPTY), dim)],
        Some(rows) => (0..rows.len())
            .flat_map(|index| transcript::present(rows, index, width, look))
            .collect(),
    };
    let room = height.saturating_sub(2);
    let most = body.len().saturating_sub(room);
    let scroll = scroll.min(most);
    let end = body.len() - scroll;
    let start = end.saturating_sub(room);
    let mut counts = Vec::new();
    if start > 0 {
        counts.push(format!("+{start} {}", copy::ABOVE));
    }
    if scroll > 0 {
        counts.push(format!("+{scroll} {}", copy::BELOW));
    }
    let mut lines = vec![
        header,
        crate::jobs::counted_rule(width, &counts.join(copy::STATUS_SEP), look),
    ];
    lines.extend(body.drain(start..end));
    (lines, most)
}

/// The agents in the order they are listed.
fn ordered(crew: &[CrewMember]) -> Vec<&CrewMember> {
    let mut sorted: Vec<&CrewMember> = crew.iter().collect();
    sorted.sort_by_key(|member| (member.state.rank(), member.id));
    sorted
}

/// The header line at `width`, as the standing row gives way
/// ([`tasks::header`]), its tail flush right where the rows' times end.
fn header_line(
    crew: &[CrewMember],
    shared_model: Option<&str>,
    hidden: usize,
    width: usize,
    look: Look,
) -> Line<'static> {
    let words = crew
        .iter()
        .map(|member| tasks::phase_word(member.state.phase()));
    let key = (width >= usize::from(HINT_MIN_COLUMNS)).then_some(copy::CREW_KEY);
    let mut header = Header::new(copy::CREW, tasks::counts(words, look), key);
    header.model = shared_model.map(|model| cut(model, MODEL_MAX));
    header.hidden = hidden;
    let room = width.saturating_sub(2 * MARGIN);
    let (left, right) = tasks::header(&header, room, look);
    let fill = room.saturating_sub(left.width() + right.width());
    let mut line = Line::from(Span::raw(" ".repeat(MARGIN)));
    line.extend(left);
    if right.width() > 0 {
        line.push_span(Span::raw(" ".repeat(fill)));
        line.push_span(Span::styled(right.to_string(), dim()));
    }
    line
}

fn fallback_detail(member: &CrewMember) -> String {
    member
        .line
        .as_deref()
        .map(tasks::one_line)
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| tasks::one_line(&member.task))
}

fn detail_spans(member: &CrewMember, room: usize, look: Look) -> Vec<Span<'static>> {
    let text = match &member.state {
        CrewState::Failed(reason) => {
            let reason = tasks::one_line(reason);
            if reason.is_empty() {
                fallback_detail(member)
            } else {
                reason
            }
        }
        CrewState::Exited(Some(reason)) => {
            let reason = tasks::one_line(reason);
            if reason.is_empty() {
                fallback_detail(member)
            } else {
                reason
            }
        }
        _ => fallback_detail(member),
    };
    if member.state == CrewState::Working
        && let Some(tool) = member
            .tool
            .as_deref()
            .map(tasks::one_line)
            .filter(|tool| !tool.is_empty())
    {
        if text.is_empty() {
            return vec![Span::styled(cut(&tool, room), dim())];
        }
        let sep = copy::STATUS_SEP;
        let prefix_w = tool.width() + sep.width();
        if prefix_w + 4 <= room {
            return vec![
                Span::styled(format!("{tool}{sep}"), dim()),
                Span::raw(cut(&text, room - prefix_w)),
            ];
        }
        return vec![Span::styled(cut(&tool, room), dim())];
    }
    let style = match member.state {
        CrewState::Failed(_) => transcript::red(look),
        CrewState::Asking => fg(Color::Magenta, look.tones),
        CrewState::Working | CrewState::Starting => Style::new(),
        CrewState::Queued | CrewState::Idle | CrewState::Exited(_) => dim(),
    };
    vec![Span::styled(cut(&text, room), style)]
}

/// The panel's lines at `width` in at most `rows` rows, `elapsed` after the
/// agents were reported. An agent short of a row is counted on the header.
pub fn lines(
    crew: &[CrewMember],
    width: usize,
    rows: usize,
    now: Duration,
    elapsed: Duration,
    look: Look,
) -> Vec<Line<'static>> {
    if crew.is_empty() || width < tasks::MIN_COLUMNS || rows == 0 {
        return Vec::new();
    }
    let wanted = listed_count(crew);
    let shown: Vec<&CrewMember> = ordered(crew)
        .into_iter()
        .take(wanted.min(rows - 1))
        .collect();
    let hidden = if wanted > 0 {
        crew.len() - shown.len()
    } else {
        0
    };

    let model_source: Vec<&CrewMember> = if shown.is_empty() {
        crew.iter().collect()
    } else {
        shown.clone()
    };
    let shared_model: Option<String> = model_source
        .first()
        .and_then(|member| short_model(member.model.as_deref()))
        .filter(|first| {
            model_source.iter().all(|member| {
                short_model(member.model.as_deref()).as_deref() == Some(first.as_str())
            })
        });

    let mut out = vec![header_line(
        crew,
        shared_model.as_deref(),
        hidden,
        width,
        look,
    )];
    let names: Vec<String> = shown
        .iter()
        .map(|member| tasks::one_line(&member.name))
        .collect();
    let ages: Vec<Option<String>> = shown
        .iter()
        .map(|member| Some(activity::format_elapsed(member.age + elapsed)))
        .collect();
    let models: Vec<Option<String>> = shown
        .iter()
        .map(|member| short_model(member.model.as_deref()).filter(|_| shared_model.is_none()))
        .collect();
    let panel = Panel::new(&names, &models, &ages, width);
    for (i, member) in shown.into_iter().enumerate() {
        let name = cut(&names[i], panel.name);
        let name = if member.state.moves() {
            activity::shimmer_spans(&name, now, look.tones, Hue::Running, look.tones.moves())
        } else {
            let style = match member.state {
                CrewState::Exited(_) => dim(),
                _ => Style::new().add_modifier(Modifier::BOLD),
            };
            vec![Span::styled(name, style)]
        };
        out.push(panel.row(
            mark(&member.state, look),
            name,
            models[i].as_deref().unwrap_or(""),
            detail_spans(member, panel.what.unwrap_or(0), look),
            ages[i].as_deref(),
        ));
    }
    out
}

/// `spans` cut to `width` columns.
fn clip(spans: Vec<Span<'static>>, width: usize) -> Vec<Span<'static>> {
    let mut left = width;
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        if left == 0 {
            break;
        }
        let columns = span.content.width();
        if columns <= left {
            left -= columns;
            out.push(span);
            continue;
        }
        let mut cut = String::new();
        for c in span.content.chars() {
            let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if w > left {
                break;
            }
            left -= w;
            cut.push(c);
        }
        out.push(Span::styled(cut, span.style));
        break;
    }
    out
}

/// How long after `now` the panel next changes: the next shimmer beat
/// while an agent works and motion is on, else the next second of its
/// clocks. `None` when empty.
pub fn next_change(crew: &[CrewMember], now: Duration, tones: Tones) -> Option<Duration> {
    if crew.is_empty() {
        return None;
    }
    let moving = tones.moves() && crew.iter().any(|member| member.state.moves());
    Some(activity::next_change(now, moving).max(Duration::from_millis(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::CallState;

    fn member(id: u64, name: &str, state: CrewState) -> CrewMember {
        CrewMember {
            id,
            name: name.into(),
            state,
            model: None,
            tool: None,
            line: Some("running the tests".into()),
            task: "write tests".into(),
            age: Duration::from_secs(5),
        }
    }

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// The panel with every row it wants.
    fn lines(
        crew: &[CrewMember],
        width: usize,
        now: Duration,
        elapsed: Duration,
        look: Look,
    ) -> Vec<Line<'static>> {
        super::lines(crew, width, usize::from(rows(crew)), now, elapsed, look)
    }

    const PLAIN: Look = Look {
        tones: Tones::None,
        classic: false,
        lit: true,
        mermaid: crate::mermaid::Mermaid::Streaming,
    };

    const ANSI: Look = Look {
        tones: Tones::Ansi,
        classic: false,
        lit: true,
        mermaid: crate::mermaid::Mermaid::Streaming,
    };

    const CLASSIC: Look = Look {
        tones: Tones::None,
        classic: true,
        lit: true,
        mermaid: crate::mermaid::Mermaid::Streaming,
    };

    #[test]
    fn marks_match_transcript_and_stay_one_column_wide() {
        let states = [
            CrewState::Working,
            CrewState::Asking,
            CrewState::Failed("boom".into()),
            CrewState::Queued,
            CrewState::Idle,
            CrewState::Exited(None),
        ];
        for classic in [false, true] {
            let look = Look {
                tones: Tones::None,
                classic,
                lit: true,
                mermaid: crate::mermaid::Mermaid::Streaming,
            };
            let glyphs: Vec<String> = states
                .iter()
                .map(|state| mark(state, look).content.into_owned())
                .collect();
            let expected = if classic {
                ["*", "?", "x", "~", "+", "/"]
            } else {
                ["●", "?", "✗", "◌", "✓", "⊘"]
            };
            assert_eq!(glyphs, expected, "classic {classic}");
            for glyph in &glyphs {
                assert_eq!(glyph.width(), 1, "{glyph}");
            }
        }
        let lit = Look {
            tones: Tones::TrueColor,
            classic: false,
            lit: true,
            mermaid: crate::mermaid::Mermaid::Streaming,
        };
        for (state, call) in [
            (CrewState::Working, CallState::Running),
            (CrewState::Starting, CallState::Running),
            (CrewState::Idle, CallState::Done),
            (CrewState::Failed("x".into()), CallState::Failed),
        ] {
            let expected = transcript::mark_of(call, lit);
            let actual = mark(&state, lit);
            assert_eq!((actual.content.as_ref(), actual.style), expected);
        }
    }

    #[test]
    fn a_transcript_shows_its_newest_rows_and_counts_the_rest() {
        use crate::transcript::Row;
        let mut agent = member(1, "alpha-1", CrewState::Idle);
        agent.model = Some("cliproxyapi/gemini-4-neon-xhigh".into());
        let draw = |rows: Option<&[Row]>, height, scroll| {
            let (lines, most) = transcript(&agent, rows, 60, height, scroll, Duration::ZERO, PLAIN);
            (lines.iter().map(text).collect::<Vec<_>>(), most)
        };
        // Unread, then read but empty.
        let (unread, most) = draw(None, 10, 0);
        assert_eq!(unread[0], "  ✓ alpha-1  done · idle · gemini-4-neon-xhigh");
        assert_eq!(unread[2], "  Reading its session…");
        assert_eq!(most, 0);
        assert_eq!(draw(Some(&[]), 10, 0).0[2], "  Nothing in its session yet.");

        let rows: Vec<Row> = (1..=6)
            .map(|n| Row::Answer(format!("answer {n}")))
            .collect();
        let (all, most) = draw(Some(&rows), 100, 0);
        let body = all.len() - 2;
        assert_eq!(most, 0);
        assert!(all.iter().any(|line| line.contains("answer 6")), "{all:?}");
        // A short tray keeps the newest rows and counts the rest above.
        let (newest, most) = draw(Some(&rows), 6, 0);
        assert_eq!(newest.len(), 6);
        assert_eq!(most, body - 4);
        assert!(newest[1].contains(&format!("+{most} above")), "{newest:?}");
        assert!(newest.last().unwrap().contains("answer 6"), "{newest:?}");
        // Scrolled up, it counts below too; past the most it stops there.
        let (up, _) = draw(Some(&rows), 6, 2);
        assert!(up[1].contains("+2 below"), "{up:?}");
        assert_eq!(draw(Some(&rows), 6, 999).0, draw(Some(&rows), 6, most).0);
        // Untrusted callsign and model are drawn on one line within width.
        let mut named = member(2, "bad\nname\u{1b}[31m", CrewState::Working);
        named.model = Some("prov/evil\u{1b}[2J\nmodel-very-long-name-here".into());
        let (lines, _) = transcript(&named, None, 40, 6, 0, Duration::ZERO, PLAIN);
        let head = text(&lines[0]);
        assert!(!head.chars().any(char::is_control), "{head:?}");
        assert!(head.width() <= 40, "{head:?}");
    }

    #[test]
    fn moving_between_agents_follows_start_order_and_wraps() {
        let crew = vec![
            member(3, "c", CrewState::Working),
            member(1, "a", CrewState::Idle),
            member(2, "b", CrewState::Asking),
        ];
        // The first opened is the one the panel lists first.
        assert_eq!(first(&crew), Some(2));
        assert_eq!(step(&crew, 2, 1), Some(3));
        assert_eq!(step(&crew, 3, 1), Some(1));
        assert_eq!(step(&crew, 1, -1), Some(3));
        assert_eq!(step(&crew, 9, 1), None);
        assert_eq!(first(&[]), None);
    }

    #[test]
    fn the_panel_lists_busy_agents_first_at_sixty_columns() {
        let mut working = member(2, "alpha-2", CrewState::Working);
        working.tool = Some("bash".into());
        let crew = vec![
            member(1, "alpha-1", CrewState::Idle),
            working,
            member(3, "alpha-3", CrewState::Asking),
        ];
        assert_eq!(rows(&crew), 4);
        let rendered = lines(&crew, 60, Duration::ZERO, Duration::from_secs(60), ANSI);
        let texts: Vec<String> = rendered.iter().map(text).collect();
        assert_eq!(
            texts,
            [
                "  Crew  1 running · 1 asking · 1 done               Ctrl+X",
                "  ? alpha-3  running the tests                      1m 05s",
                "  ● alpha-2  bash · running the tests               1m 05s",
                "  ✓ alpha-1  running the tests                      1m 05s",
            ]
        );
        // Under classic frame, every mark falls back to ASCII.
        let classic: Vec<String> =
            lines(&crew, 60, Duration::ZERO, Duration::from_secs(60), CLASSIC)
                .iter()
                .map(text)
                .collect();
        assert_eq!(
            classic[1..],
            [
                "  ? alpha-3  running the tests                      1m 05s",
                "  * alpha-2  bash · running the tests               1m 05s",
                "  + alpha-1  running the tests                      1m 05s",
            ]
        );
    }

    #[test]
    fn shared_model_shows_on_header_and_mixed_models_show_per_row() {
        let mut a1 = member(1, "alpha-1", CrewState::Working);
        a1.tool = Some("bash".into());
        a1.model = Some("cliproxyapi/gemini-4-neon-xhigh".into());
        let mut a2 = member(2, "alpha-2", CrewState::Asking);
        a2.line = Some("Should I touch retry?".into());
        a2.model = Some("cliproxyapi/gemini-4-neon-xhigh".into());
        let shared = vec![a1.clone(), a2.clone()];
        let texts: Vec<String> = lines(&shared, 80, Duration::ZERO, Duration::ZERO, PLAIN)
            .iter()
            .map(text)
            .collect();
        assert_eq!(
            texts,
            [
                "  Crew · gemini-4-neon-xhigh  1 running · 1 asking                      Ctrl+X",
                "  ? alpha-2  Should I touch retry?                                          5s",
                "  ● alpha-1  bash · running the tests                                       5s",
            ]
        );

        // When models differ, each listed row gets a dim model column.
        let mut a3 = member(3, "bravo-1", CrewState::Failed("refused".into()));
        a3.model = None;
        a1.model = Some("anthropic/claude-sonnet-4".into());
        let mixed = vec![a1, a2, a3];
        let wide: Vec<String> = lines(&mixed, 90, Duration::ZERO, Duration::ZERO, PLAIN)
            .iter()
            .map(text)
            .collect();
        assert_eq!(
            wide,
            [
                "  Crew  1 running · 1 asking · 1 failed                                           Ctrl+X",
                "  ? alpha-2  gemini-4-neon-xhigh  Should I touch retry?                               5s",
                "  ● alpha-1  claude-sonnet-4      bash · running the tests                            5s",
                "  ✗ bravo-1                       refused                                             5s",
            ]
        );
        // Narrow: the model column drops first so details stay readable.
        let narrow: Vec<String> = lines(&mixed, 56, Duration::ZERO, Duration::ZERO, PLAIN)
            .iter()
            .map(text)
            .collect();
        assert_eq!(
            narrow,
            [
                "  Crew  1 running · 1 asking · 1 failed",
                "  ? alpha-2  Should I touch retry?                  5s",
                "  ● alpha-1  bash · running the tests               5s",
                "  ✗ bravo-1  refused                                5s",
            ]
        );
    }

    #[test]
    fn narrow_widths_drop_whole_header_parts_without_clipping() {
        let mut a1 = member(1, "alpha-1", CrewState::Working);
        a1.tool = Some("bash".into());
        a1.model = Some("cliproxyapi/gemini-4-neon-xhigh".into());
        let mut a2 = member(2, "alpha-2", CrewState::Asking);
        a2.model = Some("cliproxyapi/gemini-4-neon-xhigh".into());
        let mut a3 = member(3, "alpha-3", CrewState::Failed("boom".into()));
        a3.model = Some("cliproxyapi/gemini-4-neon-xhigh".into());
        let mut a4 = member(4, "alpha-4", CrewState::Queued);
        a4.model = Some("cliproxyapi/gemini-4-neon-xhigh".into());
        let crew = vec![a1, a2, a3, a4];

        let head = |w| text(&lines(&crew, w, Duration::ZERO, Duration::ZERO, PLAIN)[0]);
        assert_eq!(
            head(80),
            "  Crew  1 running · 1 asking · 1 failed · 1 queued  +1 more             Ctrl+X"
        );
        // Words give way to marks, the hidden count, the label, and then
        // the counts from the end; the key shows from 60 columns, as the
        // standing row's does, and the failed count stays to the last.
        assert_eq!(
            head(60),
            "  Crew  ● 1  ? 1  ✗ 1  ◌ 1  +1 more                 Ctrl+X"
        );
        assert_eq!(head(59), "  Crew  ● 1  ? 1  ✗ 1  ◌ 1  +1 more");
        assert_eq!(head(34), "  Crew  ● 1  ? 1  ✗ 1  ◌ 1");
        assert_eq!(head(24), "  ● 1  ? 1  ✗ 1  ◌ 1");
        assert_eq!(head(18), "  ● 1  ? 1  ✗ 1");
        assert_eq!(head(12), "  ● 1  ✗ 1");

        // Narrow row drops detail cleanly and stays within 24 columns.
        let at_24: Vec<String> = lines(&crew, 24, Duration::ZERO, Duration::ZERO, PLAIN)
            .iter()
            .map(text)
            .collect();
        assert_eq!(
            at_24,
            [
                "  ● 1  ? 1  ✗ 1  ◌ 1",
                "  ? alpha-2         5s",
                "  ● alpha-1         5s",
                "  ✗ alpha-3         5s",
            ]
        );
    }

    #[test]
    fn all_idle_or_exited_crew_shows_only_the_header() {
        let crew = vec![
            member(1, "alpha-1", CrewState::Idle),
            member(2, "alpha-2", CrewState::Exited(None)),
        ];
        assert_eq!(rows(&crew), 1);
        let texts: Vec<String> = lines(&crew, 60, Duration::ZERO, Duration::ZERO, PLAIN)
            .iter()
            .map(text)
            .collect();
        assert_eq!(
            texts,
            ["  Crew  1 done · 1 stopped                          Ctrl+X"]
        );
    }

    #[test]
    fn a_queued_agent_shows_its_task_and_does_not_move() {
        let mut queued = member(2, "alpha-2", CrewState::Queued);
        queued.line = None;
        let crew = vec![member(1, "alpha-1", CrewState::Idle), queued];
        let texts: Vec<String> = lines(&crew, 60, Duration::ZERO, Duration::ZERO, PLAIN)
            .iter()
            .map(text)
            .collect();
        assert_eq!(
            texts,
            [
                "  Crew  1 queued · 1 done                           Ctrl+X",
                "  ◌ alpha-2  write tests                                5s",
                "  ✓ alpha-1  running the tests                          5s",
            ]
        );
        // It waits still, so nothing moves.
        assert_eq!(
            next_change(&crew[1..], Duration::from_millis(400), Tones::Ansi),
            Some(Duration::from_millis(600))
        );
    }

    #[test]
    fn shimmer_moves_only_with_motion_and_working_agents() {
        let crew = vec![member(1, "alpha-1", CrewState::Working)];
        // Under NO_COLOR, no spans are coloured and nothing moves.
        let plain_a = lines(&crew, 40, Duration::ZERO, Duration::ZERO, PLAIN);
        let plain_b = lines(&crew, 40, Duration::from_millis(210), Duration::ZERO, PLAIN);
        assert_eq!(plain_a, plain_b);
        assert_eq!(
            next_change(&crew, Duration::from_millis(50), Tones::Ansi),
            Some(Duration::from_millis(20))
        );
        assert_eq!(
            next_change(&crew, Duration::from_millis(50), Tones::None),
            Some(Duration::from_millis(950))
        );
        assert_eq!(next_change(&[], Duration::ZERO, Tones::Ansi), None);
        let idle = vec![member(1, "a", CrewState::Idle)];
        assert_eq!(
            next_change(&idle, Duration::from_millis(400), Tones::Ansi),
            Some(Duration::from_millis(600))
        );
    }

    #[test]
    fn rows_matches_lines_len_across_states_and_widths() {
        let cases = [
            vec![],
            vec![member(1, "a", CrewState::Idle)],
            vec![
                member(1, "a", CrewState::Idle),
                member(2, "b", CrewState::Exited(None)),
            ],
            vec![member(1, "a", CrewState::Working)],
            vec![
                member(1, "a", CrewState::Working),
                member(2, "b", CrewState::Idle),
            ],
            vec![
                member(1, "a", CrewState::Asking),
                member(2, "b", CrewState::Idle),
                member(3, "c", CrewState::Exited(None)),
            ],
            vec![
                member(1, "a", CrewState::Asking),
                member(2, "b", CrewState::Working),
                member(3, "c", CrewState::Starting),
                member(4, "d", CrewState::Failed("err".into())),
                member(5, "e", CrewState::Queued),
                member(6, "f", CrewState::Idle),
                member(7, "g", CrewState::Exited(None)),
            ],
        ];
        for crew in &cases {
            for width in [12usize, 16, 24, 40, 60, 100, 160] {
                let rendered = lines(crew, width, Duration::ZERO, Duration::ZERO, PLAIN);
                assert_eq!(
                    usize::from(rows(crew)),
                    rendered.len(),
                    "width {width}, crew len {}",
                    crew.len()
                );
                for line in &rendered {
                    assert!(text(line).width() <= width, "{width}: {:?}", text(line));
                }
            }
        }
    }

    // A panel granted fewer rows than it wants counts the agents it leaves
    // out, so none goes missing without a word.
    #[test]
    fn a_short_panel_counts_the_agents_it_leaves_out() {
        let crew = vec![
            member(1, "alpha-1", CrewState::Working),
            member(2, "alpha-2", CrewState::Asking),
        ];
        let at = |rows| -> Vec<String> {
            super::lines(&crew, 59, rows, Duration::ZERO, Duration::ZERO, PLAIN)
                .iter()
                .map(text)
                .collect()
        };
        assert_eq!(at(3)[0], "  Crew  1 running · 1 asking");
        let short = at(2);
        assert_eq!(short[0], "  Crew  1 running · 1 asking  +1 more");
        assert!(short[1].starts_with("  ? alpha-2"), "{short:?}");
        assert_eq!(at(1), ["  Crew  1 running · 1 asking  +2 more"]);
        assert!(at(0).is_empty());
    }

    #[test]
    fn long_crews_and_narrow_screens_stay_in_bounds() {
        let crew: Vec<CrewMember> = (0..7)
            .map(|id| {
                let state = if id == 0 {
                    CrewState::Working
                } else {
                    CrewState::Idle
                };
                let mut m = member(id, &format!("a-very-long-callsign-{id}\u{1b}[31m\n"), state);
                m.model = Some("prov/a-very-long-untrusted-model\u{7}name".into());
                m.line = Some("日本語のテスト\u{1b}[2J\tline".into());
                m
            })
            .collect();
        assert_eq!(rows(&crew), 4);
        for width in [12usize, 20, 33, 80] {
            let rendered = lines(&crew, width, Duration::ZERO, Duration::ZERO, PLAIN);
            assert!(text(&rendered[0]).contains("+4 more") || width < 40);
            for line in &rendered {
                let shown = text(line);
                assert!(shown.width() <= width, "{width}: {shown:?}");
                assert!(!shown.chars().any(char::is_control), "{width}: {shown:?}");
            }
        }
    }
}
