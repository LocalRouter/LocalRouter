#!/bin/bash
# Turn a winXP build into the demo the website serves: write its index.html and
# take out what it loads from other sites. The website promises that nothing
# comes from elsewhere, and the policy in index.html enforces it for the rest.
#
# Usage: finish-winxp.sh <build-folder>

set -euo pipefail

DIR="$1"

find "$DIR/static/js" "$DIR/static/css" -name 'main*.js' -o -name 'main*.css' | while read -r file; do
  perl -0pi -e '
    s/\@import url\(\x27?https?:[^)]*\);(\\n)?//g;
    s/url\(https?:[^)]*\) no-repeat center center fixed/#3a6ea5/g;
  ' "$file"
done

JS_FILE=$(cd "$DIR/static/js" && ls main*.js)
CSS_FILE=$(cd "$DIR/static/css" && ls main*.css)

cat > "$DIR/index.html" << EOF
<!doctype html><html lang="en"><head><meta http-equiv="Content-Security-Policy" content="default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; media-src 'self' data: blob:; connect-src 'self'; frame-src 'self'; object-src 'none'; base-uri 'self'"/><meta name="og:title" content="LocalRouter - Windows XP Demo"/><meta name="og:description" content="LocalRouter demo running in a Windows XP environment"/><meta name="description" content="LocalRouter demo running in a Windows XP environment"/><meta charset="utf-8"/><meta name="viewport" content="width=device-width,initial-scale=1,shrink-to-fit=no"/><meta name="apple-mobile-web-app-capable" content="yes"/><meta name="theme-color" content="#fff"/><link rel="shortcut icon" href="/winxp/favicon.ico"/><link rel="apple-touch-icon" href="/winxp/favicon.ico"/><link rel="manifest" href="/winxp/manifest.json"/><title>LocalRouter - Windows XP Demo</title>
<script defer="defer" src="/winxp/static/js/$JS_FILE"></script><link href="/winxp/static/css/$CSS_FILE" rel="stylesheet"></head><body><noscript>You need to enable JavaScript to run this app.</noscript><div id="root"></div></body></html>
EOF
