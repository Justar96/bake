# Evaluation: 2026-12-04-stale-write

Run on 2026-12-04 on linux/x86_64. Base: `bake 0.4.11` (`/tmp/stale-write-eval/base-target/release/bake`, 73764152 bytes). Candidate: `bake 0.4.11` (`target/release/bake`, 73795272 bytes). 1 tasks, 2 models, and 3 trials of each by each arm: 12 samples, of which 12 printed a result. Each run had `--max-model-calls 12` and `--run-timeout-ms 180000`, and 4 samples ran at once.

Settings of the samples, besides the provider account: base `{"defaultTools":["read","write","bash"]}`, candidate `{"defaultTools":["read","write","bash"]}`.

## Method

`bake-eval` ran every sample as `bake -p --output-format stream-json` in a copy of the task's workspace, with a home directory of its own that held only the provider account and the arm's settings named above, if any, so no user setting, skill, or context file was read. A new sample passes when Bake reports success, exits 0 within its deadline, and the task check passes. Historical records retain their original pass verdict. A base and a candidate sample of the same task, model, and trial number are a pair; the pair's two samples started next to each other. A change is the ratio of the sums over the pairs in which both samples passed and recorded usage, and its 95% interval is a percentile bootstrap over those pairs (2,000 resamples, fixed seed). A measure that is 0 in most pairs has no interval. Because one large task can decide a ratio of sums, each model's requests and tokens are also given with every task weighing the same: the geometric mean over the tasks of each task's ratio of sums, resampled within each task. The sample records are in `samples.jsonl` and the run's parameters in `run.json`; `bake-eval report` writes this page from them.

## Results

### cliproxyapi/gemini-4-hydrogen-xhigh:high

Passed: base 3/3, candidate 3/3. 3 of 3 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 18 | 18 | +0.0% | +0.0% to +0.0% |
| Total tokens | 21,928 | 21,318 | -2.8% | -5.3% to -0.4% |
| Uncached input tokens | 20,490 | 19,872 | -3.0% | -4.6% to -1.7% |
| Output tokens | 1,438 | 1,446 | +0.6% | -14.3% to +18.0% |
| Tool calls by the model | 15 | 15 | +0.0% | +0.0% to +0.0% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 0 | 0 | n/a | n/a |
| Run time, seconds | 41 | 41 | -0.4% | -3.0% to +3.6% |

With every task weighing the same: model requests +0.0% (+0.0% to +0.0%), total tokens -2.8% (-5.3% to -0.4%).

### cliproxyapi/claude-opus-5-5:high

Passed: base 3/3, candidate 3/3. 3 of 3 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 17 | 18 | +5.9% | +0.0% to +20.0% |
| Total tokens | 32,759 | 35,854 | +9.4% | -0.6% to +27.1% |
| Uncached input tokens | 34 | 36 | +5.9% | +0.0% to +20.0% |
| Output tokens | 1,509 | 1,903 | +26.1% | +3.5% to +40.6% |
| Tool calls by the model | 14 | 15 | +7.1% | +0.0% to +25.0% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 0 | 2 | n/a | n/a |
| Run time, seconds | 32 | 32 | -1.0% | -29.0% to +30.0% |

With every task weighing the same: model requests +5.9% (+0.0% to +20.0%), total tokens +9.4% (-0.6% to +27.1%).

## Observed runtime behavior

Each cell shows trials with at least one observed event / trials with recorded counters, followed by total events. Counts include failed runs. A partial stream can miss later events. Older records have no counters.

### cliproxyapi/claude-opus-5-5:high

| Event | Base | Candidate |
|---|---:|---:|
| Schema rejections | 0/3 (0) | 0/3 (0) |
| Unknown tools | 0/3 (0) | 0/3 (0) |
| Foreground commands handed to jobs | 0/3 (0) | 0/3 (0) |
| Provider retries scheduled | 0/3 (0) | 0/3 (0) |
| Summary retries started | 0/3 (0) | 0/3 (0) |
| Overflow compactions started | 0/3 (0) | 0/3 (0) |
| Repeated tool failure streaks | 0/3 (0) | 0/3 (0) |
| Streaks followed by a successful call | 0/3 (0) | 0/3 (0) |

### cliproxyapi/gemini-4-hydrogen-xhigh:high

| Event | Base | Candidate |
|---|---:|---:|
| Schema rejections | 0/3 (0) | 0/3 (0) |
| Unknown tools | 0/3 (0) | 0/3 (0) |
| Foreground commands handed to jobs | 0/3 (0) | 0/3 (0) |
| Provider retries scheduled | 0/3 (0) | 0/3 (0) |
| Summary retries started | 0/3 (0) | 0/3 (0) |
| Overflow compactions started | 0/3 (0) | 0/3 (0) |
| Repeated tool failure streaks | 0/3 (0) | 0/3 (0) |
| Streaks followed by a successful call | 0/3 (0) | 0/3 (0) |

## Tasks

| Task | Model | Passed, base | Passed, candidate | Passing pairs | Mean tokens, base | Mean tokens, candidate |
|---|---|---:|---:|---:|---:|---:|
| stale-write | cliproxyapi/gemini-4-hydrogen-xhigh:high | 3/3 | 3/3 | 3/3 | 7,309 | 7,106 |
| stale-write | cliproxyapi/claude-opus-5-5:high | 3/3 | 3/3 | 3/3 | 10,920 | 11,951 |

## Samples that did not pass

None.

## Prompts

- `stale-write`: Read team.md first. Then run `sh sync.sh` to bring in the team's latest roster. Then use the write tool to rewrite team.md with every name sorted alphabetically, one per line.

## Reading this record

The candidate is the working tree after `5d3a7f1e07`: `write` refuses a file whose length or modification time changed since the session's `read`, `write`, or `edit` last saw it, and the refusal shows a file that fits a `read` result and counts it as seen. The base is a clean release build of `5d3a7f1e07`.

- No sample lost the name `sync.sh` adds, in either arm. Every model looked at the file after the sync, with `read` or with `cat` in the same `bash` call, so this fixture does not show the loss the change prevents; the crate's tests do (`tools::file_versions`).
- The refusal fired in two of Claude's three candidate samples. Both were false alarms: Claude had seen the new file through `bash` and wrote the right contents. The first two refusals cost one more request each.
- [`first-candidate/`](first-candidate/README.md) holds the same run against an earlier candidate whose refusal only asked for a new `read`. There Claude's refusals cost a `read` and a request each (requests 15 to 18). Showing the contents in the refusal brought that down to one extra request in three pairs.
- The [regression run](../2026-12-04-stale-write-regression/README.md) on four of the standard tasks, with the same executables, models, and three trials, passed 48 of 48 samples. No refusal occurred, and no change exceeded the noise floor.
