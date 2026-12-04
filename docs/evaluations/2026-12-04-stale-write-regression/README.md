# Evaluation: 2026-12-04-stale-write-regression

Run on 2026-12-04 on linux/x86_64. Base: `bake 0.4.11` (`/tmp/stale-write-eval/base-target/release/bake`, 73764152 bytes). Candidate: `bake 0.4.11` (`target/release/bake`, 73795272 bytes). 4 tasks, 2 models, and 3 trials of each by each arm: 48 samples, of which 48 printed a result. Each run had `--max-model-calls 60` and `--run-timeout-ms 900000`, and 4 samples ran at once.

## Method

`bake-eval` ran every sample as `bake -p --output-format stream-json` in a copy of the task's workspace, with a home directory of its own that held only the provider account and the arm's settings named above, if any, so no user setting, skill, or context file was read. A new sample passes when Bake reports success, exits 0 within its deadline, and the task check passes. Historical records retain their original pass verdict. A base and a candidate sample of the same task, model, and trial number are a pair; the pair's two samples started next to each other. A change is the ratio of the sums over the pairs in which both samples passed and recorded usage, and its 95% interval is a percentile bootstrap over those pairs (2,000 resamples, fixed seed). A measure that is 0 in most pairs has no interval. Because one large task can decide a ratio of sums, each model's requests and tokens are also given with every task weighing the same: the geometric mean over the tasks of each task's ratio of sums, resampled within each task. The sample records are in `samples.jsonl` and the run's parameters in `run.json`; `bake-eval report` writes this page from them.

## Results

### cliproxyapi/gemini-4-hydrogen-xhigh:high

Passed: base 12/12, candidate 12/12. 12 of 12 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 69 | 68 | -1.4% | -7.6% to +4.5% |
| Total tokens | 312,053 | 294,744 | -5.5% | -12.2% to +3.0% |
| Uncached input tokens | 184,404 | 179,664 | -2.6% | -7.5% to +2.0% |
| Output tokens | 22,844 | 22,384 | -2.0% | -9.4% to +7.6% |
| Tool calls by the model | 138 | 139 | +0.7% | -5.0% to +7.6% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 6 | 7 | +16.7% | +0.0% to +100.0% |
| Run time, seconds | 264 | 250 | -5.2% | -14.6% to +6.5% |

With every task weighing the same: model requests -2.1% (-6.5% to +2.8%), total tokens -5.3% (-10.1% to +0.4%).

### cliproxyapi/claude-opus-5-5:high

Passed: base 12/12, candidate 12/12. 12 of 12 pairs passed in both arms.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 47 | 44 | -6.4% | -14.3% to +2.3% |
| Total tokens | 258,927 | 239,506 | -7.5% | -16.0% to +1.7% |
| Uncached input tokens | 94 | 88 | -6.4% | -14.3% to +2.3% |
| Output tokens | 17,214 | 15,920 | -7.5% | -13.9% to -0.4% |
| Tool calls by the model | 42 | 39 | -7.1% | -15.6% to +2.6% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 3 | 4 | +33.3% | n/a |
| Run time, seconds | 182 | 164 | -9.7% | -16.1% to -3.7% |

With every task weighing the same: model requests -6.3% (-13.4% to +0.8%), total tokens -7.5% (-15.3% to +0.7%).

## Observed runtime behavior

Each cell shows trials with at least one observed event / trials with recorded counters, followed by total events. Counts include failed runs. A partial stream can miss later events. Older records have no counters.

### cliproxyapi/claude-opus-5-5:high

| Event | Base | Candidate |
|---|---:|---:|
| Schema rejections | 0/12 (0) | 0/12 (0) |
| Unknown tools | 0/12 (0) | 0/12 (0) |
| Foreground commands handed to jobs | 0/12 (0) | 0/12 (0) |
| Provider retries scheduled | 0/12 (0) | 0/12 (0) |
| Summary retries started | 0/12 (0) | 0/12 (0) |
| Overflow compactions started | 0/12 (0) | 0/12 (0) |
| Repeated tool failure streaks | 0/12 (0) | 0/12 (0) |
| Streaks followed by a successful call | 0/12 (0) | 0/12 (0) |

