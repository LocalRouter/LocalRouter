# Phone: connections that stay up, status notifications, on/off switches

Date: 2026-12-25. Android only; iOS suspends an app that is not on screen.

## Asked for

1. Approvals of another server reach the phone as notifications with quick
   actions, also while the app is closed.
2. A permanent notification per connected server with the status of everything
   on it, which also says when something is down.
3. Turn off the built-in server, and turn off other connections.

## Design

**On/off per server.** `servers-off/<id>` in the app's files folder marks a
server as off (`builtin` for the built-in one). Files, because three processes
read and change them. Replaces the `server-stopped` file. `ServerEntry.enabled`
shows it; command `set_server_enabled`. An off server is neither run nor
connected to: the app shows the state `off` with a button to turn it on, and
switching to one turns it on.

**`WatchService`** (process `:watch`, foreground service) runs
`localrouter::watch`: one connection per server that is on, whichever the app
controls. It ends when none is on. Starts with the app, after a restart of the
phone and after an update of the app; so does the built-in server when it is on.

- Status: `get_health_cache`, then `health-status-changed`.
- Approvals: `list_pending_approvals`, then `approval-requested`,
  `approval-closed`, `firewall-approval-ended`. Details from the `get_*_details`
  commands.
- Rust decides what notifications say and which actions they have; Kotlin shows
  them. One JSON message per notification crosses the border.
- Reconnects after 2 s up to 2 min, at once when the network changes or the
  screen turns on.

**Event stream.** New query parameters: `only` (names of events) and `heartbeat`
(seconds, 15–300), so a phone gets only what it shows and sleeps longer. Older
servers ignore them, which works too.

**Notifications.** There are three channels, so each can be set on its own.

- `status`, low importance: the permanent notification Android demands of a
  foreground service, one for each server, with the action "Turn off". It says
  only whether there is a connection, so it can be minimized. Swiped away it
  returns when the app is opened or switches servers.
- `problems`, default importance: one for each server while something is down,
  the gateway stopped, or the server was away for a minute (`ProblemCard`). It
  alerts again only for a new problem, and goes away when all are solved. Swiped
  problems stay away until they are solved. An outage says nothing while the
  phone itself is offline. What only answers slowly is left to the first one.
- `approval-requests`, high importance, with vibration.

A request that is swiped away is not
answered and gets no other notification; it expires on its own. Its details are hidden on
the lock screen, "Allow" needs the phone unlocked. All types of approvals have
one, notices included. Tapping opens the app on that server with the existing
dialog of that request in front, for everything else (edit, always, reveal).

**Icons.** Each type has the icon and color of its dialog (`lookOf` in
`WatchService.kt`); a test checks that no type lacks one. The large icon repeats
it, because phones can show the app's icon in place of the small one. A server
with a problem, or one that is down, has its own icon too.

**Updates take turns.** The system drops changes of a notification that come
faster than about five a second, the last one too, which left a wrong status.

**One definition.** `src/constants/approval-types.json` has the title and the main
actions of each type. The dialogs and the notifications both read it.

## Steps

- [x] `events` parameters in lr-core and lr-control
- [x] On/off in `ServerStore`, `Backend`, commands, types, demo
- [x] `watch` module with tests
- [x] `WatchService`, notifications, receivers, JNI
- [x] UI: switches, off state, menu
- [x] docs/MOBILE.md, docs/REMOTE_SERVER.md
- [x] Plan review, test coverage review, bug hunt
- [x] Try it on the phone (notifications, icons, swipes, taps that open the dialog; the buttons
  were not pressed there)
- [x] Commit and push

**Catching up.** Android freezes the app soon after it leaves the screen, and its
connection dies unnoticed. When the app returns to the screen, or the phone
changes its network, `Backend::renew` replaces the connection without showing it
as lost. The first event of the new one makes every view load its data again
(`RELOAD_EVENTS`; `events-missed` is for lists built from single events).
