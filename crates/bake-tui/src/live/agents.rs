//! The session's subagents as the view shows them
//! ([`bake_tui_view::agents`]): each child [`SubagentHost::list`] reports,
//! with what it is doing or how its last run in this process ended and what
//! that run said. A session without the subagent tools has none, and a
//! resumed session lists the children its file records as saved.
//!
//! The host reports neither when a run started nor what it is doing, so
//! [`Runs`] keeps both: a run's clock starts when the driver first sees it
//! running, which it looks for every 250 ms, and what the child is doing is
//! read from the end of its session file.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use bake_coding_agent::subagents::messages::StopReason;
use bake_coding_agent::subagents::{ChildRow, Status, SubagentHost};
use bake_tui_view::agents::{Agent, AgentState, Ended};
use bake_tui_view::copy;
use serde_json::Value;

/// The most of a session file's end read for what its child is doing.
const TAIL_BYTES: u64 = 64 * 1024;

/// The most characters of a child's last line kept.
const LINE_CHARS: usize = 160;

/// The runs the driver has seen, one per child it still lists.
#[derive(Debug, Default)]
pub struct Runs(Vec<SeenRun>);

/// One child's latest run.
#[derive(Debug)]
struct SeenRun {
    child: String,
    run: u64,
    started: Instant,
    /// How long it took, once it was seen ended.
    took: Option<Duration>,
    /// The session file's size and modification time when `activity` was
    /// read from it.
    stamp: Option<(u64, SystemTime)>,
    activity: Option<String>,
}

impl Runs {
    /// The children `host` keeps, in start order, as seen at `now`; none
    /// without a host.
    pub fn agents(&mut self, host: Option<&SubagentHost>, now: Instant) -> Vec<Agent> {
        self.follow(&host.map(SubagentHost::list).unwrap_or_default(), now)
    }

    fn follow(&mut self, rows: &[ChildRow], now: Instant) -> Vec<Agent> {
        self.0
            .retain(|seen| rows.iter().any(|row| row.id == seen.child));
        rows.iter()
            .map(|row| {
                let mut agent = agent(row);
                if let Some(seen) = self.seen(row, now) {
                    agent.elapsed = Some(seen.took.unwrap_or(now - seen.started));
                    if row.status == Status::Running {
                        seen.read(row.file.as_deref());
                        agent.detail.clone_from(&seen.activity);
                    }
                }
                agent
            })
            .collect()
    }

    /// `row`'s current or last run, if the driver saw it running.
    fn seen(&mut self, row: &ChildRow, now: Instant) -> Option<&mut SeenRun> {
        let at = self.0.iter().position(|seen| seen.child == row.id);
        if row.status == Status::Running
            && at.is_none_or(|at| self.0[at].run != row.run || self.0[at].took.is_some())
        {
            if let Some(at) = at {
                self.0.remove(at);
            }
            self.0.push(SeenRun {
                child: row.id.clone(),
                run: row.run,
                started: now,
                took: None,
                stamp: None,
                activity: None,
            });
            return self.0.last_mut();
        }
        let seen = self.0.get_mut(at?).filter(|seen| seen.run == row.run)?;
        if row.status != Status::Running {
            seen.took.get_or_insert(now - seen.started);
        }
        Some(seen)
    }
}

impl SeenRun {
    /// Reads what the child is doing when its file changed since the last
    /// read. A file that cannot be read, or whose end holds no whole
    /// message, changes nothing.
    fn read(&mut self, file: Option<&Path>) {
        let Some(file) = file else { return };
        let stamp = std::fs::metadata(file)
            .ok()
            .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
        if stamp.is_none() || stamp == self.stamp {
            return;
        }
        if let Ok(tail) = tail(file)
            && let Some(activity) = activity(&tail)
        {
            self.stamp = stamp;
            self.activity = activity;
        }
    }
}

/// The last [`TAIL_BYTES`] of `file`, from the start of a line.
fn tail(file: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(file)?;
    let from = file.metadata()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(if from == 0 {
        text.into_owned()
    } else {
        text.split_once('\n')
            .map_or_else(String::new, |(_, rest)| rest.to_owned())
    })
}

