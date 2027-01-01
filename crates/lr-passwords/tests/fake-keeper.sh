#!/bin/sh
# Answers like `keeper`, Keeper Commander, for the tests. The state is in files
# next to it: "empty" (no records), "broken" (one of them cannot be read),
# "persistent" (it signs in without a password, unless told not to).
dir=$(dirname "$0")
echo "$*" >> "$dir/calls"

headless() {
  echo "Persistent login is not working in this non-interactive environment (possibly due to an IP/location change)." >&2
}

right="the  'right' password"
if [ "$2 $3 $4" = "--new-login --skip-scan shell" ]; then
  echo "Keeper Commander"
  if [ "$KEEPER_PASSWORD" = "$right" ]; then
    echo "Successfully authenticated with Master Password" >&2
  else
    headless
  fi
  exit
fi

signed_in=
# Commander signs in by itself before a command that needs it.
enter() {
  [ -n "$signed_in" ] || [ -e "$dir/persistent" ] && return
  [ "$KEEPER_PASSWORD" = "$right" ] || { headless; return 1; }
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
        card) [ -e "$dir/broken" ] && echo "get: something is wrong" >&2 || echo "$card" ;;
        old) echo "$old" ;;
        *) echo "get: Cannot find any object with UID: ${line##* }" >&2 ;;
      esac ;;
  esac
done
