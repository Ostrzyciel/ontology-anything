#!/bin/sh
# Verify the Ontology Trilogy upstream sync state file recorded by workflow wf:6
# (`trilogy-sync-shas` in the integration worktree's git dir) and working tree cleanliness.
set -eu

STALE_AOM_SHA="11ef290aa25fec908a95948caaa1760e9268c2a1"
MOL_REMOTE="${TRILOGY_MOL_REMOTE:-https://github.com/gogoymh/meta-ontology-lean.git}"
AOM_REMOTE="${TRILOGY_AOM_REMOTE:-https://github.com/gogoymh/auto-ontology-mcp.git}"

resolve_state_file() {
  if [ -n "${TRILOGY_SYNC_SHAS_FILE:-}" ]; then
    printf '%s\n' "$TRILOGY_SYNC_SHAS_FILE"
    return 0
  fi
  common_dir=$(git rev-parse --git-common-dir)
  candidate="$common_dir/worktrees/preconquer-gogoymh/trilogy-sync-shas"
  if [ -f "$candidate" ] || [ -d "$common_dir/worktrees/preconquer-gogoymh" ]; then
    printf '%s\n' "$candidate"
    return 0
  fi
  printf '%s/trilogy-sync-shas\n' "$(git rev-parse --git-dir)"
}

check_state() {
  state_file=$(resolve_state_file)
  test -f "$state_file"
  grep -Eq '^[0-9a-f]{40} [0-9a-f]{40}$' "$state_file"
  ! grep -q "$STALE_AOM_SHA" "$state_file"
}

check_synced() {
  state_file=$(resolve_state_file)
  mol_sha=$(git ls-remote "$MOL_REMOTE" refs/heads/main 2>/dev/null | cut -f1)
  aom_sha=$(git ls-remote "$AOM_REMOTE" refs/heads/main 2>/dev/null | cut -f1)
  test -n "$mol_sha"
  test -n "$aom_sha"
  test "$(cat "$state_file" 2>/dev/null)" = "$mol_sha $aom_sha"
}

check_clean() {
  sh -n "$0"
  test -z "$(git status --porcelain)"
}

run_self_test() {
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/oa-trilogy-sync.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT

  if TRILOGY_SYNC_SHAS_FILE="$tmp/missing" "$0" state 2>/dev/null; then
    echo "expected missing state file to fail" >&2
    exit 1
  fi

  printf 'not-a-sha\n' >"$tmp/malformed"
  if TRILOGY_SYNC_SHAS_FILE="$tmp/malformed" "$0" state 2>/dev/null; then
    echo "expected malformed state file to fail" >&2
    exit 1
  fi

  printf '9d39ed8cab4abd7d5039a90783c82742b8cbaad1 %s\n' "$STALE_AOM_SHA" >"$tmp/stale"
  if TRILOGY_SYNC_SHAS_FILE="$tmp/stale" "$0" state 2>/dev/null; then
    echo "expected stale AOM SHA to fail" >&2
    exit 1
  fi

  printf '2047e9785cf0752a50be205f4ee4ea103d5ad9c9 73259dce66bf8ad9fbf625e0e1477d948a2a0706\n' >"$tmp/valid"
  TRILOGY_SYNC_SHAS_FILE="$tmp/valid" "$0" state
}

cmd="${1:-all}"
case "$cmd" in
  state)
    check_state
    ;;
  synced)
    check_synced
    ;;
  clean)
    check_clean
    ;;
  self-test)
    run_self_test
    ;;
  all)
    run_self_test
    check_state
    check_synced
    check_clean
    ;;
  *)
    echo "usage: $0 {state|synced|clean|self-test|all}" >&2
    exit 2
    ;;
esac
