# Evaluation: 2026-12-01-harness-search-noise

Run on 2026-12-01 on linux/x86_64. Base: `bake 0.4.11` (`/tmp/bake-harness-base-071ca98991-bin`, 73691728 bytes). Candidate: `bake 0.4.11` (`/tmp/bake-harness-base-071ca98991-bin`, 73691728 bytes). 1 tasks, 1 models, and 5 trials of each by each arm: 10 samples, of which 10 printed a result. Each run had `--max-model-calls 10` and `--run-timeout-ms 65000`, and 2 samples ran at once.

Settings of the samples, besides the provider account: base `{"defaultTools":["read","grep"]}`, candidate `{"defaultTools":["read","grep"]}`.

**Both arms are the same executable.** This run measures no change: its intervals are the noise floor of this task set, these models, and this trial count. A later change inside them cannot be told from noise.

## Method

`bake-eval` ran every sample as `bake -p --output-format stream-json` in a copy of the task's workspace, with a home directory of its own that held only the provider account and the arm's settings named above, if any, so no user setting, skill, or context file was read. A new sample passes when Bake reports success, exits 0 within its deadline, and the task check passes. Historical records retain their original pass verdict. A base and a candidate sample of the same task, model, and trial number are a pair; the pair's two samples started next to each other. A change is the ratio of the sums over the pairs in which both samples passed and recorded usage, and its 95% interval is a percentile bootstrap over those pairs (2,000 resamples, fixed seed). A measure that is 0 in most pairs has no interval. Because one large task can decide a ratio of sums, each model's requests and tokens are also given with every task weighing the same: the geometric mean over the tasks of each task's ratio of sums, resampled within each task. The sample records are in `samples.jsonl` and the run's parameters in `run.json`; `bake-eval report` writes this page from them.

## Results

### cliproxyapi/gemini-4-hydrogen-xhigh:high

Passed: base 5/5, candidate 5/5. 5 of 5 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 20 | 21 | +5.0% | +0.0% to +15.0% |
| Total tokens | 36,917 | 37,515 | +1.6% | -0.9% to +5.4% |
| Uncached input tokens | 35,105 | 35,730 | +1.8% | -0.4% to +5.4% |
| Output tokens | 1,812 | 1,785 | -1.5% | -10.3% to +8.0% |
| Tool calls by the model | 20 | 20 | +0.0% | +0.0% to +0.0% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 0 | 0 | n/a | n/a |
| Run time, seconds | 69 | 69 | +0.0% | -17.4% to +21.9% |

With every task weighing the same: model requests +5.0% (+0.0% to +15.0%), total tokens +1.6% (-0.9% to +5.4%).

## Observed runtime behavior

Each cell shows trials with at least one observed event / trials with recorded counters, followed by total events. Counts include failed runs. A partial stream can miss later events. Older records have no counters.

### cliproxyapi/gemini-4-hydrogen-xhigh:high

| Event | Base | Candidate |
|---|---:|---:|
| Schema rejections | 0/5 (0) | 0/5 (0) |
| Unknown tools | 0/5 (0) | 0/5 (0) |
| Foreground commands handed to jobs | 0/5 (0) | 0/5 (0) |
| Provider retries scheduled | 0/5 (0) | 0/5 (0) |
| Summary retries started | 0/5 (0) | 0/5 (0) |
| Overflow compactions started | 0/5 (0) | 0/5 (0) |
| Repeated tool failure streaks | 0/5 (0) | 0/5 (0) |
| Streaks followed by a successful call | 0/5 (0) | 0/5 (0) |

## Tasks

| Task | Model | Passed, base | Passed, candidate | Passing pairs | Mean tokens, base | Mean tokens, candidate |
|---|---|---:|---:|---:|---:|---:|
| trace-question | cliproxyapi/gemini-4-hydrogen-xhigh:high | 5/5 | 5/5 | 5/5 | 7,383 | 7,503 |

## Samples that did not pass

None.

## Prompts

- `trace-question`: In this codebase, which function applies the bulk (volume) discount to an order line, which file is it in, and how many units of one item must a line hold to get it? Answer in one or two sentences. Do not change any file.
