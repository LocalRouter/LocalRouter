# MCP servers: one shared connection, and sleep until used

Every client session starts its own process (stdio) or opens its own connection
(HTTP) for each MCP server. Nine sessions with five servers are 45 programs,
most of them idle. Two settings per MCP server change this. Both are off by
default.

| Setting | Config | Effect |
|---|---|---|
| Share one connection | `share_connection: true` | All clients use one process or connection. For servers that keep nothing per client |
| Sleep until used | `sleep_after_minutes: 5` | The server starts once to read its tools, stops, and starts again when a tool is used. It stops after this many minutes without use |

They work together: one process for everyone, and only while it is used.

## How

`crates/lr-mcp/src/transport/pool.rs`. A session still gets an
`Arc<dyn Transport>` from the manager; for these servers it is a *lease* on an
*upstream*. The gateway does not know the difference.

- **Catalog**, one per server: the answer to the handshake and the lists
  (tools, resources, resource templates, prompts, events). Filled by the first
  start, which the health check does when LocalRouter starts.
- **Upstream**: at most one running process or connection, started on demand.
  It does the handshake itself. One per server when shared, else one per
  session.
- **Lease**: what a session holds.

Sleep:

- Handshake, lists and `ping` are answered from the catalog. Everything else
  starts the server and waits for it.
- A running request, an open event stream, a resource subscription and a Push
  Relay connection keep it awake. Listing tools does not.
- After each start the lists are read again. Clients are told when they
  changed, for example after an update of the server.
- The health check does not start a server that sleeps, unless its last start
  failed or was more than a day ago.

Sharing:

- Cancellations and progress reach only the request they belong to. Other
  notifications go to all clients.
- The server is told that the client has no sampling, elicitation or roots: it
  could not say which client it asks.
- The directory of a client is not used. The configured one is.
- A server that hangs or failed is replaced for new requests. Requests still
  running on the old one may finish.
- Without sleep, it closes five minutes after the last client left.

Changed settings, credentials or sign-ins start a new upstream, as they start
new connections today.

## Steps

1. [x] Config fields, update command, server info
2. [x] Pool, lease, catalog; manager and Push Relay use it
3. [x] Health check
4. [x] UI in the server's settings, types, demo, docs
5. [x] Tests: number of processes, waking, sleeping, refresh, cancellation and
       progress between clients, broken server, changed settings
6. [x] Plan review, test coverage review, bug hunt
7. [x] Commit and push
