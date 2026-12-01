#!/usr/bin/env bash
# Advances this repository's Nostr (ngit) state to match a traditional forge
# (GitHub, GitLab, ...) when the forge is a clean fast-forward ahead. This is
# the other half of .github/workflows/ngit-pull.yml: that workflow pulls ngit
# commits into GitHub through a PR; this script pulls GitHub commits into
# ngit by fast-forwarding the local branch and running `ngit sync
# --trust-server`. Neither direction ever pushes or force-pushes into the
# other side.
#
# Run this on the ngit side, wherever the repository's Nostr signing key (or
# NIP-46 bunker connection) is already configured for `ngit` — see
# `ngit --customize` and docs/github-actions.md. It is not a GitHub Actions
# workflow: it needs a key GitHub Actions does not have, so it is meant to
# run locally or on a self-hosted scheduler the key owner controls (see the
# accompanying systemd timer, packaging/ngit-pull-from-forge.timer).
#
# Usage: packaging/ngit-pull-from-forge.sh [BRANCH]
#   BRANCH   defaults to the current branch (git symbolic-ref --short HEAD)
#
# Environment:
#   NGIT_FORGE_REMOTE   git remote name for the forge (default: origin)
#   NGIT_DRY_RUN        set to 1 to compare and report without running
#                       `ngit sync` or changing the local branch
#
# Exit status:
#   0  in sync, or the forge was behind/even (nothing to do), or a clean
#      fast-forward was applied and synced
#   1  diverged: both sides have commits the other lacks. Nothing was
#      changed. Resolve by hand:
#        git fetch <forge-url> <branch> && git merge FETCH_HEAD
#        # once that merge is clean and pushed to the forge if needed:
#        git push nostr +<branch>
#      (ngit sync --force only re-publishes already-correct Nostr state to
#      non-GRASP git servers; it does not resolve a real divergence.)
#   2  usage or environment error (not a git repo, remote missing, etc.)

set -euo pipefail

FORGE_REMOTE=${NGIT_FORGE_REMOTE:-origin}
DRY_RUN=${NGIT_DRY_RUN:-0}

if ! git rev-parse --git-dir >/dev/null 2>&1; then
  echo "Not inside a git repository." >&2
  exit 2
fi

BRANCH=${1:-$(git symbolic-ref --short HEAD 2>/dev/null || true)}
if [[ -z "$BRANCH" ]]; then
  echo "Could not determine the current branch; pass it explicitly: $0 <branch>" >&2
  exit 2
fi

if ! git remote get-url "$FORGE_REMOTE" >/dev/null 2>&1; then
  echo "No '$FORGE_REMOTE' remote configured. Set NGIT_FORGE_REMOTE to the right remote name." >&2
  exit 2
fi

echo "Fetching $FORGE_REMOTE/$BRANCH..."
git fetch --no-tags "$FORGE_REMOTE" "$BRANCH"

read -r ahead behind < <(git rev-list --left-right --count "$BRANCH...FETCH_HEAD")

echo "nostr ahead=$ahead behind=$behind (relative to $FORGE_REMOTE/$BRANCH)"

if [[ "$ahead" -gt 0 && "$behind" -gt 0 ]]; then
  cat >&2 <<EOF
DIVERGED: both $BRANCH and $FORGE_REMOTE/$BRANCH have commits the other
lacks ($ahead unique to $BRANCH, $behind unique to $FORGE_REMOTE/$BRANCH).
Nothing was changed. Resolve by hand:
  git fetch $(git remote get-url "$FORGE_REMOTE") $BRANCH && git merge FETCH_HEAD
  # once that merge is clean and reflects what you want on the forge too:
  git push nostr +$BRANCH
EOF
  exit 1
fi

if [[ "$behind" -eq 0 ]]; then
  echo "Nothing to do: $FORGE_REMOTE/$BRANCH is not ahead of $BRANCH."
  exit 0
fi

echo "$FORGE_REMOTE/$BRANCH is a clean fast-forward ($behind commit(s)) ahead of $BRANCH."

if [[ "$DRY_RUN" = "1" ]]; then
  echo "NGIT_DRY_RUN=1: not fast-forwarding or running ngit sync."
  exit 0
fi

git merge --ff-only FETCH_HEAD
echo "Fast-forwarded $BRANCH. Publishing the new tip to Nostr..."
ngit sync --trust-server --ref-name "$BRANCH"
echo "Done."
