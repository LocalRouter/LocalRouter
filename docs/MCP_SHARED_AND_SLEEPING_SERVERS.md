# MCP servers that are shared or sleep

By default, LocalRouter starts a copy of a stdio MCP server for every client
session, and opens a connection to an HTTP one. This keeps clients apart, and
costs memory when many are open. Two settings of each server change this. They
are under **MCPs → the server → Settings**, and off by default.

## One copy for all clients

All clients use one process, or one connection. Turn it on for servers that
keep nothing per client, such as most that only call a web service.

Leave it off for a server that remembers things for its client, for example an
open browser or a chosen project: clients would see and change each other's.
With a shared server:

- The server cannot ask a client for input or for a model's answer.
- It does not learn the folder that a client works in. It starts in the working
  directory of its settings.

It stops five minutes after the last client left.

## Sleep until used

LocalRouter starts the server once, reads its tools, resources and prompts, and
stops it. Clients see them as usual. The server starts when a client uses one,
and stops after the time you choose without use: five minutes at first, up to a
day.

- A running tool, a subscription to a resource and an open event stream keep it
  awake. A client that lists the tools does not.
- What the server keeps in memory is lost when it stops. Choose a longer time,
  or no sleep, for one that starts something that has to go on.
- After an update of the server, its new tools appear the next time it starts,
  at the latest a day later.

You can use both settings together: one copy for everyone, and only while it is
used.

In `settings.yaml`:

```yaml
mcp_servers:
  - name: Example
    share_connection: true
    sleep_after_minutes: 5
```
