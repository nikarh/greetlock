#!/usr/bin/env bash
# Waits until the job `package (x86_64)` of this run is done, and puts its programs into out/, or a file `failed`.
# Environment: GH_TOKEN, GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT.
set -euo pipefail
run=repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID
mkdir -p out
trap 'touch out/failed' ERR

# GitHub has nothing that tells a job when another one is done, unless it starts after that
until
  # Of all attempts: one that succeeded isn't run again
  found=$(gh api "$run/jobs?filter=all&per_page=100" \
    --jq '[.jobs[] | select(.name == "package (x86_64)")] | max_by(.run_attempt).conclusion // "running"' || echo unknown)
  [[ $found != running && $found != unknown ]]
do sleep 5; done
[[ $found == success ]]
gh run download "$GITHUB_RUN_ID" -R "$GITHUB_REPOSITORY" -n package-x86_64 -D out/package
tar -xzf out/package/greetlock-x86_64-linux-gnu.tar.gz -C out/package greetlock greetlock-splash
# The tests wait for the last one
mv out/package/greetlock-splash out/package/greetlock out/
