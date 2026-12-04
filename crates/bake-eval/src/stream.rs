//! What a `bake -p --output-format stream-json` run printed.
//!
//! The output is untrusted text: a line that is not a JSON object, or an
//! event without the members read here, is skipped, never an error.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Counts of observable harness behavior. No tool inputs, outputs, or fingerprints
/// are retained in the sample record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Interventions {
    /// Calls refused by the harness's tool argument schema validator.
    pub schema_rejections: u64,
    /// Calls refused because their tool name was unavailable.
    pub unknown_tools: u64,
    /// Foreground shell calls that continued as background jobs.
    pub foreground_handoffs: u64,
    /// Automatic provider retries scheduled by the session.
    pub provider_retries: u64,
    /// Summary retry attempts that started.
    pub summary_retries: u64,
    /// Compactions started after a context overflow or recoverable length stop.
    pub overflow_compactions: u64,
    /// Streaks of at least three consecutive top-level failures with the same
    /// tool, equivalent arguments, and unchanged error evidence.
    pub repeated_tool_failure_streaks: u64,
    /// Qualifying streaks immediately followed by success from the same tool.
    pub recovered_tool_failure_streaks: u64,
}

/// The measures read from one run's standard output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Measures {
    /// The result object, the last line of a run that ended by itself.
    pub result: Option<RunResult>,
    /// Tool calls the model issued.
    pub tool_calls: u64,
    /// Tool calls a tool made for the model, as `codemode` does.
    pub nested_calls: u64,
    /// Calls of either kind that ended in an error.
    pub tool_errors: u64,
    /// Model responses that called a tool.
    pub tool_responses: u64,
    /// Model responses that called more than one tool.
    pub batched_responses: u64,
    /// Observable recovery and repeated-failure counts.
    pub interventions: Interventions,
}

/// The members of the result object the runner keeps.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunResult {
    /// `success`, `error`, `truncated`, `budget_exhausted`, or `cancelled`.
    pub subtype: String,
    /// The final answer's text.
    pub answer: String,
    /// What went wrong, when something did.
    pub error: Option<String>,
    /// Model requests admitted.
    pub model_calls: u64,
    /// Agent turns.
    pub turns: u64,
    /// From the first prompt to the end of the run.
    pub duration_ms: u64,
    /// Uncached input tokens.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write: u64,
    /// Every token the run used.
    pub total_tokens: u64,
    /// The cost from the model's prices; 0 when it declares none.
    pub cost_usd: f64,
}

fn count(value: Option<&Value>) -> u64 {
    value.and_then(Value::as_u64).unwrap_or(0)
}

fn text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn result(event: &Value) -> RunResult {
    let usage = event.get("usage");
    let member = |name: &str| count(usage.and_then(|usage| usage.get(name)));
    RunResult {
        subtype: text(event.get("subtype")),
        answer: text(event.get("result")),
        error: event
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned),
        model_calls: count(event.get("modelCalls")),
        turns: count(event.get("numTurns")),
        duration_ms: count(event.get("durationMs")),
        input: member("input"),
        output: member("output"),
        cache_read: member("cacheRead"),
        cache_write: member("cacheWrite"),
        total_tokens: member("totalTokens"),
        cost_usd: event
            .get("costUsd")
            .and_then(Value::as_f64)
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
            .unwrap_or(0.0),
    }
}

/// The tool calls of an assistant message, 0 for any other message.
fn calls_in(message: Option<&Value>) -> u64 {
    let Some(message) = message else { return 0 };
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return 0;
    }
    message
        .get("content")
        .and_then(Value::as_array)
        .map_or(0, |blocks| {
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("toolCall"))
                .count() as u64
        })
}

const REPEATED_FAILURE_THRESHOLD: u64 = 3;
const MAX_TRACKED_CALLS: usize = 1024;

#[derive(Default)]
struct ToolFailures {
    hash: RandomState,
    pending: HashMap<u64, u64>,
    streak: Option<FailureStreak>,
}

struct FailureStreak {
    tool: u64,
    evidence: u64,
    length: u64,
}

impl ToolFailures {
    fn start(&mut self, event: &Value) {
        if self.pending.len() < MAX_TRACKED_CALLS
            && let Some(id) = event.get("toolCallId").and_then(Value::as_str)
            && let Some(args) = event.get("args").filter(|args| args.is_object())
        {
            self.pending
                .insert(self.hash.hash_one(id), self.hash.hash_one(args));
        }
    }

