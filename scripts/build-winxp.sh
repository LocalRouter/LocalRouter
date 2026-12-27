#!/bin/bash
# Build winXP demo and copy to website public directory

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LOCALROUTER_DIR="$(dirname "$SCRIPT_DIR")"
WINXP_DIR="/Users/matus/dev/winXP"
TARGET_DIR="$LOCALROUTER_DIR/website/public/winxp"

echo "Building winXP..."
cd "$WINXP_DIR"
DISABLE_ESLINT_PLUGIN=true npm run build

echo "Copying build to $TARGET_DIR..."
rm -rf "$TARGET_DIR"
cp -r "$WINXP_DIR/build" "$TARGET_DIR"

echo "Finishing the build..."
"$SCRIPT_DIR/finish-winxp.sh" "$TARGET_DIR"

echo "Done! winXP demo deployed to $TARGET_DIR"