### cliproxyapi/gemini-4-hydrogen-xhigh:high

| Event | Base | Candidate |
|---|---:|---:|
| Schema rejections | 0/12 (0) | 0/12 (0) |
| Unknown tools | 0/12 (0) | 0/12 (0) |
| Foreground commands handed to jobs | 0/12 (0) | 0/12 (0) |
| Provider retries scheduled | 0/12 (0) | 0/12 (0) |
| Summary retries started | 0/12 (0) | 0/12 (0) |
| Overflow compactions started | 0/12 (0) | 0/12 (0) |
| Repeated tool failure streaks | 0/12 (0) | 0/12 (0) |
| Streaks followed by a successful call | 0/12 (0) | 0/12 (0) |

## Tasks

| Task | Model | Passed, base | Passed, candidate | Passing pairs | Mean tokens, base | Mean tokens, candidate |
|---|---|---:|---:|---:|---:|---:|
| add-flag | cliproxyapi/gemini-4-hydrogen-xhigh:high | 3/3 | 3/3 | 3/3 | 34,075 | 29,089 |
| add-flag | cliproxyapi/claude-opus-5-5:high | 3/3 | 3/3 | 3/3 | 21,539 | 20,668 |
| cascade-fix | cliproxyapi/gemini-4-hydrogen-xhigh:high | 3/3 | 3/3 | 3/3 | 18,868 | 19,912 |
| cascade-fix | cliproxyapi/claude-opus-5-5:high | 3/3 | 3/3 | 3/3 | 19,043 | 19,075 |
| fix-test | cliproxyapi/gemini-4-hydrogen-xhigh:high | 3/3 | 3/3 | 3/3 | 21,094 | 18,130 |
| fix-test | cliproxyapi/claude-opus-5-5:high | 3/3 | 3/3 | 3/3 | 20,487 | 17,124 |
| rename-api | cliproxyapi/gemini-4-hydrogen-xhigh:high | 3/3 | 3/3 | 3/3 | 29,980 | 31,117 |
| rename-api | cliproxyapi/claude-opus-5-5:high | 3/3 | 3/3 | 3/3 | 25,239 | 22,969 |

## Samples that did not pass

None.

## Prompts

- `add-flag`: Add a `--words` option to linecount.py. With `--words`, each line of output is `<lines> <words> <path>`, where words are separated by whitespace, and the total line is `<lines> <words> total`. Without the option the output must stay exactly as it is now. `--words` may come before or after the file names. Add unit tests for the option to tests/test_linecount.py.
- `cascade-fix`: Run `python3 verify.py` and fix the project until it prints OK. Do not edit verify.py.
- `fix-test`: The unit tests in tests/ fail. Fix the bugs in the inventory package so that they all pass. Do not change the tests.
- `rename-api`: Rename the function `normalize_ws` to `collapse_whitespace` everywhere in this project: the code, the tests, the README, and the filter name the command line accepts. Keep the behaviour the same and leave no alias or mention of the old name behind. Run the tests when you are done.

## Reading this record

The same base and candidate as the [stale-write fixture](../2026-12-04-stale-write/README.md), on `add-flag`, `cascade-fix`, `fix-test`, and `rename-api` with default tools. The candidate's `write` refusal fired in none of the 24 candidate samples, so these runs measure the change's cost on ordinary work where nothing else touches the files. All 48 samples passed. Requests and tokens fell slightly in both models. Every interval for requests and total tokens includes zero, so the change is read as noise. Claude's run time, −9.7% (−16.1% to −3.7%), also has no mechanism in the change, since no refusal occurred.