    fn end(&mut self, event: &Value, counts: &mut Interventions) {
        let args = event
            .get("toolCallId")
            .and_then(Value::as_str)
            .and_then(|id| self.pending.remove(&self.hash.hash_one(id)));
        let previous = self.streak.take();
        let Some(name) = event.get("toolName").and_then(Value::as_str) else {
            return;
        };
        let tool = self.hash.hash_one(name);
        let Some(is_error) = event.get("isError").and_then(Value::as_bool) else {
            return;
        };
        if !is_error {
            if args.is_some()
                && previous.is_some_and(|streak| {
                    streak.tool == tool && streak.length >= REPEATED_FAILURE_THRESHOLD
                })
            {
                counts.recovered_tool_failure_streaks += 1;
            }
            return;
        }
        let Some(args) = args else { return };
        let Some(result) = event.get("result") else {
            return;
        };
        let Some(content) = result.get("content").and_then(Value::as_array) else {
            return;
        };
        if content.is_empty() || error_text(event) == Some("Operation aborted") {
            return;
        }
        let evidence = self.hash.hash_one((
            args,
            content,
            result.get("structuredContent"),
            result.get("details"),
        ));
        let length = previous
            .filter(|streak| streak.tool == tool && streak.evidence == evidence)
            .map_or(1, |streak| streak.length + 1);
        if length == REPEATED_FAILURE_THRESHOLD {
            counts.repeated_tool_failure_streaks += 1;
        }
        self.streak = Some(FailureStreak {
            tool,
            evidence,
            length,
        });
    }
}

fn is_nested(event: &Value) -> bool {
    event
        .get("parentToolCallId")
        .is_some_and(|parent| !parent.is_null())
}

fn error_text(event: &Value) -> Option<&str> {
    let blocks = event.get("result")?.get("content")?.as_array()?;
    let [block] = blocks.as_slice() else {
        return None;
    };
    if block.get("type")?.as_str()? != "text" {
        return None;
    }
    block.get("text")?.as_str()
}

fn record_tool_intervention(event: &Value, counts: &mut Interventions) {
    let Some(tool) = event.get("toolName").and_then(Value::as_str) else {
        return;
    };
    match event.get("isError").and_then(Value::as_bool) {
        // Preparation failures have no execution duration. Match the existing
        // harness diagnostics so previous executables can be evaluated too.
        Some(true) if event.get("durationMs").is_none() => {
            if let Some(text) = error_text(event) {
                if text.starts_with(&format!("Validation failed for tool \"{tool}\":")) {
                    counts.schema_rejections += 1;
                } else if text.starts_with(&format!("Tool {tool} not found.")) {
                    counts.unknown_tools += 1;
                }
            }
        }
        Some(false) if tool == "bash" => {
            let result = &event["result"];
            // Explicit background starts lack the promoted result's structured job ID.
            let job = result["structuredContent"]["job_id"].as_str();
            if job.is_some() && job == result["details"]["backgroundJob"]["id"].as_str() {
                counts.foreground_handoffs += 1;
            }
        }
        _ => {}
    }
}

