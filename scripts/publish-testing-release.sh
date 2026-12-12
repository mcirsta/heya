#!/usr/bin/env bash
# Publishes testing builds as one GitHub prerelease per alpha version. The
# macOS and Windows package workflows each call this after their checks, in
# whichever order they finish: the first creates the release, the others add
# their files to it. Files already published are never replaced.
#
# Usage: publish-testing-release.sh VERSION SOURCE_SHA NOTES FILE...
# Each FILE.sha256 beside a FILE is checked and published with it. Needs
# GH_TOKEN and GITHUB_REPOSITORY, as in GitHub Actions.
set -euo pipefail

version=$1 source_sha=$2 notes=$3
shift 3
case "$version" in
  *-alpha.*) ;;
  *) echo "Only alpha testing versions are published by this workflow."; exit 0 ;;
esac
files=()
for file in "$@"; do
  (cd "$(dirname "$file")" && sha256sum -c "$(basename "$file").sha256")
  files+=("$file" "$file.sha256")
done

current_main=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/main" --jq .object.sha)
if [ "$current_main" != "$source_sha" ]; then
  echo "Main advanced during this build; wait for the newer commit's checks."
  exit 0
fi

tag="v$version"
if ! gh release view "$tag" --repo "$GITHUB_REPOSITORY" >/dev/null 2>&1; then
  if gh release create "$tag" "${files[@]}" \
      --repo "$GITHUB_REPOSITORY" --target "$source_sha" \
      --title "Heya $version — testing" \
      --notes-file "$notes" --prerelease; then
    exit 0
  fi
  # Another workflow may have created it at the same moment.
  gh release view "$tag" --repo "$GITHUB_REPOSITORY" >/dev/null
fi

target=$(gh release view "$tag" --repo "$GITHUB_REPOSITORY" --json targetCommitish --jq .targetCommitish)
if [ "$target" != "$source_sha" ]; then
  echo "$tag was published from another commit; bump the version for a new release."
  exit 0
fi
published=$(gh release view "$tag" --repo "$GITHUB_REPOSITORY" --json assets --jq '.assets[].name')
missing=()
for file in "${files[@]}"; do
  if ! grep -qxF "$(basename "$file")" <<<"$published"; then
    missing+=("$file")
  fi
done
if [ ${#missing[@]} -eq 0 ]; then
  echo "$tag already has these files; release assets are never replaced."
  exit 0
fi
gh release upload "$tag" "${missing[@]}" --repo "$GITHUB_REPOSITORY"
