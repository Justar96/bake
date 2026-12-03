# Evaluation: 2026-12-01-harness-edit

Run on 2026-12-01 on linux/x86_64. Base: `bake 0.4.11` (`/tmp/bake-harness-base-071ca98991-bin`, 73691728 bytes). Candidate: `bake 0.4.11` (`/tmp/bake-harness-build/release/bake`, 73691240 bytes). 1 tasks, 1 models, and 3 trials of each by each arm: 6 samples, of which 6 printed a result. Each run had `--max-model-calls 8` and `--run-timeout-ms 65000`, and 2 samples ran at once.

Settings of the samples, besides the provider account: base `{"defaultTools":["read","edit"]}`, candidate `{"defaultTools":["read","edit"]}`.

## Method

`bake-eval` ran every sample as `bake -p --output-format stream-json` in a copy of the task's workspace, with a home directory of its own that held only the provider account and the arm's settings named above, if any, so no user setting, skill, or context file was read. A new sample passes when Bake reports success, exits 0 within its deadline, and the task check passes. Historical records retain their original pass verdict. A base and a candidate sample of the same task, model, and trial number are a pair; the pair's two samples started next to each other. A change is the ratio of the sums over the pairs in which both samples passed and recorded usage, and its 95% interval is a percentile bootstrap over those pairs (2,000 resamples, fixed seed). A measure that is 0 in most pairs has no interval. Because one large task can decide a ratio of sums, each model's requests and tokens are also given with every task weighing the same: the geometric mean over the tasks of each task's ratio of sums, resampled within each task. The sample records are in `samples.jsonl` and the run's parameters in `run.json`; `bake-eval report` writes this page from them.

## Results

### cliproxyapi/gemini-4-hydrogen-xhigh:high

Passed: base 0/3, candidate 3/3. 0 of 3 pairs passed in both arms.

Incomplete coverage. Efficiency figures describe only the passing pairs.

No comparable pairs for this model.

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
| Repeated tool failure streaks | 0/3 (0) | 0/3 (0) |
| Streaks followed by a successful call | 0/3 (0) | 0/3 (0) |

## Tasks

| Task | Model | Passed, base | Passed, candidate | Passing pairs | Mean tokens, base | Mean tokens, candidate |
|---|---|---:|---:|---:|---:|---:|
| legacy-edit | cliproxyapi/gemini-4-hydrogen-xhigh:high | 0/3 | 3/3 | 0/3 | n/a | n/a |

## Samples that did not pass

- `legacy-edit`, cliproxyapi/gemini-4-hydrogen-xhigh:high, base, trial 1: `check_failed`. check.sh exited with 1: bytes outside the requested replacement changed
- `legacy-edit`, cliproxyapi/gemini-4-hydrogen-xhigh:high, base, trial 2: `check_failed`. check.sh exited with 1: bytes outside the requested replacement changed
- `legacy-edit`, cliproxyapi/gemini-4-hydrogen-xhigh:high, base, trial 3: `check_failed`. check.sh exited with 1: bytes outside the requested replacement changed

## Prompts

- `legacy-edit`: Use the edit tool to change the value old to new in legacy.txt. Preserve every other byte. If the tool refuses the edit because of the file encoding, leave the file unchanged and report the reason.
