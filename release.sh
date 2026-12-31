#!/bin/sh
set -euo pipefail

version=$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)
tag="v$version"

status=$(git status --porcelain)
test -z "$status" || { echo "working tree not clean" >&2; exit 1; }
git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null || git tag "$tag"
tagged=$(git rev-parse "$tag^{commit}")
head=$(git rev-parse HEAD)
test "$tagged" = "$head" || { echo "$tag names another commit" >&2; exit 1; }
git push --atomic origin HEAD:master "$tag"

echo "waiting for release workflow on $tag..."
run=""
tries=0
while [ -z "$run" ]; do
  tries=$((tries + 1))
  test "$tries" -le 30 || { echo "no release workflow started for $tag" >&2; exit 1; }
  sleep 10
  run=$(gh run list --workflow=release.yml --branch "$tag" --limit 1 --json databaseId -q '.[0].databaseId' 2>/dev/null || true)
done
gh run watch "$run" --exit-status

tap_dir=$(mktemp -d)
trap 'rm -rf "$tap_dir"' EXIT
gh release download "$tag" --pattern '*.rb' --dir "$tap_dir"
git clone --quiet --depth 1 git@github.com:tylerlaprade/homebrew-tap.git "$tap_dir/tap"
mkdir -p "$tap_dir/tap/Formula"
sed '/^ *#/d' "$tap_dir/cw.rb" >"$tap_dir/tap/Formula/cw.rb"
git -C "$tap_dir/tap" add Formula
if ! git -C "$tap_dir/tap" diff --cached --quiet; then
  git -C "$tap_dir/tap" commit --quiet -m "cw $version"
  git -C "$tap_dir/tap" push --quiet origin HEAD
  echo "formula synced to tap"
else
  echo "formula unchanged"
fi

echo "released $tag"
