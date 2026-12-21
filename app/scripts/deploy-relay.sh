#!/usr/bin/env bash
# Deploys the live relay from the commit checked out here (release.yml's `cloud` job, never by hand).
#
# Each deploy says which commit it is, and one is never replaced by an older one: a nightly takes
# most of an hour to package, and a relay-only deploy of a later commit finishes in minutes. The
# nightly then put its older relay back, over a database already migrated for the newer one (Dec 21).
# The job's concurrency group lets one deploy run at a time, so nothing lands between the look
# and the deploy.
#
#   GITHUB_SHA=<commit> GH_REPO=<owner/repo> scripts/deploy-relay.sh
set -euo pipefail
cd "$(dirname "$0")/../apps/relay"

# The newest version that names its commit. A secret pushed since makes a version of the same code that names none.
live="$(npx wrangler versions list --env="" --json |
  jq -r '[.[] | select((.annotations["workers/message"] // "") | test("^[0-9a-f]{40}$"))]
    | sort_by(.metadata.created_on) | last | .annotations["workers/message"] // ""')"
if [ -n "$live" ]; then
  case "$(gh api "repos/$GH_REPO/compare/$GITHUB_SHA...$live" --jq .status)" in
    behind | identical) ;;
    ahead)
      echo "::notice::The live relay is already newer ($live) than this build ($GITHUB_SHA), so it stays."
      exit 0
      ;;
    *)
      echo "::error::The live relay ($live) has commits this build ($GITHUB_SHA) lacks. Deploy it from a commit that has both."
      exit 1
      ;;
  esac
fi
npx wrangler d1 migrations apply edit --remote --env=""
npx wrangler deploy --env="" --message "$GITHUB_SHA"
