#!/usr/bin/env bash
# Print the tags, separated by commas, for a LocalRouter container image.
#
# Usage: scripts/docker-tags.sh <image> <version> <latest-release-tag> [suffix]
#
# `latest` only goes to the release GitHub calls the latest, which is never a
# pre-release. So neither a pre-release nor a rebuild of an older version
# replaces what `docker pull <image>:latest` gives.
set -euo pipefail

image="$1" version="$2" latest_release="$3" suffix="${4:-}"
if [[ -z "$latest_release" ]]; then
  echo "error: the latest release is unknown" >&2
  exit 1
fi

tags="${image}:${version}${suffix},${image}:v${version}${suffix}"
if [[ "$latest_release" == "v${version}" ]]; then
  tags+=",${image}:latest${suffix}"
fi
echo "$tags"
