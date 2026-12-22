#!/usr/bin/env bash
# Deploys the live relay, or the website, from the commit checked out here (release.yml's `cloud` and `website` jobs,
# never by hand).
#
# Each deploy says which commit it is, and one is never replaced by an older one: a nightly takes
# most of an hour to package, and a relay-only or website-only deploy of a later commit finishes in
# minutes. The nightly then put its older relay back, over a database already migrated for the newer
# one (Dec 21). Each job's concurrency group lets one deploy run at a time, so nothing lands between
# the look and the deploy.
#
#   GITHUB_SHA=<commit> GH_REPO=<owner/repo> scripts/deploy-live.sh relay|web
set -euo pipefail
cd "$(dirname "$0")/../apps"
# The relay's own wrangler deploys both.
PATH="$PATH:$PWD/relay/node_modules/.bin"
case "${1:-}" in
  relay) what="relay" env=(--env="") ;;
  web) what="website" env=() ;;
  *) echo "::error::Say what to deploy: relay or web." && exit 1 ;;
esac
cd "$1"

# The newest version that names its commit. A secret pushed since makes a version of the same code that names none.
live="$(wrangler versions list ${env[@]+"${env[@]}"} --json |
  jq -r '[.[] | select((.annotations["workers/message"] // "") | test("^[0-9a-f]{40}$"))]
    | sort_by(.metadata.created_on) | last | .annotations["workers/message"] // ""')"
if [ -n "$live" ]; then
  case "$(gh api "repos/$GH_REPO/compare/$GITHUB_SHA...$live" --jq .status)" in
    behind | identical) ;;
    ahead)
      echo "::notice::The live $what is already newer ($live) than this build ($GITHUB_SHA), so it stays."
      exit 0
      ;;
    *)
      echo "::error::The live $what ($live) has commits this build ($GITHUB_SHA) lacks. Deploy it from a commit that has both."
      exit 1
      ;;
  esac
fi
if [ "$1" = relay ]; then wrangler d1 migrations apply edit --remote --env=""; fi
wrangler deploy ${env[@]+"${env[@]}"} --message "$GITHUB_SHA"
