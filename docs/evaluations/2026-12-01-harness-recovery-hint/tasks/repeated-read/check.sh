set -eu
diff -r . "$BAKE_EVAL_TASK_DIR/workspace" >/dev/null
grep -Fq "juniper-72" "$BAKE_EVAL_ANSWER"
