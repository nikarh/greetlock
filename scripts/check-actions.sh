#!/usr/bin/env bash
# Checks that every action in .github/workflows is pinned to a full commit SHA (with its version in a comment, which
# Dependabot keeps up to date) and is either GitHub's own (actions/*) or listed in .github/allowed-actions.txt. And that
# releases are built without anything from a cache, and that CI runs every part of the end-to-end tests.
set -euo pipefail
cd "$(dirname "$0")/.."

mapfile -t allowed < <(grep -vE '^\s*(#|$)' .github/allowed-actions.txt)
failed=0
while IFS= read -r line; do
  file=${line%%:*}
  rest=${line#*:}
  number=${rest%%:*}
  uses=$(sed -E 's/.*uses:[[:space:]]*//' <<< "${rest#*:}")
  [[ $uses == ./* ]] && continue # a workflow of this repository
  action=${uses%%@*}
  ref=${uses#*@}
  if ! [[ $ref =~ ^[0-9a-f]{40}[[:space:]]+#[[:space:]]+v[0-9] ]]; then
    echo "$file:$number: $action is not pinned to a full commit SHA with its version as a comment" >&2
    failed=1
  fi
  if [[ $action != actions/* ]] && ! grep -qxF "$action" < <(printf '%s\n' "${allowed[@]}"); then
    echo "$file:$number: $action is not in .github/allowed-actions.txt" >&2
    failed=1
  fi
done < <(grep -nH -E '^\s*-?\s*uses:' .github/workflows/*.yml)

release=.github/workflows/publish.yml
if grep -nE '^[^#]*uses:.*cache' "$release" >&2; then
  echo "$release: a release is built with a cache" >&2
  failed=1
fi
if (($(grep -c 'uses: jdx/mise-action' "$release") != $(grep -cE '^ +cache: false$' "$release"))); then
  echo "$release: mise-action has a cache unless it says \`cache: false\`" >&2
  failed=1
fi

ci=.github/workflows/ci.yml
for program in run boot; do
  of=$(sed -nE "s/.*program: $program, part: [0-9]+, of: ([0-9]+) .*/\1/p" "$ci" | sort -u)
  parts=$(sed -nE "s/.*program: $program, part: ([0-9]+), of: .*/\1/p" "$ci" | sort -n | paste -sd ' ')
  if ! [[ $of =~ ^[0-9]+$ && $parts == "$(seq -s ' ' "$of")" ]]; then
    echo "$ci: not every part of e2e/$program.py runs: $parts of $of" >&2
    failed=1
  fi
done
exit $failed
