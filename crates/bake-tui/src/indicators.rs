//! The terminal's own status indicators for a live session: the window title,
//! a progress indicator while a turn runs, a desktop notification when a
//! turn ends or asks for approval while the terminal is out of focus, and
//! program status where the terminal tracks it. Ghostty shows the first
//! three and Rex the last; the terminal loop writes them between frames, and
//! the terminal owner records what restoration must undo.
//!
//! The title is Pi v1.4.0's (`4a080252f06caf63a525d7873c5d94d3c23887e0`,
//! `coding-agent/src/modes/interactive/interactive-mode.ts`
//! `updateTerminalTitle`), `bake - <session name> - <directory>`, set with
//! OSC 0 as `tui/src/terminal.ts` `setTitle` sets it. Bake leads it with
//! `◐ ` while a turn works and `? ` while an approval waits, so a tab shows
//! what its session needs, and first saves the terminal's own title on the
//! xterm title stack (CSI 22;0 t), which restoration pops where the
//! terminal keeps one. Herdr's `terminal_title_stripped` drops a leading
//! `◐` it recognizes as activity, so its sidebar can show the bare title.
//!
//! Progress is Pi's `setProgress` (OSC 9;4): indeterminate while a turn
//! runs, sent again every second ([`KEEPALIVE`]) because Ghostty drops an
//! indicator after about 15 seconds without one. Bake adds the protocol's
//! paused state while a running turn waits for an approval, and its error
//! state for [`ERROR_HOLD`] after a turn fails. Pi's
//! `terminal.showTerminalProgress` turns it on or off; unset, only Ghostty
//! shows it, since a terminal that reads every OSC 9 as a notification
//! would announce `4;3`.
//!
//! Notifications are Bake's own: OSC 777 `notify`, which Ghostty shows as a
//! desktop notification, when a turn completes or fails and once for each
//! approval request, only after the terminal has reported (DECSET 1004)
//! that it lost focus. `terminal.notifications` turns them on or off;
//! unset, only Ghostty shows them. Inside Herdr, which notifies about its
//! panes itself, the terminal names itself `herdr`, so they stay off.
//!
//! Program status is the Program Status Protocol, revision 0.4 (OSC 7501,
//! <https://www.superlogical.com/rex/docs/build/program-status>), sent only
//! to a terminal that answered its query at startup ([`crate::probe`]), as
//! Rex does. Bake reports one root record, `app=bake`: `working` while a
//! turn runs, `blocked` with `kind=permission` while an approval waits
//! or `kind=question` while a question the model asked does,
//! `done` or `error` once a turn completes or fails, and `idle` otherwise,
//! including after Esc stops a turn, as the protocol asks. Its `msg` is
//! [`Lifecycle::detail`] or the outcome, its `title` the session's name,
//! both base64. The protocol keeps no heartbeat, so a report is sent only
//! when it changes; restoration clears the record. Such a terminal shows
//! the session's state itself, so progress and notifications default to off
//! there.
//!
//! Every text an indicator carries is one line without control characters
//! ([`one_line`]), so a session name read from a file cannot end a sequence
//! early or start one of its own.

use std::path::Path;
use std::time::Duration;

use bake_coding_agent::settings::Settings;
use bake_tui_view::runtime::RuntimeUpdate;
use bake_tui_view::state::Outcome;
use base64::Engine as _;

use crate::lifecycle::{Activity, Lifecycle, QUESTION_WAITS, Wait, one_line};
use crate::probe::Answers;

/// How often progress is sent again while it shows, Pi's keep-alive.
const KEEPALIVE: Duration = Duration::from_secs(1);
/// How long a failed turn's error indicator shows.
const ERROR_HOLD: Duration = Duration::from_secs(10);
/// The most characters a title keeps.
const TITLE: usize = 120;
/// The most characters a notification's title or body keeps.
const NOTE: usize = 120;
/// The most characters a program status title keeps, within the
/// protocol's 192 bytes.
const STATUS_TITLE: usize = 48;
/// What a completed turn says.
const READY: &str = "Ready for your next prompt";
/// What a failed turn says.
const FAILED: &str = "The turn ended with an error";

