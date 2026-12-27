#!/usr/bin/env bash
set -euo pipefail

# Rebase the Flutter fork onto a stable Zed release tag.
# Usage: ./scripts/sync-upstream.sh v1.33.0

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <stable-zed-tag>" >&2
  exit 2
fi

TAG="$1"
FORK_BRANCH="flutter-support"

cd "$(git rev-parse --show-toplevel)"

if [[ -n "$(git status --porcelain)" ]]; then
  echo "Working tree is dirty; commit or stash changes before syncing." >&2
  exit 1
fi

if ! git remote get-url upstream >/dev/null 2>&1; then
  git remote add upstream https://github.com/zed-industries/zed.git
fi

git fetch upstream --prune --tags

if ! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
  echo "Unknown tag: $TAG" >&2
  exit 1
fi

if ! git show-ref --verify --quiet "refs/heads/$FORK_BRANCH"; then
  echo "Missing branch: $FORK_BRANCH" >&2
  exit 1
fi

git switch "$FORK_BRANCH"

if ! git merge-base --is-ancestor "$TAG" HEAD; then
  echo "Current branch does not share history with $TAG." >&2
  echo "The public flutter-support branch uses a source-snapshot history; run this" >&2
  echo "helper from a full-history clone/branch instead." >&2
  exit 1
fi

git rebase "$TAG"

echo "Rebased $FORK_BRANCH onto $TAG"
echo "Next: cargo test -p flutter && cargo check -p zed --features flutter_support"
