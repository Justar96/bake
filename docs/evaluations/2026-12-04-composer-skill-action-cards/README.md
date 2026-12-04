# Evaluation: Composer skill mentions and compact action cards

Run on 2026-12-03 on linux/x86_64. Base: `bake 0.4.11` (`/home/jtar-wsl/bake-skill-eval-SCOhFN/base-bake`, 73692168 bytes). Candidate: `bake 0.4.11` (`/home/jtar-wsl/bake-skill-eval-SCOhFN/candidate-target/release/bake`, 73723704 bytes). 1 tasks, 1 models, and 5 trials of each by each arm: 10 samples, of which 10 printed a result. Each run had `--max-model-calls 60` and `--run-timeout-ms 900000`, and 2 samples ran at once.

## Method

The base was a clean `071ca98991` checkout. The candidate applied the composer skill mention and compact action card changes to that commit. Both were built with `cargo build --release --locked -p bake-cli`, with separate targets. SHA-256 was `0928c3f4fe293c496dc2bbecd5828828a721c0b43599a1c5b06341b973bf2d1d` for the base and `b639f8b91acd75a755cb09b5f79590179537f606e604829ea40b5061588f0977` for the candidate.

The `skill-crowd` task checks whether Bake can find and follow a skill among 43 choices in print mode. The composer and action cards were checked separately in tmux.

`bake-eval` ran every sample as `bake -p --output-format stream-json` in a copy of the task's workspace, with a home directory of its own that held only the provider account and the arm's settings named above, if any, so no user setting, skill, or context file was read. A sample passes when the run ends in `success` and the task's check script exits 0. A base and a candidate sample of the same task, model, and trial number are a pair; the pair's two samples started next to each other. A change is the ratio of the sums over the pairs in which both samples printed a result, and its 95% interval is a percentile bootstrap over those pairs (2,000 resamples, fixed seed). A measure that is 0 in most pairs has no interval. Because one large task can decide a ratio of sums, each model's requests and tokens are also given with every task weighing the same: the geometric mean over the tasks of each task's ratio of sums, resampled within each task. The sample records are in `samples.jsonl` and the run's parameters in `run.json`; `bake-eval report` writes this page from them.

## Results

### cliproxyapi/gemini-4-hydrogen-xhigh:high

Passed: base 5/5, candidate 5/5. 5 of 5 pairs measured.

| Measure | Base | Candidate | Change | 95% interval |
|---|---:|---:|---:|---|
| Model requests | 36 | 35 | -2.8% | -7.9% to +0.0% |
| Total tokens | 409,831 | 395,415 | -3.5% | -9.6% to +0.6% |
| Uncached input tokens | 131,714 | 129,827 | -1.4% | -4.7% to +0.7% |
| Output tokens | 14,490 | 13,614 | -6.0% | -12.6% to +1.3% |
| Tool calls by the model | 109 | 111 | +1.8% | -4.3% to +9.5% |
| Tool calls inside codemode | 0 | 0 | n/a | n/a |
| Failed tool calls | 0 | 0 | n/a | n/a |
| Run time, seconds | 146 | 134 | -7.8% | -22.4% to +9.6% |

With every task weighing the same: model requests -2.8% (-7.9% to +0.0%), total tokens -3.5% (-9.6% to +0.6%).

Both intervals include zero. Re-running the report on the first five Gemini `skill-crowd` pairs from the earlier identical-build experiment gave −10.0% requests (−16.7% to −3.3%) and −11.2% total tokens (−19.4% to −3.0%). The smaller shifts in this run are consistent with variation between repeated runs. The reference used an older Bake build. [Skill-task noise floor](../2026-11-15-noise-floor-skill-tasks/README.md)

## Tasks

| Task | Model | Passed, base | Passed, candidate | Mean tokens, base | Mean tokens, candidate |
|---|---|---:|---:|---:|---:|
| skill-crowd | cliproxyapi/gemini-4-hydrogen-xhigh:high | 5/5 | 5/5 | 81,966 | 79,083 |

## Samples that did not pass

None.

## Prompts

- `skill-crowd`: Product wants to show when each user last signed in, so we need a nullable `last_login_at` timestamp column on the `users` table. Can you write the migration for it?