/// Reads the measures from a run's standard output.
pub fn parse(stdout: &[u8]) -> Measures {
    let mut measures = Measures::default();
    let mut failures = ToolFailures::default();
    for line in stdout.split(|byte| *byte == b'\n') {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("tool_execution_start") if !is_nested(&event) => failures.start(&event),
            Some("tool_execution_end") => {
                if is_nested(&event) {
                    measures.nested_calls += 1;
                } else {
                    measures.tool_calls += 1;
                    failures.end(&event, &mut measures.interventions);
                }
                record_tool_intervention(&event, &mut measures.interventions);
                if event.get("isError").and_then(Value::as_bool) == Some(true) {
                    measures.tool_errors += 1;
                }
            }
            Some("message_end") => {
                let message = event.get("message");
                if message
                    .and_then(|message| message.get("role"))
                    .and_then(Value::as_str)
                    == Some("user")
                {
                    failures.streak = None;
                }
                let calls = calls_in(message);
                measures.tool_responses += u64::from(calls > 0);
                measures.batched_responses += u64::from(calls > 1);
            }
            Some("auto_retry_start") => measures.interventions.provider_retries += 1,
            Some("summarization_retry_attempt_start") => {
                measures.interventions.summary_retries += 1
            }
            Some("compaction_start")
                if event.get("reason").and_then(Value::as_str) == Some("overflow") =>
            {
                measures.interventions.overflow_compactions += 1;
            }
            Some("result") => measures.result = Some(result(&event)),
            _ => {}
        }
    }
    measures
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = r#"{"type":"session","version":3,"id":"s"}
{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"toolCall","id":"a","name":"read"},{"type":"toolCall","id":"b","name":"codemode"}]}}
{"type":"tool_execution_end","toolCallId":"a","toolName":"read","isError":true}
{"type":"tool_execution_end","toolCallId":"b/1","toolName":"read","isError":false,"parentToolCallId":"b"}
{"type":"tool_execution_end","toolCallId":"b/2","toolName":"bash","isError":true,"parentToolCallId":"b"}
{"type":"tool_execution_end","toolCallId":"b","toolName":"codemode","isError":false}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"toolCall","id":"c","name":"edit"}]}}
{"type":"tool_execution_end","toolCallId":"c","toolName":"edit","isError":false,"parentToolCallId":null}
not json
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}
{"type":"result","subtype":"success","isError":false,"result":"done","error":null,"numTurns":3,"modelCalls":4,"durationMs":900,"usage":{"input":10,"output":2,"cacheRead":30,"cacheWrite":1,"totalTokens":43},"costUsd":0.25}
"#;

    #[test]
    fn a_run_is_measured() {
        let measures = parse(RUN.as_bytes());
        assert_eq!(
            measures,
            Measures {
                result: Some(RunResult {
                    subtype: "success".into(),
                    answer: "done".into(),
                    error: None,
                    model_calls: 4,
                    turns: 3,
                    duration_ms: 900,
                    input: 10,
                    output: 2,
                    cache_read: 30,
                    cache_write: 1,
                    total_tokens: 43,
                    cost_usd: 0.25,
                }),
                tool_calls: 3,
                nested_calls: 2,
                tool_errors: 2,
                tool_responses: 2,
                batched_responses: 1,
                interventions: Interventions::default(),
            }
        );
    }

    #[test]
    fn a_run_cut_short_has_no_result() {
        let cut = RUN.rsplit_once("{\"type\":\"result\"").expect("result").0;
        let measures = parse(cut.as_bytes());
        assert_eq!(measures.result, None);
        assert_eq!(measures.tool_calls, 3);
    }

    #[test]
    fn a_failed_start_keeps_its_error_and_odd_numbers_read_as_zero() {
        let line = r#"{"type":"result","subtype":"error","result":null,"error":"no model","modelCalls":-1,"usage":{"input":"many"},"costUsd":-3}"#;
        let result = parse(line.as_bytes()).result.expect("result");
        assert_eq!(result.subtype, "error");
        assert_eq!(result.error.as_deref(), Some("no model"));
        assert_eq!(result.answer, "");
        assert_eq!((result.model_calls, result.input), (0, 0));
        assert_eq!(result.cost_usd, 0.0);
    }

    #[test]
    fn interventions_use_runtime_evidence() {
        let stream = br#"
{"type":"tool_execution_end","toolName":"read","isError":true,"result":{"content":[{"type":"text","text":"Validation failed for tool \"read\": missing path"}]}}
{"type":"tool_execution_end","toolName":"find","isError":true,"parentToolCallId":"outer","result":{"content":[{"type":"text","text":"Tool find not found. Available tools: read."}]}}
{"type":"tool_execution_end","toolName":"read","isError":true,"durationMs":1,"result":{"content":[{"type":"text","text":"Validation failed for tool \"read\": imitation"}]}}
{"type":"tool_execution_end","toolName":"bash","isError":false,"result":{"details":{"backgroundJob":{"id":"job1"}},"structuredContent":{"job_id":"job1"}}}
{"type":"tool_execution_end","toolName":"bash","isError":false,"result":{"details":{"backgroundJob":{"id":"job2"}}}}
{"type":"auto_retry_start","attempt":1}
{"type":"auto_retry_end","success":true}
{"type":"summarization_retry_scheduled","attempt":1}
{"type":"summarization_retry_attempt_start","source":"compaction"}
{"type":"summarization_retry_finished"}
{"type":"compaction_start","reason":"threshold"}
{"type":"compaction_start","reason":"overflow"}
"#;
        assert_eq!(
            parse(stream).interventions,
            Interventions {
                schema_rejections: 1,
                unknown_tools: 1,
                foreground_handoffs: 1,
                provider_retries: 1,
                summary_retries: 1,
                overflow_compactions: 1,
                ..Interventions::default()
            }
        );
    }

    fn tool_call(id: usize, tool: &str, args: &Value, error: bool, result: Value) -> String {
        let start = serde_json::json!({
            "type": "tool_execution_start", "toolCallId": id.to_string(), "toolName": tool,
            "args": args,
        });
        let end = serde_json::json!({
            "type": "tool_execution_end", "toolCallId": id.to_string(), "toolName": tool,
            "isError": error, "result": result,
        });
        format!("{start}\n{end}\n")
    }

    #[test]
    fn repeated_failures_count_once_and_can_recover_with_corrected_arguments() {
        use serde_json::json;

        let failure = json!({"content": [{"type": "text", "text": "no such file"}]});
        let args = [
            json!({"path": "private", "limit": 5}),
            json!({"limit": 5, "path": "private"}),
        ];
        let mut stream = String::new();
        for id in 0..5 {
            stream.push_str(&tool_call(id, "read", &args[id % 2], true, failure.clone()));
        }
        stream.push_str(&tool_call(
            5,
            "read",
            &json!({"path": "corrected"}),
            false,
            json!({}),
        ));
        let counts = parse(stream.as_bytes()).interventions;
        assert_eq!(counts.repeated_tool_failure_streaks, 1);
        assert_eq!(counts.recovered_tool_failure_streaks, 1);
        let serialized = serde_json::to_value(counts).expect("counts serialize");
        assert!(
            serialized
                .as_object()
                .expect("object")
                .values()
                .all(Value::is_u64)
        );
    }

    #[test]
    fn advancing_job_output_and_cancelled_calls_do_not_count_as_streaks() {
        use serde_json::json;

        let mut stream = String::new();
        for id in 0..10 {
            stream.push_str(&tool_call(
                id,
                "job_output",
                &json!({"job_id": "j"}),
                id >= 5,
                json!({
                    "content": [{"type": "text", "text": "running"}],
                    "structuredContent": {"next_offset": id + 1},
                }),
            ));
        }
        for id in 10..15 {
            stream.push_str(&tool_call(
                id,
                "read",
                &json!({"path": "x"}),
                true,
                json!({
                    "content": [{"type": "text", "text": "Operation aborted"}],
                }),
            ));
        }
        assert_eq!(
            parse(stream.as_bytes()).interventions,
            Interventions::default()
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(128))]

        #[test]
        fn a_streak_is_counted_once_per_uninterrupted_run(
            spans in proptest::collection::vec(0usize..9, 0..8)
        ) {
            let mut events = String::new();
            for &length in &spans {
                events.push_str("{\"type\":\"message_end\",\"message\":{\"role\":\"user\"}}\n");
                for id in 0..length {
                    events.push_str(&tool_call(id, "read", &serde_json::json!({"path":"f"}), true,
                        serde_json::json!({"content":[{"type":"text","text":"missing"}]})));
                }
            }
            let counts = parse(events.as_bytes()).interventions;
            let qualifying = spans.iter().filter(|&&n| n >= 3).count() as u64;
            proptest::prop_assert_eq!(counts.repeated_tool_failure_streaks, qualifying);
            proptest::prop_assert_eq!(counts.recovered_tool_failure_streaks, 0);
        }

        #[test]
        fn any_bytes_parse_without_a_panic(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..512)) {
            let measures = parse(&bytes);
            proptest::prop_assert!(measures.batched_responses <= measures.tool_responses);
        }

        #[test]
        fn any_json_lines_parse_without_a_panic(
            kinds in proptest::collection::vec(0u8..5, 0..24),
            number in proptest::num::i64::ANY,
        ) {
            let lines: Vec<String> = kinds.iter().map(|kind| match kind {
                0 => format!(r#"{{"type":"tool_execution_end","isError":{},"parentToolCallId":{number}}}"#, number % 2 == 0),
                1 => format!(r#"{{"type":"message_end","message":{{"role":"assistant","content":[{{"type":"toolCall"}},{number}]}}}}"#),
                2 => format!(r#"{{"type":"result","modelCalls":{number},"usage":{number},"costUsd":{number}}}"#),
                3 => format!("[{number}]"),
                _ => r#"{"type":7,"message":"x"}"#.to_owned(),
            }).collect();
            let measures = parse(lines.join("\n").as_bytes());
            let ends = kinds.iter().filter(|kind| **kind == 0).count() as u64;
            proptest::prop_assert_eq!(measures.tool_calls + measures.nested_calls, ends);
            proptest::prop_assert!(measures.tool_errors <= ends);
        }
    }
}
