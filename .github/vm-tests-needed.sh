#!/usr/bin/env bash
# Prints whether CI has to run the tests in virtual machines: `false` when a pull request changes only documents, and on
# main when the pull request passed them with the very same files. In doubt `true`.
# Environment: GH_TOKEN, GITHUB_EVENT_NAME, GITHUB_REPOSITORY, GITHUB_SHA. The checkout has the commit's parents.
set -euo pipefail

documents_only() {
  local changed
  # GitHub merges the pull request into main to test it: the first parent is main
  changed=$(git diff --name-only --no-renames HEAD^1 HEAD) || return
  [[ -n $changed ]] || return
  ! grep -qvE '^(docs/|e2e/demo/|[^/]+\.md$)' <<<"$changed"
}

passed_already() {
  local head tree tested result
  head=$(gh api "repos/$GITHUB_REPOSITORY/commits/$GITHUB_SHA/pulls" \
    --jq ".[] | select(.merge_commit_sha == \"$GITHUB_SHA\") | .head.sha") || return
  [[ $head =~ ^[0-9a-f]{40}$ ]] || return
  tree=$(git rev-parse 'HEAD^{tree}') || return
  tested=$(gh api "repos/$GITHUB_REPOSITORY/git/commits/$head" --jq .tree.sha) || return
  [[ $tree == "$tested" ]] || return
  # 15368 is GitHub Actions
  result=$(gh api "repos/$GITHUB_REPOSITORY/commits/$head/check-runs?check_name=end-to-end&app_id=15368" \
    --jq '[.check_runs[].conclusion] | unique | join(" ")') || return
  [[ $result == success ]]
}

needed=true
case $GITHUB_EVENT_NAME in
  pull_request) if documents_only; then needed=false; fi ;;
  push) if passed_already; then needed=false; fi ;;
esac
echo "$needed"
