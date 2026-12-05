#!/usr/bin/env bash
# First real run of both benchmarks.
#
#   bench/pilot.sh                  # Claude Haiku 5.5, full pilot (estimated $1-3)
#   LIMIT=3 bench/pilot.sh          # smoke run: 3 problems / 3 tasks per condition
#   MODEL=claude-sonnet-5-5 bench/pilot.sh
#   VIA=api bench/pilot.sh          # force the API backend
#
# Runs through the Claude API when ANTHROPIC_API_KEY is set, otherwise through
# Claude Code (`claude -p`) on whatever it is signed in with, such as a Claude
# subscription. Results land in bench/results/ (one .jsonl, .json and .md per
# run). Caps: 3 attempts per generation problem; 40 turns and 600k tokens per
# maintenance task.
set -euo pipefail

MODEL="${MODEL:-claude-haiku-5-5}"
EFFORT="${EFFORT:-medium}"
VIA="${VIA:-auto}"
LIM=()
if [ -n "${LIMIT:-}" ]; then LIM=(--limit "$LIMIT"); fi

cd "$(dirname "$0")/.."
cargo build --release --quiet
export AGL_BIN="$PWD/target/release/agl"

TASKS=bench/results/pilot-tasks
rm -rf "$TASKS"
echo "== maintenance tasks: 2 per kind, 30-module repo"
python3 bench/maint/tasks.py --modules 30 --seed 1 --per-kind 2 --out "$TASKS" --check-reference

echo "== generation: AGL, then Python"
python3 bench/gen/run.py --lang agl --model "$MODEL" --effort "$EFFORT" --via "$VIA" --attempts 3 --jobs 4 "${LIM[@]}"
python3 bench/gen/run.py --lang python --model "$MODEL" --effort "$EFFORT" --via "$VIA" --attempts 3 --jobs 4 "${LIM[@]}"

for c in plain tools edit; do
  echo "== maintenance: condition $c"
  python3 bench/maint/run.py --tasks "$TASKS" --condition "$c" --model "$MODEL" --effort "$EFFORT" --via "$VIA" \
    --max-turns 40 --max-tokens-per-task 600000 --jobs 2 "${LIM[@]}"
done

echo "== done; summaries:"
ls -1t bench/results/*.md | head -5
