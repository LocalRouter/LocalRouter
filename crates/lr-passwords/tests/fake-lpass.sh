#!/bin/sh
# Answers like `lpass`, the LastPass program, for the tests. The state is in
# files next to it: "code" (asks for one), "expired" (the session has ended),
# "slow" (signing in takes a moment).
dir=$(dirname "$0")
echo "$* agent=$LPASS_AGENT_DISABLE askpass=${LPASS_ASKPASS+set}" >> "$dir/calls"
home=$LPASS_HOME

ask() {
  [ -n "$2" ] && echo "$2" >&2
  echo "$1" >&2
  printf 'Master Password: ' >&2
  read -r answer || return 1
}
fail() {
  echo "Error: $1" >&2
  exit 1
}

case $1 in
  login)
    for email; do :; done
    problem=
    while :; do
      ask "Please enter the LastPass master password for <$email>." "$problem" || fail "Failed to enter correct password."
      if [ "$answer" != "the password" ]; then
        problem="Invalid password; please try again."
        continue
      fi
      [ -e "$dir/code" ] || break
      problem=
      while ask "Please enter your Google Authenticator Code for <$email>." "$problem"; do
        [ "$answer" = 123456 ] && { rm "$dir/code"; break 2; }
        problem="Invalid multifactor code; please try again."
      done
      problem="Aborted multifactor authentication."
    done
    rm -f "$dir/expired"
    [ -e "$dir/slow" ] && sleep 1
    echo "$email" > "$home/username"
    touch "$home/verify" "$home/iterations"
    echo "Success: Logged in as $email." ;;
  logout)
    rm -f "$home/username" "$home/verify" "$home/iterations" ;;
  show)
    [ -e "$home/verify" ] || fail "Could not find decryption key. Perhaps you need to login with \`lpass login\`."
    problem=
    while :; do
      ask "Please enter the LastPass master password for <me@example.com>." "$problem" || fail "Could not find decryption key. Perhaps you need to login with \`lpass login\`."
      [ "$answer" = "the password" ] && break
      problem="Incorrect master password; please try again."
    done
    [ -e "$dir/expired" ] && fail "Could not find session. Perhaps you need to login with \`lpass login\`."
    for id; do :; done
    mail='{"id":"101","name":"Mail","fullname":"Work\\Team/Mail","username":"me","password":"mail password","last_modified_gmt":"1","last_touch":"1","group":"Work\\Team","url":"https://mail.example.com/login?x=1","note":"a note"}'
    card='{"id":"102","name":"Visa","fullname":"Visa","username":"","password":"","group":"","share":"Shared-Us","url":"http://sn","note":"NoteType:Credit Card\nLanguage:en-US\nName on Card:M E\nNumber:4111111111111111\nSecurity Code:123\nExpiration Date:May,2030\nNotes:first: line\nsecond line"}'
    key='{"id":"103","name":"Server","fullname":"Server","username":"","password":"","group":"","url":"http://sn","note":"NoteType:SSH Key\nBit Strength:2048\nPassphrase:open it\nPrivate Key:-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\nAAAA\n-----END RSA PRIVATE KEY-----\nPublic Key:ssh-rsa BBBB\nHostname:server.example.com\nNotes:"}'
    note='{"id":"104","name":"Plain","fullname":"Plain","username":"","password":"","group":"","url":"http://sn","note":"only text"}'
    folder='{"id":"105","name":"","fullname":"Work\\","username":"","password":"","group":"Work","url":"http://group","note":""}'
    case $id in
      .) printf '%s\n' "[$mail,$card,$key,$note,$folder]" ;;
      101) ask "Please enter the LastPass master password for <me@example.com>." "" || fail "Could not authenticate for protected entry."
        printf '%s\n' "[$mail]" ;;
      102) printf '%s\n' "[$card]" ;;
      103) printf '%s\n' "[$key]" ;;
      *) fail "Could not find specified account(s)." ;;
    esac ;;
esac
