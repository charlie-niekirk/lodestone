#!/usr/bin/env bash
# Phase-gate cleanup: remove worker worktrees, merged pr/* branches, build caches and dev data.
# Usage: script/clean-phase.sh [--yes]
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$(pwd -P)

if [[ "${1:-}" != "--yes" ]]; then
  echo "This removes every git worktree except $ROOT, merged pr/* branches (local + origin),"
  echo "all target/ dirs and .lodestone-dev/. Re-run with --yes to proceed."
  exit 1
fi

echo "==> Removing worker worktrees"
git worktree list --porcelain | awk '/^worktree /{print substr($0,10)}' | while read -r wt; do
  [[ "$(cd "$wt" 2>/dev/null && pwd -P)" == "$ROOT" ]] && continue
  echo "    $wt"
  git worktree remove --force "$wt" || rm -rf "$wt"
done
git worktree prune

echo "==> Deleting merged pr/* branches"
git fetch --prune origin
for b in $(git for-each-ref --format='%(refname:short)' 'refs/heads/pr/*'); do
  git branch -D "$b"
done
# Branches the desktop app creates for each worker worktree; delete only those already on main.
for b in $(git branch --merged main --list 'claude/*' --format='%(refname:short)'); do
  git branch -d "$b"
done
for b in $(git for-each-ref --format='%(refname:lstrip=3)' 'refs/remotes/origin/pr/*'); do
  # Only delete remote branches whose PR is merged or closed.
  state=$(gh pr view "$b" --json state --jq .state 2>/dev/null || echo NONE)
  if [[ "$state" == "MERGED" || "$state" == "CLOSED" || "$state" == "NONE" ]]; then
    git push origin --delete "$b" || true
  else
    echo "    keeping origin/$b (PR is $state)"
  fi
done

echo "==> cargo clean + dev caches"
cargo clean
find . -name target -type d -prune -exec rm -rf {} + 2>/dev/null || true
rm -rf .lodestone-dev

echo "==> Verify"
git worktree list
if find . -name target -type d -prune | grep -q .; then
  echo "ERROR: target/ directories remain" >&2
  exit 1
fi
echo "Clean."
