#!/usr/bin/env bash
# Read only this trial's Taildrop file. Leave the rest of the inbox alone.
set -euo pipefail
umask 077
file=${1:?Expected a video filename}
sha=${2:?Expected the SHA-256 reported by the Mac}
[[ "$file" =~ ^[a-zA-Z0-9_-][a-zA-Z0-9._-]*\.(mp4|webm)$ && "$sha" =~ ^[0-9a-f]{64}$ ]] || exit 2
dir="$HOME/Videos/Edit verification"
mkdir -p "$dir"
temp="$(mktemp "$dir/.incoming.XXXXXXXX")"
trap 'rm -f "$temp"' EXIT
get_file() {
  curl --fail --silent --show-error --max-time 120 --unix-socket /var/run/tailscale/tailscaled.sock "$@" "http://local-tailscaled.sock/localapi/v0/files/$file"
}
get_file --output "$temp"
printf '%s  %s\n' "$sha" "$temp" | sha256sum --check --status
ffmpeg -nostdin -v error -xerror -i "$temp" -map 0:v:0 -f null -
ln "$temp" "$dir/$file"
echo "$dir/$file"
get_file --request DELETE