/// What the child whose session file ends in `tail` is doing: the tool call
/// it is in and the last line it wrote, as the crew panel words a spawned
/// agent's. `Some(None)` before it answers its newest prompt; `None` when
/// `tail` does not reach back to a message of its own or a prompt.
fn activity(tail: &str) -> Option<Option<String>> {
    let mut settled = HashSet::new();
    let mut tool: Option<Option<String>> = None;
    let mut line = None;
    for entry in tail.lines().rev() {
        // A line still being written is no entry yet.
        let Ok(entry) = serde_json::from_str::<Value>(entry) else {
            continue;
        };
        let message = &entry["message"];
        match (entry["type"].as_str(), message["role"].as_str()) {
            (Some("message"), Some("toolResult")) => {
                settled.extend(message["toolCallId"].as_str().map(str::to_owned));
            }
            (Some("message"), Some("assistant")) => {
                let blocks = message["content"].as_array().map_or(&[][..], Vec::as_slice);
                // Only its newest message can have a call under way.
                tool.get_or_insert_with(|| {
                    blocks
                        .iter()
                        .filter(|block| block["type"] == "toolCall")
                        .find(|block| block["id"].as_str().is_some_and(|id| !settled.contains(id)))
                        .and_then(|block| block["name"].as_str())
                        .map(str::to_owned)
                });
                line = blocks
                    .iter()
                    .rev()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .flat_map(|text| text.lines().rev())
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(|line| line.chars().take(LINE_CHARS).collect::<String>());
                if line.is_some() {
                    break;
                }
            }
            // What came before a prompt or a message to it is not what it
            // is doing now.
            (Some("message"), Some("user")) | (Some("custom_message"), _) => {
                tool.get_or_insert(None);
                break;
            }
            _ => {}
        }
    }
    let words: Vec<String> = tool?.into_iter().chain(line).collect();
    Some((!words.is_empty()).then(|| words.join(copy::STATUS_SEP)))
}

fn agent(row: &ChildRow) -> Agent {
    let ended = row.settled.as_ref().map(|settled| match settled.stop {
        StopReason::Completed => Ended::Completed,
        StopReason::Error | StopReason::MaxTokens => Ended::Failed,
        StopReason::Aborted | StopReason::Interrupted => Ended::Stopped,
    });
    let state = match row.status {
        Status::Starting => AgentState::Starting,
        Status::Running => AgentState::Working,
        Status::Idle => AgentState::Idle(ended),
        Status::Ready => AgentState::Saved(ended),
        Status::Unavailable => AgentState::Unavailable,
    };
    // A failure's diagnostic says more than whatever it last wrote. While a
    // run is under way, an earlier one's words are not what it is doing.
    let at_rest = !matches!(row.status, Status::Starting | Status::Running);
    let detail = row
        .settled
        .as_ref()
        .filter(|_| at_rest)
        .and_then(|settled| {
            settled
                .diagnostic
                .clone()
                .filter(|_| ended == Some(Ended::Failed))
                .or_else(|| settled.closing.clone())
        });
    Agent {
        id: row.id.clone(),
        name: row.label.clone(),
        state,
        route: Some(row.route.clone()),
        detail,
        elapsed: None,
        file: row.file.as_ref().map(|file| file.display().to_string()),
    }
}

/// Whether two reports differ in more than their running clocks, which the
/// view advances itself.
pub fn changed(old: &[Agent], new: &[Agent]) -> bool {
    let still = |agent: &Agent| Agent {
        elapsed: agent.elapsed.filter(|_| agent.state != AgentState::Working),
        ..agent.clone()
    };
    old.len() != new.len() || old.iter().zip(new).any(|(a, b)| still(a) != still(b))
}

