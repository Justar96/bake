//! The runtime port: where the loop sends the view's runtime effects and
//! where runtime updates come from. The preview's [`FixturePort`] runs
//! [`Fixture`] on its own thread; a live session's port is
//! [`crate::live::LivePort`].

use std::io;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use bake_tui_view::dialog::DialogAnswer;
use bake_tui_view::runtime::{ApprovalAnswer, Prompt, RuntimeUpdate};

use crate::fixture::Fixture;

/// What the loop asks of the runtime.
#[derive(Debug)]
pub enum Request {
    Submit(Prompt),
    Cancel,
    /// Send every waiting prompt now.
    SendPending,
    /// Answer the approval request `generation` names.
    Answer {
        generation: u64,
        answer: ApprovalAnswer,
    },
    /// Answer the dialog `id` names. `Debug` shows a secret answer only as
    /// its length ([`bake_tui_view::dialog::SecretText`]).
    Dialog {
        id: u64,
        answer: DialogAnswer,
    },
    /// Stop the background shell with this id, for the user.
    StopJob(String),
    /// Stop the current run of the subagent with this id, for the user.
    StopAgent(String),
    /// Move to the model's next thinking level.
    CycleThinking,
    /// Watch the transcript of the spawned agent with this id, or stop.
    WatchCrew(Option<u64>),
}

/// Runs the fixture on a thread. Requests go in over a channel; updates
/// come out through `send`, on the loop's clock, in the order the fixture
/// produced them. Dropping or stopping the port joins the thread, so no
/// update arrives after it.
pub struct FixturePort {
    requests: Option<Sender<Request>>,
    thread: Option<JoinHandle<()>>,
}

impl FixturePort {
    /// Starts the thread. `send` returns `false` once the loop has gone, which
    /// ends the thread.
    pub fn start(
        clock: Instant,
        send: impl Fn(RuntimeUpdate) -> bool + Send + 'static,
    ) -> io::Result<Self> {
        let (requests, inbox) = mpsc::channel::<Request>();
        let thread = thread::Builder::new()
            .name("bake-tui-fixture".into())
            .spawn(move || {
                let mut fixture = Fixture::default();
                let emit = |updates: Vec<RuntimeUpdate>| updates.into_iter().all(&send);
                if !emit(fixture.open(clock.elapsed())) {
                    return;
                }
                loop {
                    let request = match fixture.next_due() {
                        Some(due) => {
                            let wait = due.saturating_sub(clock.elapsed());
                            match inbox.recv_timeout(wait) {
                                Ok(request) => Some(request),
                                Err(RecvTimeoutError::Timeout) => None,
                                Err(RecvTimeoutError::Disconnected) => return,
                            }
                        }
                        None => match inbox.recv() {
                            Ok(request) => Some(request),
                            Err(_) => return,
                        },
                    };
                    let now = clock.elapsed();
                    // Updates already due go first, so a request lands
                    // where the timeline had reached.
                    let mut updates = fixture.advance(now);
                    match request {
                        Some(Request::Submit(prompt)) => {
                            updates.extend(fixture.submit(prompt.submission, now));
                        }
                        Some(Request::Cancel) => updates.extend(fixture.cancel(now)),
                        Some(Request::SendPending) => updates.extend(fixture.send_pending(now)),
                        // Its sample tasks stop as a runtime's would, though
                        // none of them runs.
                        Some(Request::StopJob(id)) => updates.extend(fixture.stop_job(&id, now)),
                        Some(Request::StopAgent(id)) => {
                            updates.extend(fixture.stop_agent(&id, now))
                        }
                        // The fixture asks for no approval, opens no dialog,
                        // has no model, and spawns no agents.
                        Some(
                            Request::Answer { .. }
                            | Request::Dialog { .. }
                            | Request::CycleThinking
                            | Request::WatchCrew(_),
                        )
                        | None => {}
                    }
                    updates.extend(fixture.advance(now));
                    if !emit(updates) {
                        return;
                    }
                }
            })?;
        Ok(Self {
            requests: Some(requests),
            thread: Some(thread),
        })
    }

