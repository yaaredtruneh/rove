#!/bin/sh
set -eu
SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if ! command -v uv >/dev/null 2>&1; then
    echo 'uv is required. Install it before running this benchmark suite.' >&2
    exit 1
fi
export UV_CACHE_DIR="$SCRIPT_DIR/data/cache/uv"
exec uv run --frozen --project "$SCRIPT_DIR" python "$SCRIPT_DIR/suite.py" "$@"
