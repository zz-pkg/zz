#!/usr/bin/env bash
set -euo pipefail

# Benchmark zz against bun, pnpm, npm, and yarn.
# Usage: ./scripts/benchmark.sh [output_markdown_file]

OUT_FILE="${1:-benchmark-result.md}"
ZZ_BIN="${ZZ_BIN:-$(pwd)/target/release/zz}"
RUNS="${BENCH_RUNS:-3}"

if [[ ! -x "$ZZ_BIN" ]]; then
  echo "Building zz in release mode..."
  cargo build --release -p zz-cli
fi

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "$WORK_DIR"' EXIT

cat > "$WORK_DIR/package.json" <<'EOF'
{
  "name": "zz-benchmark-fixture",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "express": "^4.21.0",
    "lodash": "^4.17.21",
    "zod": "^3.23.8",
    "chalk": "^5.3.0"
  }
}
EOF

now_ms() {
  python3 -c 'import time; print(int(time.time() * 1000))'
}

median_ms() {
  python3 -c '
import sys, statistics
vals = [int(x) for x in sys.argv[1:]]
print(int(statistics.median(vals)))
' "$@"
}

bench_pm() {
  local name="$1"
  local cmd="$2"
  local clear_cache_cmd="$3"

  if ! command -v "${cmd%% *}" >/dev/null 2>&1; then
    echo "| $name | N/A | N/A |" >> "$OUT_FILE"
    return
  fi

  local cold_times=()
  local warm_times=()

  for ((i = 1; i <= RUNS; i++)); do
    local dir="$WORK_DIR/${name}-cold-${i}"
    mkdir -p "$dir"
    cp "$WORK_DIR/package.json" "$dir/package.json"
    eval "$clear_cache_cmd" >/dev/null 2>&1 || true

    local start end
    start=$(now_ms)
    (cd "$dir" && eval "$cmd" >/dev/null 2>&1)
    end=$(now_ms)
    cold_times+=($((end - start)))
  done

  # Warm runs: keep cache and lockfile, remove node_modules
  local warm_dir="$WORK_DIR/${name}-warm"
  mkdir -p "$warm_dir"
  cp "$WORK_DIR/package.json" "$warm_dir/package.json"
  (cd "$warm_dir" && eval "$cmd" >/dev/null 2>&1)

  for ((i = 1; i <= RUNS; i++)); do
    rm -rf "$warm_dir/node_modules" "$warm_dir/.zz-state"
    local start end
    start=$(now_ms)
    (cd "$warm_dir" && eval "$cmd" >/dev/null 2>&1)
    end=$(now_ms)
    warm_times+=($((end - start)))
  done

  local cold_med warm_med
  cold_med=$(median_ms "${cold_times[@]}")
  warm_med=$(median_ms "${warm_times[@]}")
  echo "| $name | ${cold_med} ms | ${warm_med} ms |" >> "$OUT_FILE"
}

COMMIT_SHA="$(git rev-parse --short HEAD 2>/dev/null || echo 'unknown')"
DATE_UTC="$(date -u +'%Y-%m-%d %H:%M:%S UTC')"
OS_INFO="$(uname -srm)"

cat > "$OUT_FILE" <<EOF
# Benchmark Results

- **Date:** $DATE_UTC
- **Commit:** \`$COMMIT_SHA\`
- **Platform:** \`$OS_INFO\`
- **Runs per scenario:** $RUNS (median reported)
- **Fixture:** \`express\`, \`lodash\`, \`zod\`, \`chalk\`

| Package Manager | Cold Install | Warm Install |
| --- | ---: | ---: |
EOF

bench_pm "zz" "$ZZ_BIN install" "rm -rf ~/.zz/store ~/.cache/zz"
bench_pm "bun" "bun install" "rm -rf ~/.bun/install/cache"
bench_pm "pnpm" "pnpm install" "pnpm store prune"
bench_pm "npm" "npm install --no-audit --no-fund" "npm cache clean --force"
bench_pm "yarn" "yarn install" "yarn cache clean"

echo "Benchmark written to $OUT_FILE"
cat "$OUT_FILE"