    /// Passes a request on; one sent after the thread ended is dropped.
    pub fn request(&self, request: Request) {
        if let Some(requests) = &self.requests {
            let _ = requests.send(request);
        }
    }

    /// Ends the thread and waits for it; reports a panic in it.
    pub fn stop(mut self) -> io::Result<()> {
        self.join()
    }

    fn join(&mut self) -> io::Result<()> {
        // Closing the channel wakes the thread, which then returns.
        self.requests = None;
        match self.thread.take().map(JoinHandle::join) {
            Some(Err(_)) => Err(io::Error::other("the fixture runtime panicked")),
            _ => Ok(()),
        }
    }
}

impl Drop for FixturePort {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bake_tui_view::agents::{AgentState, Ended};
    use bake_tui_view::jobs::JobState;
    use bake_tui_view::runtime::Submission;
    use bake_tui_view::state::Outcome;
    use std::time::Duration;

    /// How long a test waits for an update before failing.
    const PATIENCE: Duration = Duration::from_secs(10);

    #[test]
    fn a_submitted_prompt_runs_to_its_end_and_stop_joins_the_thread() {
        let (sender, updates) = mpsc::channel();
        let port = FixturePort::start(Instant::now(), move |u| sender.send(u).is_ok()).unwrap();
        port.request(Request::Submit(Submission::FollowUp("hi".into()).into()));
        let mut seen = Vec::new();
        loop {
            let update = updates.recv_timeout(PATIENCE).expect("an update");
            let done = update == RuntimeUpdate::TurnEnded(Outcome::Completed);
            seen.push(update);
            if done {
                break;
            }
        }
        // The sample tasks come first, as a session's tasks do when it opens.
        assert!(matches!(seen[0], RuntimeUpdate::Agents(_)));
        assert!(matches!(seen[1], RuntimeUpdate::Jobs(_)));
        assert!(matches!(seen[3], RuntimeUpdate::TurnStarted { .. }));
        port.stop().unwrap();
        // The thread has ended, so its sender is gone.
        assert!(updates.recv().is_err());
    }

    #[test]
    fn a_stop_request_stops_a_sample_task() {
        let (sender, updates) = mpsc::channel();
        let port = FixturePort::start(Instant::now(), move |u| sender.send(u).is_ok()).unwrap();
        port.request(Request::StopJob("bash-2".into()));
        port.request(Request::StopAgent("sample-explorer".into()));
        let mut stopped = (false, false);
        while stopped != (true, true) {
            match updates.recv_timeout(PATIENCE).expect("an update") {
                RuntimeUpdate::Jobs(jobs) if jobs.iter().any(|job| job.id == "bash-2") => {
                    stopped.0 |= jobs
                        .iter()
                        .any(|job| job.id == "bash-2" && matches!(job.state, JobState::Killed(_)));
                }
                RuntimeUpdate::Agents(agents) => {
                    stopped.1 |= agents.iter().any(|agent| {
                        agent.id == "sample-explorer"
                            && agent.state == AgentState::Idle(Some(Ended::Stopped))
                    });
                }
                _ => {}
            }
        }
        port.stop().unwrap();
    }

    #[test]
    fn a_cancel_ends_the_turn_at_once() {
        let (sender, updates) = mpsc::channel();
        let port = FixturePort::start(Instant::now(), move |u| sender.send(u).is_ok()).unwrap();
        port.request(Request::Submit(Submission::FollowUp("hi".into()).into()));
        port.request(Request::Cancel);
        let ended = std::iter::from_fn(|| updates.recv_timeout(PATIENCE).ok())
            .find(|u| matches!(u, RuntimeUpdate::TurnEnded(_)));
        assert_eq!(ended, Some(RuntimeUpdate::TurnEnded(Outcome::Interrupted)));
        drop(port);
        assert!(updates.recv().is_err(), "dropping joins the thread");
    }
}
