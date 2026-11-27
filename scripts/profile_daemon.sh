#!/usr/bin/env bash
# Cold start, memory, and per-stage timings for one index.
#   scripts/profile_daemon.sh DATA_DIR [QUERY...]
set -euo pipefail
cd "$(dirname "$0")/.."
BIN="${ROVE_BIN:-target/release/rove}"
DATA="$1"
shift
QUERIES=("$@")
[[ ${#QUERIES[@]} -gt 0 ]] || QUERIES=("covid vaccine side effects" "masks transmission" "remdesivir trial" "cv" "princeton")

"$BIN" --data-dir "$DATA" stop >/dev/null 2>&1 || true
LOG="$(mktemp)"
START=$(python3 -c 'import time; print(time.time())')
"$BIN" --data-dir "$DATA" --threads 2 daemon 2>"$LOG" &
PID=$!
trap 'kill $PID 2>/dev/null || true; rm -f "$LOG"' EXIT
until grep -q "Rove ready" "$LOG"; do
  kill -0 $PID 2>/dev/null || { cat "$LOG"; exit 1; }
  sleep 0.05
done
python3 -c "import time; print(f'cold start (process): {(time.time() - $START) * 1000:.0f} ms')"
echo "RSS after load: $(($(ps -o rss= -p $PID) / 1024)) MB"
for q in "${QUERIES[@]}"; do
  for _ in 1 2 3; do "$BIN" --data-dir "$DATA" --json "$q" >/dev/null; done
  "$BIN" --data-dir "$DATA" --json "$q" | python3 -c "
import json, sys
t = json.load(sys.stdin)['timings']
print(f'{sys.argv[1]!r:32} total {t[\"engine_total_ms\"]:6.1f}  name {t[\"name_ms\"]:5.1f}  text {t[\"text_ms\"]:5.1f}  embed {t[\"embedding_ms\"]:5.1f}  vector {t[\"vector_ms\"]:5.1f}  merge {t[\"merge_ms\"]:5.1f} ms')
" "$q"
done
echo "RSS after queries: $(($(ps -o rss= -p $PID) / 1024)) MB"
