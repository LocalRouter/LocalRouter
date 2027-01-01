#!/bin/sh
# Answers like `keeper`, Keeper Commander, for the tests. The state is in files
# next to it: "empty" (no records), "code_wanted" (commands want a code again),
# "device" (this computer is not approved yet, and its code), "two_step" (the
# methods, one in each line, and the code "424242"), "every_time" (the code is
# not remembered), "company" (the account signs in through one).
dir=$(dirname "$0")
echo "$*" >> "$dir/calls"

headless() {
  echo "Persistent login is not working in this non-interactive environment (possibly due to an IP/location change)." >&2
}

right="the  'right' password"
green=$(printf '\033[32m') plain=$(printf '\033[39m')
ask() {
  printf '%s' "$1"
  read -r answer || exit 1
}

approve() {
  echo "${green}Device Approval Required$plain" >&2
  echo "  ${green}1$plain. Email - Send an approval link/code to your email" >&2
  while [ -e "$dir/device" ]; do
    ask "${green}Selection$plain (1, 2, 3, c, q, or press Enter to check approval status): "
    echo "$answer" >> "$dir/answers"
    case $answer in
      1) echo "${green}Email sent to me@example.com$plain" >&2 ;;
      2) echo "Too many requests. Try again later" >&2 ;;
      "c $(cat "$dir/device")") echo "${green}Successfully verified email code.$plain" >&2; rm "$dir/device"; return ;;
      c*) echo "Invalid code. Please try again." >&2 ;;
      "") [ -e "$dir/approved" ] && rm "$dir/device" && return ;;
    esac
    echo "${green}Waiting for device approval.$plain" >&2
    echo "Enter ${green}c <code>$plain to submit a verification code, or press Enter to check status." >&2
  done
}

two_step() {
  echo "${green}Two-Factor Authentication Required$plain" >&2
  echo "Select your 2FA method:" >&2
  n=0
  while read -r method; do n=$((n + 1)); echo "  $green$n$plain. $method" >&2; done < "$dir/two_step"
  echo "  ${green}q$plain. Cancel login" >&2
  while :; do
    ask "${green}Selection$plain (1-$n, Enter for 1, or q to cancel): "
    echo "$answer" >> "$dir/answers"
    if [ ! -e "$dir/every_time" ]; then
      ask 'Change 2FA duration? Options are: login, 12h, 30d (or press Enter to keep "Require Every Login"): '
      echo "$answer" >> "$dir/answers"
    fi
    echo
    ask "${green}Enter 2FA Code: $plain"
    [ "$answer" = 424242 ] && break
    echo "Invalid 2FA code. Please try again." >&2
  done
  echo "${green}2FA code verified.$plain" >&2
}

if [ "$1 $2 $3" = "login --new-login --skip-scan" ]; then
  [ -t 0 ] || { headless; exit; }
  [ -e "$dir/locked" ] && { echo "*** This device is locked ***" >&2; exit; }
  [ -e "$dir/device" ] && approve
  [ -e "$dir/company" ] && ask "Selection (or paste SSO Token directly): "
  [ -e "$dir/two_step" ] && two_step
  while :; do
    stty -echo
    printf '%sPassword: %s' "$green" "$plain" > /dev/tty
    read -r password
    stty echo
    echo
    [ "$password" = "$right" ] && break
    echo "Invalid email or password combination, please re-enter." >&2
  done
  echo "${green}Keeper login successful.$plain" >&2
  echo "Type \"${green}keeper shell$plain\" for the interactive shell, \"${green}keeper supershell$plain\" for the vault UI," >&2
  echo "or \"${green}keeper help$plain\" to see all available commands." >&2
  exit
fi

signed_in=
# Commander signs in by itself before a command that needs it.
enter() {
  [ -n "$signed_in" ] && return
  [ "$KEEPER_PASSWORD" = "$right" ] && [ ! -e "$dir/code_wanted" ] || { headless; return 1; }
  signed_in=1
}

mail='{
  "record_uid": "-mail",
  "title": "Mail",
  "type": "login",
  "fields": [
    {"type": "login", "value": ["me"]},
    {"type": "password", "value": ["mail password"]},
    {"type": "url", "value": ["https://mail.example.com/login?x=1"]},
    {"type": "fileRef", "value": ["abc"]},
    {"type": "oneTimeCode", "value": ["otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP"]}
  ],
  "custom": [
    {"type": "text", "label": "Region", "value": ["eu"]},
    {"type": "text", "label": "API token", "value": ["plain token"]},
    {"type": "secret", "label": "hidden", "value": ["hidden value"]},
    {"type": "securityQuestion", "label": "", "value": [{"question": "Pet?", "answer": "Rex"}]},
    {"type": "phone", "label": "", "value": []}
  ],
  "notes": "a note",
  "version": 3,
  "folder": {"uid": "f", "path": "/Work/Team"}
}'
card='{
  "record_uid": "card",
  "title": "Visa",
  "type": "bankCard",
  "fields": [
    {"type": "paymentCard", "value": [{"cardNumber": "4111111111111111", "cardExpirationDate": "05/2030", "cardSecurityCode": "123"}]},
    {"type": "text", "label": "cardholderName", "value": ["M E"]},
    {"type": "pinCode", "value": ["9876"]}
  ],
  "custom": [],
  "version": 3,
  "folder": {"uid": null, "path": "/"}
}'
old='{
  "record_uid": "old",
  "title": "Old",
  "record_type": "general",
  "login": "me",
  "password": "old password",
  "login_url": "https://old.example.com",
  "custom_fields": [{"name": "Recovery code", "value": "recover", "type": "text"}, {"name": "Color", "value": "red", "type": "text"}],
  "totp": "otpauth://totp/Old?secret=JBSWY3DPEHPK3PXP",
  "attachments": [{"id": "1", "name": "codes.txt", "size": 3}],
  "version": 2
}'

while read -r line; do
  case $line in
    "list --format json")
      enter || exit 1
      if [ -e "$dir/empty" ]; then echo '{"message": "No records are found"}'; continue; fi
      echo '[
  {"record_uid": "-mail", "type": "login", "title": "Mail", "description": "me @ https://mail.example.com/login?x=1", "shared": false},
  {"record_uid": "old", "type": "general", "title": "Old", "description": "https://old.example.com", "shared": false},
  {"record_uid": "card", "type": "bankCard", "title": "Visa", "description": "*1111", "shared": true}
]' ;;
    "@get --format json --unmask -- "*)
      enter || exit 1
      case ${line##* } in
        -mail) echo "$mail" ;;
        card) echo "$card" ;;
        old) echo "$old" ;;
        *) echo "get: Cannot find any object with UID: ${line##* }" >&2 ;;
      esac ;;
  esac
done
