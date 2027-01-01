#!/bin/sh
# Answers like `pass-cli`, the Proton Pass program, for the tests. The state is
# in files next to it: "browser" (the user has signed in there), "expired"
# (the session has ended), "agent" (the token is one for agents), "no_plan".
dir=$(dirname "$0")
session=$PROTON_PASS_SESSION_DIR/session
echo "$* key=$PROTON_PASS_ENCRYPTION_KEY token=${PROTON_PASS_PERSONAL_ACCESS_TOKEN+set} $PROTON_PASS_KEY_PROVIDER $PROTON_PASS_DISABLE_TELEMETRY" >> "$dir/calls"

fail() {
  echo "Error: $1" >&2
  exit 1
}

case "$1 $2" in
  "logout --force") rm -f "$session"; echo "Successfully performed force logout"; exit ;;
  "logout ") rm -f "$session"; exit ;;
  "login ")
    [ -e "$session" ] && fail "Already authenticated"
    if [ -n "${PROTON_PASS_PERSONAL_ACCESS_TOKEN+set}" ]; then
      [ "$PROTON_PASS_PERSONAL_ACCESS_TOKEN" = "pst_right::key" ] || fail "This personal access token is invalid, expired or has been deleted."
      rm -f "$dir/expired"
      [ -e "$dir/slow" ] && sleep 1
      echo "$PROTON_PASS_ENCRYPTION_KEY" > "$session"
      echo "Successfully logged in as personal access token: test"
      exit
    fi
    printf '\nPlease open the following URL in your browser to complete authentication:\n'
    printf '\nhttps://account.proton.me/desktop/login?app=pass#abc\n\nWaiting for authentication to complete...\n'
    while ! [ -e "$dir/browser" ]; do sleep 0.05; done
    [ -e "$dir/no_plan" ] && { echo "CLI access is not included in your current plan" >&2; exit 1; }
    [ "$PROTON_PASS_EXTRA_PASSWORD" = wrong ] && fail "Error in extra password flow"
    echo "$PROTON_PASS_ENCRYPTION_KEY" > "$session"
    echo "Web authentication succeeded. Pulling your data, this may take a moment..."
    echo "Successfully logged in as me@proton.me"
    exit ;;
esac

[ -e "$session" ] || fail "This operation requires an authenticated client"
[ "$(cat "$session")" = "$PROTON_PASS_ENCRYPTION_KEY" ] || { rm "$session"; fail "wrong key"; }
[ -e "$dir/expired" ] && { echo "Your session has been invalidated and you have been logged out automatically." >&2; exit 1; }

mail='{"id":"item1==","share_id":"share1==","vault_id":"v1","state":"Active","flags":[],"folder_id":"f2","content":{"title":"Mail","note":"a note","item_uuid":"u","content":{"Login":{"email":"me@example.com","username":"","password":"mail password","urls":["https://mail.example.com/login?x=1","https://example.com"],"totp_uri":"otpauth://totp/Mail?secret=JBSWY3DPEHPK3PXP","passkeys":[{"key_id":"k"}]}},"extra_fields":[{"name":"Region","content":{"Text":"eu"}},{"name":"API token","content":{"Text":"plain token"}},{"name":"hidden","content":{"Hidden":"hidden value"}},{"name":"since","content":{"Timestamp":null}}]}}'
note='{"id":"item2","share_id":"share1==","vault_id":"v1","state":"Active","flags":[],"content":{"title":"Plain","note":"only text","item_uuid":"u","content":"Note","extra_fields":[]}}'
card='{"id":"item3","share_id":"share2","vault_id":"v2","state":"Active","flags":[],"content":{"title":"Visa","note":"","item_uuid":"u","content":{"CreditCard":{"cardholder_name":"M E","card_type":"Visa","number":"4111111111111111","verification_number":"123","expiration_date":"2030-05","pin":"9876"}},"extra_fields":[]}}'
key='{"id":"item4","share_id":"share2","vault_id":"v2","state":"Active","flags":[],"content":{"title":"Server","note":"","item_uuid":"u","content":{"SshKey":{"private_key":"PRIVATE","public_key":"ssh-rsa BBBB","sections":[{"section_name":"Login","section_fields":[{"name":"passphrase","content":{"Text":"open it"}},{"name":"host","content":{"Text":"server"}}]}]}},"extra_fields":[]}}'
folders='"folders":[{"folder_id":"f1","folder_name":"Work","parent_id":null},{"folder_id":"f2","folder_name":"Team","parent_id":"f1"}]'

case "$*" in
  "vault list"*) echo '{"vaults":[{"name":"Personal","vault_id":"v1","share_id":"share1=="},{"name":"Shared","vault_id":"v2","share_id":"share2"}]}' ;;
  "item list"*show-secrets*)
    [ -e "$dir/agent" ] && fail "--show-secrets is not allowed with an agent session"
    case "$*" in
      *share1*) echo "{\"items\":[$mail,$note],$folders}" ;;
      *) echo "{\"items\":[$card,$key],\"folders\":[]}" ;;
    esac ;;
  "item list --share-id=share1"*) echo "{\"items\":[{\"id\":\"item1==\",\"share_id\":\"share1==\",\"folder_id\":\"f2\",\"title\":\"Mail\",\"item_type\":\"login\"},{\"id\":\"item2\",\"share_id\":\"share1==\",\"title\":\"Plain\",\"item_type\":\"note\"}],$folders}" ;;
  "item list"*) echo '{"items":[{"id":"item3","share_id":"share2","title":"Visa","item_type":"credit_card"},{"id":"item4","share_id":"share2","title":"Server","item_type":"ssh_key"}],"folders":[]}' ;;
  "item create login --from-template=- --share-id=share1=="|"item create note --from-template=- --share-id=share1==") cat > "$dir/created"; echo "item5==" ;;
  "item delete --share-id=share1== --item-id=item1==") echo "$*" > "$dir/deleted" ;;
  "item view"*--item-id=item1==*) echo "{\"item\":$mail,\"attachments\":[{\"id\":\"a\",\"content\":{\"name\":\"codes.txt\"}}]}" ;;
  "item view"*--item-id=item2*) echo "{\"item\":$note,\"attachments\":[]}" ;;
  "item view"*--item-id=item3*) echo "{\"item\":$card,\"attachments\":[]}" ;;
  "item view"*--item-id=item4*) echo "{\"item\":$key,\"attachments\":[]}" ;;
  *) fail "Item not found" ;;
esac
