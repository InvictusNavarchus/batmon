#!/usr/bin/env bash
# cargo-release's pre-release-hook: the last gate before the commit and tag.
set -euo pipefail
cd "$(dirname "$0")/.."

# Refuse to release with nothing under the heading, since that section is the
# release notes. The hook runs after the changelog replacements but also during
# a dry run, which does not write them, so the section to check is still called
# Unreleased in a preview and already renamed in a real run.
if [ "${DRY_RUN:-true}" = true ]; then
  section=Unreleased
else
  section=${NEW_VERSION:?}
fi
scripts/release-notes.sh "$section" >/dev/null

# HEAD is still the last ordinary commit here; the version bump commit does not
# exist yet and is validated by release.yml instead. Requiring HEAD's CI run
# catches failures that only occur on GitHub's runners, and rejects unpushed
# commits.
head=$(git rev-parse HEAD)
passed=$(gh run list --workflow ci.yml --branch master --event push \
  --commit "$head" --status success --limit 1 --json databaseId --jq length)
if [ "$passed" != 1 ]; then
  echo "error: no successful CI run on master for $head" >&2
  echo "Push it and wait for ci.yml to pass, then release again." >&2
  exit 1
fi

sh scripts/validate.sh
