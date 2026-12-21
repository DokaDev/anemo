#!/usr/bin/env bash
# Refuses to release a commit that is not on main, or whose checks of ci.yml did not all succeed
# for exactly that commit. A check with no run, or still running, has not passed. Run in a
# checkout of the tagged commit with the whole history, with GH_TOKEN (checks: read) and GH_REPO.
# The names are those of the jobs of ci.yml that the ruleset of main requires.
set -euo pipefail

required=("fmt, clippy, tests" "actionlint" "cargo deny" "minimum Rust version")

sha=$(git rev-parse HEAD)
if ! git merge-base --is-ancestor "$sha" origin/main; then
  echo "::error::$sha is not on main: tag a commit of main" >&2
  exit 1
fi

runs=$(gh api --paginate "repos/$GH_REPO/commits/$sha/check-runs?per_page=100&filter=latest" \
  --jq '.check_runs[] | select(.app.slug == "github-actions") | [.id, .status, .conclusion // "", .name] | @tsv')

failed=0
for name in "${required[@]}"; do
  # The newest run of the name: a run again of a check replaces what it said before.
  latest=$(awk -F '\t' -v name="$name" '$4 == name' <<< "$runs" | sort -n | tail -n 1)
  IFS=$'\t' read -r _ status conclusion _ <<< "$latest"
  if [[ -z $latest ]]; then
    why="has no run for this commit"
  elif [[ $status != completed ]]; then
    why="has not finished ($status)"
  elif [[ $conclusion != success ]]; then
    why="did not succeed ($conclusion)"
  else
    continue
  fi
  echo "::error::the check '$name' $why" >&2
  failed=1
done

if ((failed)); then
  echo "nothing is released. Once CI has passed on $sha, run the failed jobs of this release again." >&2
  exit 1
fi
echo "$sha is on main and its checks succeeded"