/// Saves the terminal's window and icon titles on its title stack.
pub(crate) const PUSH_TITLE: &str = "\x1b[22;0t";
/// Restores the titles [`PUSH_TITLE`] saved.
pub(crate) const POP_TITLE: &str = "\x1b[23;0t";
/// Removes the progress indicator.
pub(crate) const CLEAR_PROGRESS: &str = "\x1b]9;4;0\x07";
/// Removes the program status records Bake reported.
pub(crate) const CLEAR_STATUS: &str = "\x1b]7501;state=clear\x1b\\";

/// Which optional indicators the terminal gets. The title is always set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub(crate) progress: bool,
    pub(crate) notifications: bool,
    /// The terminal answered the Program Status Protocol's query.
    pub(crate) program_status: bool,
}

impl Capabilities {
    /// What the terminal `answered`, and for progress and notifications
    /// the settings' choices, or where unset, whether the terminal is
    /// Ghostty and does not track program status itself.
    pub(crate) fn resolve(
        env: impl Fn(&str) -> Option<String>,
        answered: &Answers,
        settings: &Settings,
    ) -> Self {
        let program_status = answered.program_status;
        let ghostty = ghostty(&env, answered) && !program_status;
        Self {
            progress: settings.show_terminal_progress.unwrap_or(ghostty),
            notifications: settings.terminal_notifications.unwrap_or(ghostty),
            program_status,
        }
    }
}

/// Whether the terminal is Ghostty: it names itself in `TERM_PROGRAM`, or,
/// where that is not passed on, as over SSH, its `TERM` is Ghostty's own
/// or its XTVERSION answer names it, as it does when `TERM` fell back to
/// `xterm-256color`. A multiplexer such as tmux or Herdr names itself
/// instead.
fn ghostty(env: &impl Fn(&str) -> Option<String>, answered: &Answers) -> bool {
    match env("TERM_PROGRAM").filter(|program| !program.is_empty()) {
        Some(program) => program == "ghostty",
        None => env("TERM").as_deref() == Some("xterm-ghostty") || answered.ghostty(),
    }
}

/// The title's directory: the last component of `cwd`, or all of it at
/// the root.
pub(crate) fn directory(cwd: &Path) -> String {
    cwd.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| cwd.to_string_lossy().into_owned())
}

/// An OSC 9;4 state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Progress {
    #[default]
    Clear,
    Busy,
    Paused,
    Error,
}

impl Progress {
    fn sequence(self) -> &'static str {
        match self {
            Self::Clear => CLEAR_PROGRESS,
            Self::Busy => "\x1b]9;4;3\x07",
            Self::Paused => "\x1b]9;4;4;100\x07",
            Self::Error => "\x1b]9;4;2;100\x07",
        }
    }

    /// Whether it is sent again to keep showing. The error state goes
    /// away on its own sooner than Ghostty would drop it.
    fn kept_alive(self) -> bool {
        matches!(self, Self::Busy | Self::Paused)
    }
}

/// How the last turn ended, as program status reports it until the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    Done,
    Error,
}

/// What one flush writes, and what restoration must then undo.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Output {
    pub(crate) sequence: String,
    /// The terminal's own title is now on its title stack.
    pub(crate) pushed_title: bool,
    /// Whether a progress indicator shows, when this flush changed that.
    pub(crate) progress: Option<bool>,
    /// A program status record was reported.
    pub(crate) status: bool,
}

/// The indicators' state: what the runtime's updates say, and what the
/// terminal was last sent.
#[derive(Debug)]
pub(crate) struct Indicators {
    capabilities: Capabilities,
    /// The title's directory ([`directory`]).
    dir: String,
    /// The session's display name.
    name: Option<String>,
    lifecycle: Lifecycle,
    /// False only once the terminal has reported losing focus: a terminal
    /// that never reports is taken to be in front.
    focused: bool,
    /// The approval request announced last, by generation.
    announced: Option<u64>,
    /// Until when a failed turn's error indicator shows.
    failed_until: Option<Duration>,
    /// Notification bodies waiting for the next flush.
    notes: Vec<String>,
    /// How the last turn ended, until the next starts.
    ended: Option<Ended>,
    /// The program status report sent last.
    status: Option<String>,
    title: Option<String>,
    pushed: bool,
    progress: Progress,
    progress_at: Duration,
}

