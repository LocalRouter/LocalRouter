#!/bin/sh
# Answers as Bitwarden's `bw` does, for an account whose password is "right".
# What it knows is in files in its data directory.
dir="$BITWARDENCLI_APPDATA_DIR"
echo "$*" >>"$dir/calls"

ok() { printf '{"success":true,"data":%s}' "$1"; exit 0; }
fail() { printf '{"success":false,"message":"%s"}' "$1"; exit 1; }
signed_in() { [ -f "$dir/email" ] || fail "You are not logged in."; }
unlocked() {
  signed_in
  [ -n "$BW_SESSION" ] && [ "$BW_SESSION" = "$(cat "$dir/session" 2>/dev/null)" ] ||
    fail "Vault is locked."
}
open() {
  session="session-$$"
  echo "$session" >"$dir/session"
  ok "{\"object\":\"message\",\"raw\":\"$session\"}"
}
ask() {
  printf '? %s ' "$1" >&2
  read -r answer || fail "Login failed."
  # Shown again with the answer, as `bw` does.
  printf '\033[2K\033[G? %s %s\n' "$1" "$answer" >&2
}

first='{"id":"11111111-aaaa","name":"First","type":1,"folderId":"f","notes":"a note","login":{"username":"me","password":"first password"}}'
second='{"id":"22222222-bbbb","name":"Second","type":1,"login":{"username":"you","password":"second password","totp":"JBSWY3DPEHPK3PXP"}}'

case "$1 $2" in
"status "*)
  state=locked
  [ -n "$BW_SESSION" ] && [ "$BW_SESSION" = "$(cat "$dir/session" 2>/dev/null)" ] && state=unlocked
  [ -f "$dir/email" ] || ok '{"object":"template","template":{"serverUrl":null,"status":"unauthenticated"}}'
  ok "{\"object\":\"template\",\"template\":{\"serverUrl\":\"$(cat "$dir/server")\",\"userEmail\":\"$(cat "$dir/email")\",\"status\":\"$state\"}}"
  ;;
"config server")
  [ -f "$dir/email" ] && fail "Logout required before server config update."
  echo "$3" >"$dir/server"
  echo "Unable to fetch ServerConfig" >&2
  ok '{"object":"message"}'
  ;;
"login --apikey")
  [ "$BW_CLIENTID/$BW_CLIENTSECRET" = "user.1/api secret" ] ||
    fail "client_id or client_secret is incorrect. Try again."
  echo "me@example.com" >"$dir/email"
  ok '{"object":"message","title":"You are logged in!"}'
  ;;
"login "*)
  [ "$LOCALROUTER_BW_PASSWORD" = right ] ||
    fail "Invalid master password. Confirm your email is correct and your account was created on example.com."
  if [ "$2" = steps@example.com ]; then
    printf '? Two-step login method: (Use arrow keys)\n❯ Authenticator App \n  Email \n  ──────\n  Cancel ' >&2
    read -r method || fail "Login failed."
    printf '\033[2K\033[G? Two-step login method: %s\n' "$method" >&2
    sleep 1
    ask "Two-step login code:"
    [ "$answer" = 123456 ] || fail "Two-step token is invalid. Try again."
    ask "New device verification required. Enter OTP sent to login email:"
    [ "$answer" = 777777 ] || fail "Invalid New Device OTP"
  fi
  echo "$2" >"$dir/email"
  open
  ;;
"unlock --passwordenv")
  signed_in
  [ "$LOCALROUTER_BW_PASSWORD" = old ] && fail "Invalid master password."
  [ "$LOCALROUTER_BW_PASSWORD" = right ] ||
    fail "Cryptography error, The decryption operation failed"
  open
  ;;
"unlock "*)
  signed_in
  [ -f "$dir/app" ] && open
  ask "Master password: [input is hidden]"
  fail "Master password is required."
  ;;
"lock "*) signed_in; rm -f "$dir/session"; ok '{"object":"message"}' ;;
"logout "*) signed_in; rm -f "$dir/session" "$dir/email"; ok '{"object":"message"}' ;;
"sync "*) signed_in; ok '{"object":"message"}' ;;
"list items") unlocked; ok "{\"object\":\"list\",\"data\":[$first,$second]}" ;;
"list folders") unlocked; ok '{"object":"list","data":[{"id":"f","name":"Work"},{"id":null,"name":"No Folder"}]}' ;;
"create item" | "edit item")
  unlocked
  base64 -d >"$dir/written" || base64 -D >"$dir/written" || fail "Error parsing the encoded request data."
  [ -f "$dir/breaks" ] && fail "Connection reset"
  ok "$(cat "$dir/written" | sed 's/^{/{"id":"33333333-cccc",/')"
  ;;
"delete item")
  unlocked
  [ "$3" = 11111111-aaaa ] || [ "$3" = 22222222-bbbb ] || fail "Not found."
  echo "$*" >"$dir/deleted"
  printf '{"success":true}'
  ;;
"get item")
  unlocked
  case "$3" in
  11111111-aaaa) ok "$first" ;;
  22222222-bbbb) ok "$second" ;;
  *) fail "Not found." ;;
  esac
  ;;
*) fail "unknown command" ;;
esac
