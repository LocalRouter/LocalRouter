#!/bin/sh
# Answers like `keepassxc-cli`, the program of KeePassXC, for the tests. The
# "database" is what it exports, and what opens it is next to it: "password"
# ("right" without it), "key" (the key file it needs).
dir=$(dirname "$0")
echo "$*" >> "$dir/calls"
fail() {
  echo "$1" >&2
  exit 1
}
[ "$1 $2 $3" = "export --format xml" ] || fail "Invalid command $1."
shift 3
key=
if [ "$1" = --key-file ]; then
  key=$2
  shift 2
fi
[ "$1" = -- ] && shift
grep -q '^Language=en$' "$KPXC_CONFIG" || fail "Fehler beim Lesen der Datenbank"
[ -e "$1" ] || fail "Failed to open database file $1: not found"
printf 'Enter password to unlock %s: ' "$1" >&2
read -r answer
echo >&2
grep -q '<KeePassFile>' "$1" || fail "Error while reading the database: Not a KeePass database."
right=right
[ -e "$dir/password" ] && right=$(cat "$dir/password")
needs=
[ -e "$dir/key" ] && needs=$(cat "$dir/key")
given=
[ -n "$key" ] && given=$(cat "$key")
if [ "$answer" != "$right" ] || [ "$given" != "$needs" ]; then
  fail "Error while reading the database: Invalid credentials were provided, please try again.
If this reoccurs, then your database file may be corrupt."
fi
cat "$1"
