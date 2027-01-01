#!/bin/sh
# Answers like `op`, the 1Password program, for the tests. The state is in
# files next to it: "accounts" (how many the app has), "refuses", "signed_out".
dir=$(dirname "$0")
echo "$* token=${OP_SERVICE_ACCOUNT_TOKEN:+set} app=$OP_BIOMETRIC_UNLOCK_ENABLED" >> "$dir/calls"

fail() {
  echo "[ERROR] 2027/01/01 00:53:26 $1" >&2
  exit 1
}

accounts=$(cat "$dir/accounts" 2>/dev/null || echo 1)
case "$1 $2" in
  "account list")
    one='{"url":"my.1password.com","email":"me@example.com","user_uuid":"USER1","account_uuid":"ACCOUNT1"}'
    two='{"url":"team.1password.com","email":"me@work.example","user_uuid":"USER2","account_uuid":"ACCOUNT2"}'
    case $accounts in
      0) echo "[]" ;;
      1) echo "[$one]" ;;
      *) echo "[$one,$two]" ;;
    esac
    exit ;;
esac

if [ -n "$OP_SERVICE_ACCOUNT_TOKEN" ]; then
  [ "$OP_SERVICE_ACCOUNT_TOKEN" = "ops_right" ] || fail "failed to DecodeSACredentials: invalid character"
else
  [ "$accounts" = 0 ] && { echo "No accounts configured for use with 1Password CLI." >&2; exit 1; }
  [ -e "$dir/refuses" ] && fail "authorization prompt dismissed, please try again"
  [ -e "$dir/signed_out" ] && [ "$1" != vault ] && fail "account is not signed in"
fi

mail='{"id":"item1","title":"Mail","version":3,"vault":{"id":"vault1","name":"Private"},"category":"LOGIN","additional_information":"me","urls":[{"label":"website","primary":true,"href":"https://mail.example.com/login?x=1"}]'
card='{"id":"item2","title":"Visa","vault":{"id":"vault2","name":"Shared"},"category":"CREDIT_CARD","additional_information":"4111 **** 1111"'
mail_fields='"fields":[
  {"id":"username","type":"STRING","purpose":"USERNAME","label":"username","value":"me"},
  {"id":"password","type":"CONCEALED","purpose":"PASSWORD","label":"password","value":"mail password","password_details":{"strength":"GOOD","history":["older password"]}},
  {"id":"notesPlain","type":"STRING","purpose":"NOTES","label":"notesPlain","value":"a note"},
  {"id":"x1","section":{"id":"s1","label":"Extra"},"type":"STRING","label":"Region","value":"eu"},
  {"id":"x2","section":{"id":"s1","label":"Extra"},"type":"STRING","label":"API token","value":"plain token"},
  {"id":"x3","type":"CONCEALED","label":"hidden","value":"hidden value"},
  {"id":"x4","type":"CONCEALED","label":"empty"},
  {"id":"TOTP_1","type":"OTP","label":"one-time password","value":"otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP","totp":"123456"}],
  "files":[{"id":"f1","name":"codes.txt","size":3}]}'
card_fields='"fields":[
  {"id":"cardholder","type":"STRING","label":"cardholder name","value":"M E"},
  {"id":"ccnum","type":"CREDIT_CARD_NUMBER","label":"number","value":"4111111111111111"},
  {"id":"cvv","type":"CONCEALED","label":"verification number","value":"123"},
  {"id":"phone","type":"PHONE","label":"phone number","value":"555"}]}'

case "$1 $2 $3" in
  "vault list "*) echo '[{"id":"vault1","name":"Private"}]' ;;
  "signout "*) touch "$dir/signed_out" ;;
  "item list "*) echo "[$mail},$card}]" ;;
  "item create -") cat > "$dir/created"; echo '{"id":"item3","title":"New","vault":{"id":"vault1","name":"Private"},"category":"LOGIN"}' ;;
  "item delete item1") echo "$*" > "$dir/deleted" ;;
  "item get item1") echo "$mail,$mail_fields" ;;
  "item get item2") echo "$card,$card_fields" ;;
  "item get -") cat > "$dir/asked"; echo "$mail,$mail_fields"; echo "$card,$card_fields" ;;
  "item get "*) fail "\"$3\" isn't an item in the \"vault1\" vault. Specify the item with its UUID, name, or domain." ;;
  *) fail "unknown command" ;;
esac
