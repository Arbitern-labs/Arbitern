#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
semantic_only=false
if [[ "${1:-}" == "--semantic-only" ]]; then
  semantic_only=true
elif [[ -n "${1:-}" ]]; then
  echo "usage: $0 [--semantic-only]" >&2
  exit 2
fi

cd "$repo_root"

# Architecture/diagram alignment tests are ignored by the default workspace
# suite while the per-change Archify requirement is paused. This user-run
# command includes them for manual architecture maintenance.
cargo test -p arb-engine architecture_contract:: -- --include-ignored

if [[ "$semantic_only" == true ]]; then
  echo "architecture semantic contract: passed"
  exit 0
fi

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

review_dir="$(mktemp -d -p "${TMPDIR:-/tmp}" arbitern-architecture-check.XXXXXX)"
trap 'rm -rf -- "$review_dir"' EXIT

for diagram in system-architecture execution-architecture; do
  source_json="docs/$diagram.architecture.json"
  checked_html="docs/$diagram.html"
  node "$archify_cli" validate architecture "$source_json" --quality showcase --json
  node "$archify_cli" deliver architecture "$source_json" \
    "$review_dir/$diagram.html" --quality showcase --json

  if ! cmp -s "$checked_html" "$review_dir/$diagram.html"; then
    echo "architecture HTML is stale; regenerate it from $source_json" >&2
    echo "expected and checked artifact hashes:" >&2
    sha256sum "$review_dir/$diagram.html" "$checked_html" >&2
    exit 1
  fi
done

echo "architecture source, HTML, and runtime contract: passed"
