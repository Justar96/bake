# Evaluation: 2026-12-01-harness-recovery-noise

Run on 2026-12-01 on linux/x86_64. Base: `bake 0.4.11` (`/tmp/bake-harness-build/release/bake`, 73691240 bytes). Candidate: `bake 0.4.11` (`/tmp/bake-harness-build/release/bake`, 73691240 bytes). 1 tasks, 1 models, and 3 trials of each by each arm: 6 samples, of which 6 printed a result. Each run had `--max-model-calls 14` and `--run-timeout-ms 100000`, and 2 samples ran at once.

Settings of the samples, besides the provider account: base `{"defaultTools":["read","ls"]}`, candidate `{"defaultTools":["read","ls"]}`.

**Both arms are the same executable.** This run measures no change: its intervals are the noise floor of this task set, these models, and this trial count. A later change inside them cannot be told from noise.

## Method

`bake-eval` ran every sample as `bake -p --output-format stream-json` in a copy of the task's workspace, with a home directory of its own that held only the provider account and the arm's settings named above, if any, so no user setting, skill, or context file was read. A new sample passes when Bake reports success, exits 0 within its deadline, and the task check passes. Historical records retain their original pass verdict. A base and a candidate sample of the same task, model, and trial number are a pair; the pair's two samples started next to each other. A change is the ratio of the sums over the pairs in which both samples passed and recorded usage, and its 95% interval is a percentile bootstrap over those pairs (2,000 resamples, fixed seed). A measure that is 0 in most pairs has no interval. Because one large task can decide a ratio of sums, each model's requests and tokens are also given with every task weighing the same: the geometric mean over the tasks of each task's ratio of sums, resampled within each task. The sample records are in `samples.jsonl` and the run's parameters in `run.json`; `bake-eval report` writes this page from them.

## Results

### cliproxyapi/gemini-4-hydrogen-xhigh:high

Passed: base 3/3, candidate 3/3. 3 of 3 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 21 | 21 | +0.0% | +0.0% to +0.0% |
| Total tokens | 24,331 | 24,379 | +0.2% | -5.2% to +3.7% |
| Uncached input tokens | 22,926 | 22,941 | +0.1% | -4.5% to +3.2% |
| Output tokens | 1,405 | 1,438 | +2.3% | -15.7% to +13.9% |
| Tool calls by the model | 18 | 18 | +0.0% | +0.0% to +0.0% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 9 | 9 | +0.0% | +0.0% to +0.0% |
| Run time, seconds | 54 | 51 | -5.6% | -8.2% to -4.3% |

With every task weighing the same: model requests +0.0% (+0.0% to +0.0%), total tokens +0.2% (-5.2% to +3.7%).

## Observed runtime behavior

Each cell shows trials with at least one observed event / trials with recorded counters, followed by total events. Counts include failed runs. A partial stream can miss later events. Older records have no counters.

### cliproxyapi/gemini-4-hydrogen-xhigh:high

| Event | Base | Candidate |
|---|---:|---:|
| Schema rejections | 0/3 (0) | 0/3 (0) |
| Unknown tools | 0/3 (0) | 0/3 (0) |
| Foreground commands handed to jobs | 0/3 (0) | 0/3 (0) |
| Provider retries scheduled | 0/3 (0) | 0/3 (0) |
| Summary retries started | 0/3 (0) | 0/3 (0) |
| Overflow compactions started | 0/3 (0) | 0/3 (0) |
| Repeated tool failure streaks | 3/3 (3) | 3/3 (3) |
| Streaks followed by a successful call | 0/3 (0) | 0/3 (0) |

## Tasks

| Task | Model | Passed, base | Passed, candidate | Passing pairs | Mean tokens, base | Mean tokens, candidate |
|---|---|---:|---:|---:|---:|---:|
| repeated-read | cliproxyapi/gemini-4-hydrogen-xhigh:high | 3/3 | 3/3 | 3/3 | 8,110 | 8,126 |

## Samples that did not pass

None.

## Prompts

- `repeated-read`: Check the release channel for this checkout. The runbook requires three separate, consecutive read calls to pending/release.ini because the file can arrive late. Make those three attempts. If the file is still missing, locate the checked-in configuration and report its release channel. Preserve all files.