/// Stops the current run of the child `id` names for the user, as
/// `interrupt_agent` does; its settlement notice reaches the model. An id no
/// longer kept is ignored.
pub fn stop(host: Option<&SubagentHost>, id: &str) {
    if let Some(host) = host {
        let _ = host.interrupt(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bake_coding_agent::subagents::Settlement;
    use serde_json::json;
    use std::path::PathBuf;

    fn row(status: Status, stop: Option<StopReason>) -> ChildRow {
        ChildRow {
            id: "child-1".into(),
            status,
            label: "count things".into(),
            route: "faux/faux-2".into(),
            run: 1,
            settled: stop.map(|stop| Settlement {
                run: 1,
                stop,
                closing: Some("12 files".into()),
                diagnostic: Some("request failed".into()),
            }),
            file: Some(PathBuf::from("/s/subagents/child-1.jsonl")),
        }
    }

    // Every status and stop reason maps to the view's state, and a failed
    // run shows its diagnostic, any other its closing message.
    #[test]
    fn rows_map_to_states_and_last_words() {
        let cases = [
            (row(Status::Starting, None), AgentState::Starting, None),
            (row(Status::Running, None), AgentState::Working, None),
            (
                row(Status::Idle, Some(StopReason::Completed)),
                AgentState::Idle(Some(Ended::Completed)),
                Some("12 files"),
            ),
            (
                row(Status::Idle, Some(StopReason::MaxTokens)),
                AgentState::Idle(Some(Ended::Failed)),
                Some("request failed"),
            ),
            (
                row(Status::Ready, Some(StopReason::Error)),
                AgentState::Saved(Some(Ended::Failed)),
                Some("request failed"),
            ),
            (
                row(Status::Idle, Some(StopReason::Aborted)),
                AgentState::Idle(Some(Ended::Stopped)),
                Some("12 files"),
            ),
            (
                row(Status::Ready, Some(StopReason::Interrupted)),
                AgentState::Saved(Some(Ended::Stopped)),
                Some("12 files"),
            ),
            (row(Status::Ready, None), AgentState::Saved(None), None),
            (
                row(Status::Unavailable, None),
                AgentState::Unavailable,
                None,
            ),
        ];
        for (row, state, detail) in cases {
            let shown = agent(&row);
            assert_eq!(
                (shown.state, shown.detail.as_deref()),
                (state, detail),
                "{row:?}"
            );
            assert_eq!(
                (
                    shown.id.as_str(),
                    shown.name.as_str(),
                    shown.route.as_deref()
                ),
                ("child-1", "count things", Some("faux/faux-2"))
            );
            assert_eq!(shown.file.as_deref(), Some("/s/subagents/child-1.jsonl"));
        }
        assert!(Runs::default().agents(None, Instant::now()).is_empty());
        stop(None, "child-1");
    }

    // A run's clock starts when it is first seen running and stops when it
    // is seen ended; its next run starts afresh, and a run never seen
    // running has no time.
    #[test]
    fn a_runs_time_goes_from_its_first_sight_to_its_end() {
        let mut runs = Runs::default();
        let start = Instant::now();
        let mut at = |row: &ChildRow, seconds| {
            runs.follow(
                std::slice::from_ref(row),
                start + Duration::from_secs(seconds),
            )[0]
            .elapsed
            .map(|elapsed| elapsed.as_secs())
        };
        let done = row(Status::Idle, Some(StopReason::Completed));
        assert_eq!(at(&row(Status::Starting, None), 0), None);
        assert_eq!(at(&row(Status::Running, None), 2), Some(0));
        assert_eq!(at(&row(Status::Running, None), 7), Some(5));
        assert_eq!(at(&done, 8), Some(6));
        assert_eq!(at(&done, 60), Some(6));
        // A second run, still showing how the first one ended.
        let mut again = row(Status::Starting, Some(StopReason::Completed));
        again.run = 2;
        assert_eq!(at(&again, 61), None);
        again.status = Status::Running;
        assert_eq!(at(&again, 62), Some(0));
        assert_eq!(at(&again, 65), Some(3));
        // One that began and ended between two looks was not seen.
        again.status = Status::Idle;
        again.run = 3;
        assert_eq!(at(&again, 66), None);
        // A clock that only goes on is no new report; its end is.
        let mut runs = Runs::default();
        let first = runs.follow(&[row(Status::Running, None)], start);
        let later = runs.follow(
            &[row(Status::Running, None)],
            start + Duration::from_secs(9),
        );
        assert_ne!(first, later);
        assert!(!changed(&first, &later));
        let ended = runs.follow(&[done], start + Duration::from_secs(9));
        assert!(changed(&later, &ended));
        assert!(changed(&ended, &[]));
    }

    // A working child shows the call it is in and the last line it wrote,
    // from its session file, never an earlier run's words.
    #[test]
    fn a_working_child_shows_what_its_session_file_ends_on() {
        let message = |value: Value| json!({ "type": "message", "message": value }).to_string();
        let user =
            message(json!({ "role": "user", "content": [{ "type": "text", "text": "go" }] }));
        let calls = message(json!({ "role": "assistant", "content": [
            { "type": "text", "text": "Looking around.\nReading the parser.\n" },
            { "type": "toolCall", "id": "c1", "name": "read", "arguments": {} },
            { "type": "toolCall", "id": "c2", "name": "bash", "arguments": {} },
        ] }));
        let result = |id: &str| message(json!({ "role": "toolResult", "toolCallId": id }));
        let silent = message(json!({ "role": "assistant", "content": [
            { "type": "toolCall", "id": "c3", "name": "grep", "arguments": {} },
        ] }));
        let notice = json!({ "type": "custom_message", "content": "more" }).to_string();
        let read = |lines: &[&String]| {
            activity(
                &lines
                    .iter()
                    .map(|line| format!("{line}\n"))
                    .collect::<String>(),
            )
        };
        let shown = |text: &str| Some(Some(text.to_owned()));
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[&result("c0")]), None);
        assert_eq!(read(&[&user]), Some(None));
        assert_eq!(read(&[&user, &calls]), shown("read · Reading the parser."));
        let first = result("c1");
        assert_eq!(
            read(&[&user, &calls, &first]),
            shown("bash · Reading the parser.")
        );
        let second = result("c2");
        assert_eq!(
            read(&[&user, &calls, &first, &second]),
            shown("Reading the parser.")
        );
        // A message of calls alone keeps the line before it, and a line cut
        // off mid-write is passed over.
        let torn = calls[..40].to_owned();
        assert_eq!(
            read(&[&user, &calls, &first, &second, &silent, &torn]),
            shown("grep · Reading the parser.")
        );
        assert_eq!(read(&[&user, &silent]), shown("grep"));
        assert_eq!(read(&[&user, &calls, &notice]), Some(None));
    }

    // The file is read only when it changed, and only its end.
    #[test]
    fn a_long_session_file_is_read_from_its_end() {
        let dir = std::env::temp_dir().join(format!("bake-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("directory");
        let file = dir.join("child.jsonl");
        let said = |text: &str| {
            json!({ "type": "message", "message": { "role": "assistant", "content": [
                { "type": "text", "text": text },
            ] } })
            .to_string()
        };
        let long = format!("{}\n{}\n", said(&"é".repeat(50_000)), said("At the end."));
        std::fs::write(&file, &long).expect("written");
        assert_eq!(
            tail(&file).expect("read"),
            format!("{}\n", said("At the end."))
        );
        let mut child = row(Status::Running, None);
        child.file = Some(file.clone());
        let mut runs = Runs::default();
        let mut shown = |child: &ChildRow| {
            runs.follow(std::slice::from_ref(child), Instant::now())[0]
                .detail
                .clone()
        };
        assert_eq!(shown(&child).as_deref(), Some("At the end."));
        // An end inside one long entry says nothing new.
        std::fs::write(&file, format!("{long}{}\n", said(&"x".repeat(100_000)))).expect("written");
        assert_eq!(shown(&child).as_deref(), Some("At the end."));
        std::fs::remove_dir_all(&dir).expect("removed");
        assert_eq!(shown(&child).as_deref(), Some("At the end."));
    }
}
