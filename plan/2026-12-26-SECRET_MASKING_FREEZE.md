# All requests stand still while secrets are masked

After the update to 0.0.212 no request was answered for 65 seconds.

## Cause

Redacting known secrets held one lock, shared by all clients, while it went
through the whole request, on the threads that serve everything. Under the lock:

- The content was searched once for each secret: 4.2 s for 4 MB and 173 secrets,
  and 2.2 s more for the copy in the monitor.
- The index and the record of the client were written to the keychain, three
  times per request, although nothing had changed. macOS rewrites the whole
  keychain file each time: 137 GB in 13 hours, by its own report.

After a restart all apps send their conversations again at once. A test with
eight of them (4 MB each, storage as slow as a measured keychain of the same
size) took 55 s, and a small request of another client waited up to 35 s.

## Changes

- `Finder` (`crates/lr-secret-scanner/src/placeholders.rs`) looks for all secrets
  in one pass.
- The lock is held to read and change records, not while masking, restoring or
  copying to the monitor. What was purged meanwhile stays purged.
- A request writes only what is new. The last activity is recorded every ten
  minutes; it counts for an expiry of fourteen days.
- Which response used which secrets is no longer recorded for the map of a client:
  nothing read it, and it grew with each response. Existing records are removed.
- `ResilientSecretStorage` reads each record once and then knows it. No other
  process writes them while the server runs.
- The decoder (`encoding.rs`) skips to the next character that matters. It and the
  search are optimized for speed in release builds; the rest stays small.

## Result

The same test: 0.75 s for all, 0.5 s at most for the small request (it includes
the first write of each client). 4 MB are masked in 0.18 s, the copy for the
monitor takes 0.01 s, and a request that changes nothing writes nothing.

## Not covered

The tests compare the search with looking for one secret after the other, count
the writes, and purge during a request. The times come from a program that was
not kept. The effect on the real installation shows after the next release.