impl Indicators {
    pub(crate) fn new(capabilities: Capabilities, dir: String) -> Self {
        Self {
            capabilities,
            dir,
            name: None,
            lifecycle: Lifecycle::default(),
            focused: true,
            announced: None,
            failed_until: None,
            notes: Vec::new(),
            ended: None,
            status: None,
            title: None,
            pushed: false,
            progress: Progress::Clear,
            progress_at: Duration::ZERO,
        }
    }

    /// Whether the terminal should report focus changes: only
    /// notifications read them.
    pub(crate) fn wants_focus(&self) -> bool {
        self.capabilities.notifications
    }

    /// The terminal reported gaining or losing focus.
    pub(crate) fn focus(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Follows one runtime update, `now` on the loop's clock.
    pub(crate) fn observe(&mut self, update: &RuntimeUpdate, now: Duration) {
        match update {
            RuntimeUpdate::Status(status) => self.name.clone_from(&status.name),
            RuntimeUpdate::TurnStarted { .. } | RuntimeUpdate::Replaced(_) => {
                self.failed_until = None;
                self.ended = None;
            }
            RuntimeUpdate::TurnEnded(outcome) => match outcome {
                Outcome::Completed => {
                    self.ended = Some(Ended::Done);
                    self.notify(READY);
                }
                Outcome::Failed => {
                    self.failed_until = Some(now + ERROR_HOLD);
                    self.ended = Some(Ended::Error);
                    self.notify(FAILED);
                }
                // Esc stopped it, so someone is there.
                Outcome::Interrupted => self.ended = None,
            },
            RuntimeUpdate::Approvals(queue) => {
                if let Some(front) = queue.first()
                    && self.announced != Some(front.generation)
                {
                    self.announced = Some(front.generation);
                    self.notify(&format!("{} needs approval", front.tool));
                }
            }
            // The desk sends `true` once for each question it starts.
            RuntimeUpdate::Asking(true) => self.notify(QUESTION_WAITS),
            _ => {}
        }
        self.lifecycle.observe(update);
    }

    fn notify(&mut self, body: &str) {
        if self.capabilities.notifications && !self.focused {
            self.notes.push(one_line(body, NOTE).replace(';', ","));
        }
    }

    fn title(&self) -> String {
        let marker = match self.lifecycle.activity() {
            Activity::Working => "◐ ",
            Activity::Blocked => "? ",
            Activity::Idle => "",
        };
        let title = match &self.name {
            Some(name) => format!("{marker}bake - {name} - {}", self.dir),
            None => format!("{marker}bake - {}", self.dir),
        };
        one_line(&title, TITLE)
    }

    /// A notification's title, which OSC 777 ends at its first `;`.
    fn note_title(&self) -> String {
        let title = format!("bake - {}", self.name.as_deref().unwrap_or(&self.dir));
        one_line(&title, NOTE).replace(';', ",")
    }

    /// The program status report for the session as it is now.
    fn status_report(&self) -> String {
        let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
        let (state, kind) = match (self.lifecycle.activity(), self.ended) {
            (Activity::Blocked, _) => (
                "blocked",
                Some(match self.lifecycle.waiting() {
                    Some(Wait::Question) => "question",
                    _ => "permission",
                }),
            ),
            (Activity::Working, _) => ("working", None),
            (Activity::Idle, Some(Ended::Done)) => ("done", None),
            (Activity::Idle, Some(Ended::Error)) => ("error", None),
            (Activity::Idle, None) => ("idle", None),
        };
        let mut report = format!("\x1b]7501;state={state}");
        if let Some(kind) = kind {
            report.push_str(&format!(":kind={kind}"));
        }
        report.push_str(":app=bake");
        if let Some(name) = &self.name {
            let title = one_line(name, STATUS_TITLE);
            if !title.is_empty() {
                report.push_str(&format!(":title={}", encode(&title)));
            }
        }
        let outcome = match state {
            "done" => Some(READY),
            "error" => Some(FAILED),
            _ => None,
        };
        let message = self.lifecycle.detail().or(outcome.map(str::to_owned));
        if let Some(message) = message {
            report.push_str(&format!(":msg={}", encode(&message)));
        }
        report.push_str("\x1b\\");
        report
    }

    fn wanted_progress(&self, now: Duration) -> Progress {
        if self.lifecycle.running() {
            match self.lifecycle.activity() {
                Activity::Blocked => Progress::Paused,
                _ => Progress::Busy,
            }
        } else if self.failed_until.is_some_and(|until| now < until) {
            Progress::Error
        } else {
            Progress::Clear
        }
    }

    /// What has changed since the last flush, and progress's keep-alive
    /// when due; `None` when nothing is to be written.
    pub(crate) fn flush(&mut self, now: Duration) -> Option<Output> {
        let mut sequence = String::new();
        let mut pushed_title = false;
        let title = self.title();
        if self.title.as_ref() != Some(&title) {
            if !self.pushed {
                sequence.push_str(PUSH_TITLE);
                self.pushed = true;
                pushed_title = true;
            }
            sequence.push_str(&format!("\x1b]0;{title}\x07"));
            self.title = Some(title);
        }
        let mut progress = None;
        if self.capabilities.progress {
            let wanted = self.wanted_progress(now);
            let due = wanted.kept_alive() && now >= self.progress_at + KEEPALIVE;
            if wanted != self.progress || due {
                sequence.push_str(wanted.sequence());
                if wanted != self.progress {
                    progress = Some(wanted != Progress::Clear);
                }
                self.progress = wanted;
                self.progress_at = now;
            }
        }
        let mut status = false;
        if self.capabilities.program_status {
            let report = self.status_report();
            if self.status.as_ref() != Some(&report) {
                sequence.push_str(&report);
                self.status = Some(report);
                status = true;
            }
        }
        if !self.notes.is_empty() {
            let title = self.note_title();
            for body in self.notes.drain(..) {
                sequence.push_str(&format!("\x1b]777;notify;{title};{body}\x07"));
            }
        }
        (!sequence.is_empty()).then_some(Output {
            sequence,
            pushed_title,
            progress,
            status,
        })
    }

    /// How long until a flush is due without an update: progress's
    /// keep-alive, or a failed turn's indicator going away.
    pub(crate) fn next_due(&self, now: Duration) -> Option<Duration> {
        let keep = self
            .progress
            .kept_alive()
            .then(|| (self.progress_at + KEEPALIVE).saturating_sub(now));
        let fail = (self.progress == Progress::Error)
            .then_some(self.failed_until)
            .flatten()
            .map(|until| until.saturating_sub(now));
        keep.into_iter().chain(fail).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bake_tui_view::runtime::{Approval, SessionStatus};

    const BUSY: &str = "\x1b]9;4;3\x07";
    const PAUSED: &str = "\x1b]9;4;4;100\x07";
    const ERROR: &str = "\x1b]9;4;2;100\x07";

    fn indicators(progress: bool, notifications: bool) -> Indicators {
        Indicators::new(
            Capabilities {
                progress,
                notifications,
                program_status: false,
            },
            "bake".into(),
        )
    }

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn turn() -> RuntimeUpdate {
        RuntimeUpdate::TurnStarted { seed: "s".into() }
    }

    fn named(name: &str) -> RuntimeUpdate {
        RuntimeUpdate::Status(SessionStatus {
            name: Some(name.into()),
            ..SessionStatus::default()
        })
    }

    fn approval(generation: u64, tool: &str) -> RuntimeUpdate {
        RuntimeUpdate::Approvals(vec![Approval {
            generation,
            tool: tool.into(),
            call_id: "1".into(),
            parent_call_id: None,
            reason: "why".into(),
            arguments: "what".into(),
            ..Default::default()
        }])
    }

    fn written(indicators: &mut Indicators, now: Duration) -> String {
        indicators
            .flush(now)
            .map(|output| output.sequence)
            .unwrap_or_default()
    }

    // Pi v1.4.0 `tui/test/terminal.test.ts`: "writes a valid OSC 9;4
    // clear sequence".
    #[test]
    fn the_clear_sequence_is_a_complete_osc_9_4() {
        assert_eq!(CLEAR_PROGRESS, "\x1b]9;4;0\x07");
    }

    #[test]
    fn ghostty_gets_progress_and_notifications_unless_settings_say_otherwise() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        let defaults = Settings::default();
        let silent = Answers::default();
        let on = Capabilities {
            progress: true,
            notifications: true,
            program_status: false,
        };
        for ghostty in [
            &[("TERM_PROGRAM", "ghostty"), ("TERM", "xterm-ghostty")][..],
            &[("TERM_PROGRAM", "ghostty"), ("TERM", "xterm-256color")],
            // Over SSH, only TERM comes along.
            &[("TERM_PROGRAM", ""), ("TERM", "xterm-ghostty")],
            &[("TERM", "xterm-ghostty")],
        ] {
            assert_eq!(Capabilities::resolve(env(ghostty), &silent, &defaults), on);
        }
        for other in [
            &[("TERM_PROGRAM", "herdr"), ("TERM", "xterm-256color")][..],
            // tmux names itself, whatever TERM it was given.
            &[("TERM_PROGRAM", "tmux"), ("TERM", "xterm-ghostty")],
            &[("TERM_PROGRAM", "iTerm.app")],
            &[],
        ] {
            assert_eq!(
                Capabilities::resolve(env(other), &silent, &defaults),
                Capabilities::default()
            );
        }
        let chosen = Settings {
            show_terminal_progress: Some(true),
            terminal_notifications: Some(false),
            ..Settings::default()
        };
        assert_eq!(
            Capabilities::resolve(env(&[("TERM_PROGRAM", "WezTerm")]), &silent, &chosen),
            Capabilities {
                progress: true,
                notifications: false,
                program_status: false,
            }
        );
        let off = Settings {
            show_terminal_progress: Some(false),
            terminal_notifications: Some(false),
            ..Settings::default()
        };
        assert_eq!(
            Capabilities::resolve(env(&[("TERM_PROGRAM", "ghostty")]), &silent, &off),
            Capabilities::default()
        );
        // Over SSH with a fallback TERM, Ghostty names itself when asked;
        // a multiplexer that names itself still wins.
        let named = Answers {
            version: Some("ghostty 1.3.1".into()),
            ..Answers::default()
        };
        assert_eq!(
            Capabilities::resolve(env(&[("TERM", "xterm-256color")]), &named, &defaults),
            on
        );
        assert_eq!(
            Capabilities::resolve(env(&[("TERM_PROGRAM", "tmux")]), &named, &defaults),
            Capabilities::default()
        );
    }

    #[test]
    fn a_terminal_that_tracks_program_status_gets_it_instead_of_progress() {
        let env = |name: &str| (name == "TERM_PROGRAM").then(|| "ghostty".to_owned());
        let rex = Answers {
            program_status: true,
            version: Some("ghostty 1.3.1".into()),
            ..Answers::default()
        };
        assert_eq!(
            Capabilities::resolve(env, &rex, &Settings::default()),
            Capabilities {
                progress: false,
                notifications: false,
                program_status: true,
            }
        );
        // The settings still choose.
        let chosen = Settings {
            terminal_notifications: Some(true),
            ..Settings::default()
        };
        assert!(Capabilities::resolve(env, &rex, &chosen).notifications);
    }

    fn reported(sequence: &str) -> Vec<String> {
        sequence
            .split("\x1b]7501;")
            .skip(1)
            .map(|report| report.split('\x1b').next().unwrap_or_default().to_owned())
            .collect()
    }

    fn b64(text: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    #[test]
    fn program_status_follows_the_turn_and_is_sent_only_when_it_changes() {
        let mut s = Indicators::new(
            Capabilities {
                program_status: true,
                ..Capabilities::default()
            },
            "bake".into(),
        );
        let first = s.flush(at(0)).unwrap();
        assert!(first.status);
        assert!(
            first
                .sequence
                .ends_with("\x1b]7501;state=idle:app=bake\x1b\\")
        );
        // No heartbeat: nothing changed, nothing is sent.
        assert_eq!(s.flush(at(5_000)), None);
        s.observe(&named("fix auth"), at(0));
        s.observe(&turn(), at(0));
        let title = b64("fix auth");
        assert_eq!(
            reported(&written(&mut s, at(0))),
            [format!("state=working:app=bake:title={title}")]
        );
        s.observe(&RuntimeUpdate::Phase("running bash".into()), at(0));
        assert_eq!(
            reported(&written(&mut s, at(0))),
            [format!(
                "state=working:app=bake:title={title}:msg={}",
                b64("running bash")
            )]
        );
        s.observe(&approval(1, "bash"), at(0));
        assert_eq!(
            reported(&written(&mut s, at(0))),
            [format!(
                "state=blocked:kind=permission:app=bake:title={title}:msg={}",
                b64("bash needs approval")
            )]
        );
        s.observe(&RuntimeUpdate::Approvals(vec![]), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Completed), at(0));
        assert_eq!(
            reported(&written(&mut s, at(0))),
            [format!(
                "state=done:app=bake:title={title}:msg={}",
                b64("Ready for your next prompt")
            )]
        );
        s.observe(&turn(), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Failed), at(0));
        assert_eq!(
            reported(&written(&mut s, at(0))),
            [format!(
                "state=error:app=bake:title={title}:msg={}",
                b64("The turn ended with an error")
            )]
        );
        // Esc stopped it: idle, as the protocol asks.
        s.observe(&turn(), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Interrupted), at(0));
        assert_eq!(
            reported(&written(&mut s, at(0))),
            [format!("state=idle:app=bake:title={title}")]
        );
    }

    // Bake: a question the model asked reports `blocked` with
    // `kind=question`, never its text; an approval over it reports
    // `permission`; and an unfocused terminal is told once per question.
    #[test]
    fn a_question_reports_its_own_kind_and_notifies_once() {
        let mut s = Indicators::new(
            Capabilities {
                program_status: true,
                notifications: true,
                ..Capabilities::default()
            },
            "bake".into(),
        );
        s.focus(false);
        s.flush(at(0));
        s.observe(&turn(), at(0));
        s.observe(&RuntimeUpdate::Asking(true), at(0));
        let sequence = written(&mut s, at(0));
        assert_eq!(
            reported(&sequence),
            [format!(
                "state=blocked:kind=question:app=bake:msg={}",
                b64("question needs your answer")
            )]
        );
        assert!(sequence.contains("]777;notify;bake - bake;question needs your answer"));
        s.observe(&approval(1, "bash"), at(0));
        let sequence = written(&mut s, at(0));
        assert!(reported(&sequence)[0].starts_with("state=blocked:kind=permission:"));
        s.observe(&RuntimeUpdate::Approvals(vec![]), at(0));
        let sequence = written(&mut s, at(0));
        assert!(reported(&sequence)[0].starts_with("state=blocked:kind=question:"));
        assert!(!sequence.contains("]777;"));
        s.observe(&RuntimeUpdate::Asking(false), at(0));
        assert_eq!(
            reported(&written(&mut s, at(0))),
            ["state=working:app=bake"]
        );
    }

    #[test]
    fn a_program_status_report_keeps_to_the_protocol() {
        let mut s = Indicators::new(
            Capabilities {
                program_status: true,
                ..Capabilities::default()
            },
            "bake".into(),
        );
        s.observe(&named(&"\x1b]7501;state=clear\x07é".repeat(40)), at(0));
        s.observe(&turn(), at(0));
        s.observe(&approval(1, "a\x1b\\b:c=d"), at(0));
        let sequence = written(&mut s, at(0));
        // The title comes first; the report is the rest, whole.
        let report = sequence
            .split_once("\x1b]7501;")
            .and_then(|(_, rest)| rest.strip_suffix("\x1b\\"))
            .unwrap();
        assert!(!report.contains('\x1b'));
        assert!(report.len() < 4096);
        for pair in report.split(':') {
            let (key, value) = pair.split_once('=').unwrap();
            assert!(key.chars().all(|c| c.is_ascii_lowercase()), "{pair}");
            assert!(
                value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_.,+/=-".contains(c)),
                "{pair}"
            );
            if key == "title" {
                let title = base64::engine::general_purpose::STANDARD
                    .decode(value)
                    .unwrap();
                assert!(title.len() <= 192);
            }
        }
    }

    #[test]
    fn the_title_names_the_session_and_marks_what_it_needs() {
        let mut s = indicators(false, false);
        let first = s.flush(at(0)).unwrap();
        assert_eq!(
            first,
            Output {
                sequence: format!("{PUSH_TITLE}\x1b]0;bake - bake\x07"),
                pushed_title: true,
                progress: None,
                status: false,
            }
        );
        assert_eq!(s.flush(at(0)), None);
        s.observe(&named("fix auth"), at(0));
        assert_eq!(written(&mut s, at(0)), "\x1b]0;bake - fix auth - bake\x07");
        s.observe(&turn(), at(0));
        assert_eq!(
            written(&mut s, at(0)),
            "\x1b]0;◐ bake - fix auth - bake\x07"
        );
        s.observe(&approval(1, "bash"), at(0));
        assert_eq!(
            written(&mut s, at(0)),
            "\x1b]0;? bake - fix auth - bake\x07"
        );
        s.observe(&RuntimeUpdate::Approvals(vec![]), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Completed), at(0));
        // Only the last state is written; the stack is pushed once.
        let output = s.flush(at(0)).unwrap();
        assert_eq!(output.sequence, "\x1b]0;bake - fix auth - bake\x07");
        assert!(!output.pushed_title);
        // A name from a session file cannot write sequences of its own.
        s.observe(&named("x\x07\x1b]0;evil\x1b\\\u{9c}y"), at(0));
        assert_eq!(
            written(&mut s, at(0)),
            "\x1b]0;bake - x ]0;evil \\ y - bake\x07"
        );
    }

    #[test]
    fn progress_follows_turns_and_is_kept_alive() {
        let mut s = indicators(true, false);
        s.flush(at(0));
        assert_eq!(s.next_due(at(0)), None);
        s.observe(&turn(), at(100));
        let started = s.flush(at(100)).unwrap();
        assert_eq!(started.sequence, format!("\x1b]0;◐ bake - bake\x07{BUSY}"));
        assert_eq!(started.progress, Some(true));
        assert_eq!(s.flush(at(600)), None);
        assert_eq!(s.next_due(at(600)), Some(at(500)));
        // Ghostty drops an indicator nobody refreshes.
        let alive = s.flush(at(1100)).unwrap();
        assert_eq!((alive.sequence.as_str(), alive.progress), (BUSY, None));
        s.observe(&approval(1, "bash"), at(1200));
        assert!(written(&mut s, at(1200)).ends_with(PAUSED));
        assert_eq!(written(&mut s, at(2200)), PAUSED);
        s.observe(&RuntimeUpdate::Approvals(vec![]), at(2300));
        assert!(written(&mut s, at(2300)).ends_with(BUSY));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Completed), at(2400));
        let ended = s.flush(at(2400)).unwrap();
        assert!(ended.sequence.ends_with(CLEAR_PROGRESS));
        assert_eq!(ended.progress, Some(false));
        assert_eq!(s.next_due(at(2400)), None);
        assert_eq!(s.flush(at(9000)), None);
    }

    #[test]
    fn a_failed_turn_shows_an_error_for_a_while() {
        let mut s = indicators(true, false);
        s.observe(&turn(), at(0));
        s.flush(at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Failed), at(500));
        let failed = s.flush(at(500)).unwrap();
        assert!(failed.sequence.ends_with(ERROR));
        assert_eq!(failed.progress, Some(true));
        assert_eq!(s.next_due(at(500)), Some(ERROR_HOLD));
        assert_eq!(s.flush(at(5000)), None);
        let cleared = s.flush(at(500) + ERROR_HOLD).unwrap();
        assert_eq!(
            (cleared.sequence.as_str(), cleared.progress),
            (CLEAR_PROGRESS, Some(false))
        );
        // A new turn replaces the error at once.
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Failed), at(20_000));
        s.flush(at(20_000));
        s.observe(&turn(), at(20_100));
        assert!(written(&mut s, at(20_100)).ends_with(BUSY));
    }

    #[test]
    fn without_progress_only_the_title_is_written() {
        let mut s = indicators(false, false);
        s.observe(&turn(), at(0));
        assert_eq!(
            written(&mut s, at(0)),
            format!("{PUSH_TITLE}\x1b]0;◐ bake - bake\x07")
        );
        assert_eq!(s.flush(at(5000)), None);
        assert_eq!(s.next_due(at(5000)), None);
    }

    #[test]
    fn notifications_wait_for_the_terminal_to_lose_focus() {
        let mut s = indicators(false, true);
        assert!(s.wants_focus());
        s.flush(at(0));
        s.observe(&turn(), at(0));
        s.observe(&approval(1, "bash"), at(0));
        s.observe(&RuntimeUpdate::Approvals(vec![]), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Completed), at(0));
        assert!(!written(&mut s, at(0)).contains("777"));
        s.focus(false);
        s.observe(&named("auth; part 2"), at(0));
        s.observe(&turn(), at(0));
        s.observe(&approval(2, "edit"), at(0));
        // The same request, still displayed, is announced once.
        s.observe(&approval(2, "edit"), at(0));
        s.observe(&RuntimeUpdate::Approvals(vec![]), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Failed), at(0));
        s.observe(&turn(), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Interrupted), at(0));
        s.observe(&turn(), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Completed), at(0));
        let sequence = written(&mut s, at(0));
        let notes: Vec<&str> = sequence
            .split("\x1b]777;notify;")
            .skip(1)
            .map(|note| note.trim_end_matches('\x07'))
            .collect();
        assert_eq!(
            notes,
            [
                "bake - auth, part 2;edit needs approval",
                "bake - auth, part 2;The turn ended with an error",
                "bake - auth, part 2;Ready for your next prompt",
            ]
        );
        s.focus(true);
        s.observe(&turn(), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Completed), at(0));
        assert!(!written(&mut s, at(0)).contains("777"));
    }

    #[test]
    fn notifications_that_are_off_never_queue() {
        let mut s = indicators(true, false);
        assert!(!s.wants_focus());
        s.focus(false);
        s.observe(&turn(), at(0));
        s.observe(&RuntimeUpdate::TurnEnded(Outcome::Completed), at(0));
        assert!(!written(&mut s, at(0)).contains("777"));
    }

    #[test]
    fn the_directory_is_the_last_component_or_the_root() {
        assert_eq!(directory(Path::new("/home/me/bake")), "bake");
        assert_eq!(directory(Path::new("/")), "/");
    }

    /// `sequence` without the framing the indicators write, which leaves the
    /// texts they carry.
    fn texts(sequence: &str) -> String {
        let mut rest = sequence.to_owned();
        for frame in [
            PUSH_TITLE,
            BUSY,
            PAUSED,
            ERROR,
            CLEAR_PROGRESS,
            "\x1b]0;",
            "\x1b]777;notify;",
            "\x07",
        ] {
            rest = rest.replace(frame, "\n");
        }
        rest
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(256))]
        #[test]
        fn carried_text_never_holds_a_control_character(
            name in proptest::prelude::any::<String>(),
            tool in proptest::prelude::any::<String>(),
        ) {
            let mut s = indicators(true, true);
            s.focus(false);
            s.observe(&named(&name), at(0));
            s.observe(&turn(), at(0));
            s.observe(&approval(1, &tool), at(0));
            let sequence = written(&mut s, at(0));
            let texts = texts(&sequence);
            proptest::prop_assert!(
                !texts.chars().any(|c| c != '\n' && c.is_control()),
                "{:?}", sequence
            );
            // A notification's title and body stay two fields.
            for note in sequence.split("\x1b]777;notify;").skip(1) {
                proptest::prop_assert_eq!(note.matches(';').count(), 1);
            }
        }
    }
}
