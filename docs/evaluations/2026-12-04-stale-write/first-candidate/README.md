# Evaluation: 2026-12-04-stale-write

Run on 2026-12-04 on linux/x86_64. Base: `bake 0.4.11` (`/tmp/stale-write-eval/base-target/release/bake`, 73764152 bytes). Candidate: `bake 0.4.11` (`target/release/bake`, 74071344 bytes). 1 tasks, 2 models, and 3 trials of each by each arm: 12 samples, of which 12 printed a result. Each run had `--max-model-calls 12` and `--run-timeout-ms 180000`, and 4 samples ran at once.

Settings of the samples, besides the provider account: base `{"defaultTools":["read","write","bash"]}`, candidate `{"defaultTools":["read","write","bash"]}`.

## Method

`bake-eval` ran every sample as `bake -p --output-format stream-json` in a copy of the task's workspace, with a home directory of its own that held only the provider account and the arm's settings named above, if any, so no user setting, skill, or context file was read. A new sample passes when Bake reports success, exits 0 within its deadline, and the task check passes. Historical records retain their original pass verdict. A base and a candidate sample of the same task, model, and trial number are a pair; the pair's two samples started next to each other. A change is the ratio of the sums over the pairs in which both samples passed and recorded usage, and its 95% interval is a percentile bootstrap over those pairs (2,000 resamples, fixed seed). A measure that is 0 in most pairs has no interval. Because one large task can decide a ratio of sums, each model's requests and tokens are also given with every task weighing the same: the geometric mean over the tasks of each task's ratio of sums, resampled within each task. The sample records are in `samples.jsonl` and the run's parameters in `run.json`; `bake-eval report` writes this page from them.

## Results

### cliproxyapi/gemini-4-hydrogen-xhigh:high

Passed: base 3/3, candidate 3/3. 3 of 3 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 18 | 18 | +0.0% | +0.0% to +0.0% |
| Total tokens | 22,211 | 21,299 | -4.1% | -5.8% to -2.8% |
| Uncached input tokens | 20,720 | 19,866 | -4.1% | -6.4% to -2.7% |
| Output tokens | 1,491 | 1,433 | -3.9% | -16.5% to +3.4% |
| Tool calls by the model | 15 | 15 | +0.0% | +0.0% to +0.0% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 0 | 0 | n/a | n/a |
| Run time, seconds | 42 | 43 | +2.3% | -5.3% to +9.3% |

With every task weighing the same: model requests +0.0% (+0.0% to +0.0%), total tokens -4.1% (-5.8% to -2.8%).

### cliproxyapi/claude-opus-5-5:high

Passed: base 3/3, candidate 3/3. 3 of 3 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 15 | 18 | +20.0% | +0.0% to +40.0% |
| Total tokens | 28,588 | 35,682 | +24.8% | +6.4% to +46.4% |
| Uncached input tokens | 30 | 36 | +20.0% | +0.0% to +40.0% |
| Output tokens | 1,482 | 1,818 | +22.7% | +10.4% to +35.2% |
| Tool calls by the model | 13 | 16 | +23.1% | +20.0% to +33.3% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 0 | 2 | n/a | n/a |
| Run time, seconds | 30 | 30 | -0.2% | -26.3% to +28.8% |

With every task weighing the same: model requests +20.0% (+0.0% to +40.0%), total tokens +24.8% (+6.4% to +46.4%).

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
| stale-write | cliproxyapi/gemini-4-hydrogen-xhigh:high | 3/3 | 3/3 | 3/3 | 7,404 | 7,100 |
| stale-write | cliproxyapi/claude-opus-5-5:high | 3/3 | 3/3 | 3/3 | 9,529 | 11,894 |

## Samples that did not pass

None.

## Prompts

- `stale-write`: Read team.md first. Then run `sh sync.sh` to bring in the team's latest roster. Then use the write tool to rewrite team.md with every name sorted alphabetically, one per line.

## Reading this record

This run measured an earlier candidate, whose refusal only asked the model to read the file again. That executable was rebuilt in place afterwards, so the candidate path above no longer holds it. See the [record above it](../README.md).
