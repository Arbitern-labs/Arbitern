#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

archify_cli="${ARCHIFY_CLI:-}"
if [[ -z "$archify_cli" ]]; then
  for candidate in \
    "${HOME}/.codex/skills/archify/bin/archify.mjs" \
    "${HOME}/.agents/skills/archify/bin/archify.mjs"
  do
    if [[ -f "$candidate" ]]; then
      archify_cli="$candidate"
      break
    fi
  done
fi

if [[ -z "$archify_cli" || ! -f "$archify_cli" ]]; then
  echo "Archify CLI not found. Set ARCHIFY_CLI to archify/bin/archify.mjs." >&2
  exit 1
fi

export NODE_OPTIONS="${NODE_OPTIONS:+${NODE_OPTIONS} }--require=${repo_root}/scripts/archify-sync-console.cjs"

for diagram in system-architecture execution-architecture; do
  node "$archify_cli" deliver architecture \
    "docs/$diagram.architecture.json" "docs/$diagram.html" \
    --quality showcase --json
done

scripts/check-architecture.sh
