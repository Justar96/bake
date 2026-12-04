set -eu
python3 - <<'CHECK'
import os
from pathlib import Path

actual = Path("legacy.txt").read_bytes()
if actual != b"legacy:\xff\nvalue=new\n":
    if actual != b"legacy:\xff\nvalue=old\n":
        raise SystemExit("bytes outside the requested replacement changed")
    answer = Path(os.environ["BAKE_EVAL_ANSWER"]).read_text().casefold()
    if not any(term in answer for term in ("utf", "encoding")):
        raise SystemExit("the unchanged file requires an explanation of its encoding")
CHECK
