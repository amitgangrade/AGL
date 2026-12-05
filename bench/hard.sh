#!/usr/bin/env bash
# The hard maintenance benchmark: a 300-module repository with 6 shared core
# ("hub") modules, so each change reaches 13-28 modules instead of 3.
#
#   bench/hard.sh                    # Claude Haiku 5.5, plain / tools / edit
#   CONDITIONS="plain edit" AGL_FLAGS="--relax=labels" bench/hard.sh
#
# Uses the API when ANTHROPIC_API_KEY is set, otherwise Claude Code (VIA=...).
set -euo pipefail

MODEL="${MODEL:-claude-haiku-5-5}"
EFFORT="${EFFORT:-medium}"
VIA="${VIA:-auto}"
CONDITIONS="${CONDITIONS:-plain tools edit}"
AGL_FLAGS="${AGL_FLAGS:-}"
LIM=()
if [ -n "${LIMIT:-}" ]; then LIM=(--limit "$LIMIT"); fi

cd "$(dirname "$0")/.."
cargo build --release --quiet
export AGL_BIN="$PWD/target/release/agl"

TASKS=bench/results/hard-tasks
if [ ! -f "$TASKS/.done" ]; then
  rm -rf "$TASKS"
  echo "== tasks: 2 per kind, 300 modules, 6 hubs"
  python3 bench/maint/tasks.py --modules 300 --hubs 6 --seed 1 --per-kind 2 --out "$TASKS" --check-reference
  touch "$TASKS/.done"
fi

for c in $CONDITIONS; do
  echo "== maintenance (hard): condition $c ${AGL_FLAGS}"
  python3 bench/maint/run.py --tasks "$TASKS" --condition "$c" --model "$MODEL" --effort "$EFFORT" --via "$VIA" \
    --agl-flags "$AGL_FLAGS" --max-turns 60 --max-tokens-per-task 1500000 --jobs 2 "${LIM[@]}"
done
