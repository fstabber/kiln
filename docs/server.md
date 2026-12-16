# Kiln Server

Kiln Server is a headless Kiln that you run on a machine of your own, such as a
home server or a VM. Projects, worktrees, and threads live on the server, and the
agents run there. A turn keeps running while the devices that started it are
closed, asleep, or offline, and a device that reconnects finds the transcript and
any requests waiting for an answer.

Devices connect to the server directly over HTTPS, usually through a private
network or VPN such as WireGuard or Tailscale. Kiln Server needs no account and
contacts no service run by the Kiln project. Agents still send your prompts and
the context they read to their model providers, as they do on the desktop.

> [!NOTE]
> Kiln Server and the desktop connection are alpha. The [HTTP API](#http-api)
> also supports server features that are still being added to the desktop view.

## Requirements

- Linux on x86_64 or aarch64 with glibc 2.35 or later (Ubuntu 22.04, Debian 12,
  Fedora 36 or newer), or Nix.
- The command-line tool for at least one agent, installed and signed in for the
  account the server runs as: `claude` for Claude Code, `codex` for Codex, or
  `opencode` for OpenCode, or `agy` for Antigravity. Antigravity uses the server
  account’s own CLI sign-in and the [same ACP configuration as the desktop](../README.md#installing).
- Git, for worktrees.
- Optionally, Chromium or Google Chrome, to render previews of the
  visualizations agents publish.
- A network path from your devices to the server, such as a VPN.

## Installing

Download `kiln-server-<version>-linux-<arch>.tar.gz` from
[Releases](https://github.com/fstabber/kiln/releases), check it against
`SHA256SUMS` (see [installing and updating](releases.md)), and install the binary:

```sh
tar -xzf kiln-server-*-linux-$(uname -m).tar.gz
cd kiln-server-*/
sudo install -m755 kiln-server /usr/local/bin/kiln-server
```

With Nix, the flake provides `packages.<system>.kiln-server`. The overlay
provides `pkgs.kiln-server`.

### Run as a user service

Install and sign in to a provider CLI as the Linux account that will run Kiln.
Then initialize the server and install the systemd user unit as that account:

```sh
kiln-server init
kiln-server doctor --dry-run
kiln-server service install
kiln-server service status
journalctl --user -u kiln-server -f
```

The service installer attempts to enable systemd lingering for that account.
If it reports lingering is off, enable it with `sudo loginctl enable-linger USER`
so the service starts at boot and survives logout. Use `service restart` after
editing the configuration and `service uninstall` to remove the user unit.
`service protect` lowers the server's OOM score while agents start with the
normal score. Use `service protect --undo` to reverse it.

For a separate system account, install the tarball's `kiln-server.service` in
`/etc/systemd/system`. The unit expects a user and group named `kiln`, home
`/var/lib/kiln`, and data directory `/var/lib/kiln/server`. Install and sign in
to the provider CLIs as that account, then run:

```sh
sudo -u kiln -H kiln-server --data-dir /var/lib/kiln/server init
sudo systemctl daemon-reload
sudo systemctl enable --now kiln-server
```

Use the same account and data directory for administration commands such as
`pair`. The server runs as a non-root account.

### Run with Nix

Import `kiln.nixosModules.kiln-server` into NixOS or
`kiln.homeManagerModules.kiln-server` into a Linux Home Manager configuration.
For example:

```nix
services.kiln-server = {
  enable = true;
  tailscale = true;
  packages = [ pkgs.git ];
  settings.require_approval = true;
};
```

Add your provider CLI to `packages` or otherwise make it available on the
service's `PATH`. NixOS uses the `kiln` account by default. Home Manager uses
your account and needs systemd lingering for boot without login. The module
writes `config.toml` from its options. Set `environmentFile` to the absolute
path of a runtime file outside the Nix store if the service needs credentials.
Chromium is included by default. Configure `browser = false` to leave it out.

## Reaching the server

Kiln listens on `127.0.0.1:7443` by default. Enable LAN or Tailscale in
`config.toml` or at initialization. The `serve --lan` and `serve --tailscale`
flags apply to that invocation. Save the settings in the config so `pair`
and `status --json` see the same route plan.

| Setting | Meaning |
| --- | --- |
| `listen` | Bind address and port. Use `--listen` at initialization for a specific VPN or other interface. |
| `lan` | Listen on all IPv4 interfaces and advertise discovered local IPv4 addresses. Use your firewall to limit who can reach the listener. |
| `tailscale` | Adds the node's Tailscale name and listens on its Tailscale addresses. |
| `routes` | Additional HTTPS addresses, in the order listed. Use it for an existing VPN, port forward, or public endpoint. The addresses must already reach the server. |
| `route_order` | Optional preference by kind. For example, `["tailscale", "lan"]` puts Tailscale first, then LAN, then the remaining routes. |
| `tls.cert`, `tls.key` | The default PEM certificate chain and key. Relative paths are resolved inside the data directory. |
| `require_approval` | New devices must be approved before using their credential. |
| `resume_after_restart` | Continue eligible interrupted turns. Defaults to true. |
| `preview_browser`, `browser_sandbox` | Override the Chromium executable or its sandbox setting. |
| `secrets.op_account`, `secrets.references` | Choose a 1Password account and the references devices may supply. |

### How multiple routes work

One server can have several addresses. For example, a laptop can reach it over
`https://192.168.1.20:7443` at home and over
`https://box.example.ts.net:7443` away from home. Both addresses lead to the
same threads and accept the same device credential. The server lists local
network addresses first, then its Tailscale name, then configured routes,
then loopback if available. It includes these routes in pairing responses,
authenticated health and state responses, and `status --json`.

Switching is a client decision. A client can try a reachable route, validate
its certificate before sending credentials, and reconnect with the same event
cursor if the connection drops. If the event API asks it to resync, it fetches
a fresh state snapshot. Today API clients can switch URLs themselves.
Automatic route probing, reordering and failover require desktop client support.

### Certificates and tunnels

`init` generates a certificate and shows its SHA-256 fingerprint. Use
`--host HOST` for each DNS name or IP you want the generated certificate to
cover. For a self-signed certificate, verify the fingerprint out of band and
pin the leaf in a client that supports pinning. With curl, copy the verified
certificate and use an address listed in it:

```sh
curl --cacert cert.pem https://localhost:7443/v1/health
```

For automatic Tailscale certificates, enable MagicDNS and HTTPS certificates
on the tailnet, then use `kiln-server init --tailscale` for a new server or set
`tailscale = true`. The account running Kiln needs permission to run
`tailscale cert`. Issuance records the node's name in public Certificate
Transparency logs. Kiln checks for renewal twice a day when initial issuance
succeeds and uses the refreshed certificate for new connections. The default
certificate remains available for other routes.

An SSH local forward is useful when the host only listens on loopback.
With the default port and certificate, run this on the client and use
`https://localhost:7443` while the tunnel is open:

```sh
ssh -N -L 127.0.0.1:7443:127.0.0.1:7443 user@server
```

Kiln uses direct HTTPS. For setup errors, check the bind address, firewall,
name and certificate trust with `kiln-server doctor --dry-run` and
`kiln-server status --json`. Use `doctor --fix` to apply the available repairs.

## Connect from Kiln desktop

Open **Settings → Environments** and enter the server's HTTPS address and
the code from `kiln-server pair`. For a self-signed certificate, use
**Choose…** to select a copy of the server's verified `cert.pem`.
The address must match a name or IP in the certificate. If extra device
approval is enabled, approve the code the desktop shows on the server.

After pairing, the sidebar lists server and local threads together in order of
activity. Each server thread shows its project and server name. Select any
thread to open it. To add a folder on the server or start a thread there,
open the sidebar’s **New thread** menu and use the controls under the server
name. You can follow, message, stop, or resume server threads from the desktop.
Approval requests and agent questions appear above the composer. If another
device answers first, the desktop says so and shows the current requests.
**Changes** shows the checkout's uncommitted changes on the server. When an
agent asks for a secret, a device with the `secrets:write` scope can type it
into a masked field or name an allowed 1Password reference. The value goes to
a private file on the server, not into the thread.
The desktop remembers one paired server in its own data directory.
**Forget device** in **Settings → Environments** removes the saved connection. Use the server's
session controls to revoke the credential on the host.

## Pairing devices

`kiln-server pair` (also `auth pairing create`) prints a one-time code, a
`kiln://pair` link with the server routes and fingerprint, and a terminal QR
code. Use `--no-qr` for plain output. Each code works once for ten minutes and
can be exchanged at `POST /v1/pair`. Treat the link and QR like the code.

```sh
kiln-server pair --scope threads:read
kiln-server auth session list
kiln-server auth session issue --name "Status display" --scope threads:read
kiln-server auth session revoke DEVICE_ID
```

A session expires after 30 days of inactivity. Revocation also takes effect
on the device's next request, while its running work and other sessions continue.
A pairing code grants all scopes by default. Use repeated `--scope` flags or
a comma-separated list to restrict access.

| Scope | Allows |
| --- | --- |
| `threads:read` | Read state, transcripts, changes and command output. |
| `threads:write` | Start and control threads, send prompts and answer agent approvals. |
| `projects:write` | Register project directories and configure project commands. |
| `commands:run` | Trust, run and stop project commands. |
| `secrets:write` | Answer secret requests. |
| `devices:manage` | Issue pairing codes within the device's own scopes, approve devices, list sessions and revoke access. |

With `require_approval = true`, the device displays a code that must be
approved within ten minutes using `kiln-server auth approve CODE` or
`POST /v1/devices/approve` from an authorized device. To refuse it, revoke the
pending device ID or let the request expire.

## Projects, threads, and turns

A project is a folder on the server, usually a Git repository cloned as the
`kiln` account, for example under `/var/lib/kiln/projects`. Agents work in the
project folder or in a new worktree for the thread. Kiln Server keeps worktrees
in its data folder. Set up the account's Git credentials if agents need to push.

Threads start in the **Manual** permission mode unless the device asks for
another mode. In Manual mode, the agent asks before acting. Requests wait on the
server until a device answers them. When several devices answer the same
request, the first answer counts and the others are refused. Messages sent while
a turn runs are queued and sent when it ends.

A message that starts with `/goal` sets, pauses, resumes or clears the thread's
goal in the agent's own goal feature, as it does on the desktop. `/goal` alone
adds the current goal to the transcript. Claude cannot pause a goal; clear it
instead. A device can also have the agent rename a thread, or start a **side
chat**: a thread of its own that continues from the conversation as it is now,
with the same agent and checkout. Side chats are marked with the thread they
came from.

After a restart, eligible interrupted turns continue automatically. Threads
waiting for approval, an answer, or a secret pause for you. Kiln also pauses
a turn after three consecutive crash recoveries. Set `resume_after_restart =
false` to pause all interrupted turns. The transcript records what happened
and Paused threads can be resumed from the API.

### Project commands and setup

A checkout's `.kiln/commands.json` and the commands a device saves for the
project work as they do on the desktop (see [project actions](project-commands.md)).
Before any command runs, a device must trust that exact definition. If the
definition or where it comes from changes, it must be trusted again.

When a thread gets a new worktree, the server runs the project's setup command
there. With **Wait**, the thread's first request is held until setup succeeds.
If setup is not trusted yet or fails, the thread says so and keeps the request.
Trust the command or fix the problem, then resume the thread to run setup again
and send the request. With **Background**, the agent starts while setup runs.
Devices can also run, stop and read the output of any trusted command.

### Visualization previews

Install Chromium or Chrome on the server and run `kiln-server browser setup`
as the service account. It checks the browser, fonts and sandbox and tries
an offscreen render. Set `preview_browser` if Chromium is outside `PATH`.
The sandbox defaults to on. Use `browser_sandbox = false` only if you accept
running agent-provided HTML without Chromium's sandbox on that host.

Published visualizations are stored as HTML with light and dark PNG previews.
Render jobs use a temporary browser profile and a content policy that blocks
external resource loads. Without a working browser, the attachment keeps the
HTML and reports the preview error.

### 1Password and private secret requests

Install the `op` CLI for the service account. For headless sign-in, supply
`OP_SERVICE_ACCOUNT_TOKEN` or both `OP_CONNECT_HOST` and `OP_CONNECT_TOKEN`
in the service environment. The data directory's private `service.env`
accepts literal `NAME=value` entries. For example:

```dotenv
ANTHROPIC_API_KEY=op://Kiln/Claude/credential
```

The server resolves environment references when it starts and provides the
values to its child processes. For a one-off agent request, a device can
supply a literal value privately or choose an allowed reference. Configure
individual references or prefixes ending in `/`:

```toml
[secrets]
references = ["op://Kiln/Stripe/test key"]
```

Claude Code and Codex can request a secret. The server resolves an approved
reference when the device answers. The tool returns a private file path rather
than placing the value in the transcript. Files can be reused by the same
thread for up to 24 hours. An agent that reads or prints the file can expose
its contents, so give each agent account only the credentials it needs.

## Data and upgrades

The data folder, `/var/lib/kiln/server` in these examples, contains:

| Path | Contents |
| --- | --- |
| `config.toml` | Configuration |
| `service.env` | Literal environment variables and 1Password references |
| `secrets/` | Temporary private files for agent secret requests |
| `tls/` | Certificate and private key |
| `state.json` | Projects, threads, and transcripts |
| `devices.json` | Paired devices; credentials are stored only as hashes |
| `pairing-codes.json` | Unused pairing codes, as hashes |
| `worktrees/` | Worktrees made for threads |

Only the server's account can read these files. To back up the server, copy the
data folder and the project folders while the service is stopped.

For a standalone Linux binary, use `kiln-server update` to fetch the latest
release for the current channel. Pass a version to pin the update,
`--channel stable` or `--channel prerelease` to change channel, and
`--allow-downgrade` when intentionally going back. The updater verifies the
signed checksum list before replacing the binary. It runs only on request.
Restart the service after installing the new binary.

For a Nix installation, update the flake input and rebuild or upgrade the
profile. Restart the service if your configuration manager does not restart
it for you. Read the release notes before upgrading. An alpha release may
change the data format.

## HTTP API

The API is JSON over HTTPS under `/v1`. Every request except `health` and `pair`
carries `Authorization: Bearer <token>`. Errors return
`{"code": "...", "message": "..."}`, where the message says what to do.

| Request | Does |
| --- | --- |
| `GET /v1/health` | The server's name and version; paired devices also get routes and the fingerprint |
| `POST /v1/pair` `{"code", "device_name"}` | Exchange a pairing code for `{"device", "token", "server"}` |
| `GET /v1/state` | Snapshot: projects, thread summaries, agents found, `epoch` and `seq` |
| `GET /v1/events?epoch=E&after=N&wait=S` | Changes after `N`, waiting up to `S` seconds (at most 30) for one |
| `POST /v1/pairing` `{"scopes": [...]}` | Create a pairing code and link |
| `POST /v1/devices/approve` `{"code": "..."}` | Approve a pending device |
| `GET /v1/devices`, `DELETE /v1/devices/<id>` | List or revoke devices |
| `POST /v1/projects` `{"dir"}` | Add a folder on the server as a project |
| `POST /v1/threads` `{"project", "agent", "checkout", "request_id"}` | New thread; `agent` is `Claude`, `Codex`, `OpenCode` or `Antigravity`, and `checkout` is `project` or `worktree` |
| `GET /v1/threads/<id>` | The thread with its transcript, waiting requests, and the reply being written |
| `POST /v1/threads/<id>/messages` `{"text", "attachments", "request_id"}` | Send a message. The response is `{"sent": "started"}`, or `"queued"` behind the running turn |
| `POST /v1/threads/<id>/approvals/<n>` `{"decision"}` or `{"answers"}` | Answer a request with `allow`, `always` or `deny`, or answer its questions. `409` if it was already answered |
| `POST /v1/threads/<id>/stop` | Stop the running turn |
| `POST /v1/threads/<id>/resume` | Resume a stopped, failed or interrupted turn |
| `POST /v1/threads/<id>/goal` `{"action": "set", "text"}` | Set the goal, or `{"action": "pause"}`, `"resume"` or `"clear"` |
| `POST /v1/threads/<id>/secrets/<name>` | Answer with `{"answer":"value","value":"…"}`, `{"answer":"reference","reference":"op://…"}` or `{"answer":"decline"}` |
| `POST /v1/threads/<id>/retitle` | Have the agent name the thread again |
| `POST /v1/threads/<id>/side_chats` | Start a side chat; returns the new thread |
| `GET /v1/threads/<id>/commands` | The project commands for the thread's checkout, with `approval`, `trusted` and their last run |
| `POST /v1/threads/<id>/commands/<name>/trust` `{"approval"}` | Trust that exact definition; `409` if it changed |
| `POST /v1/threads/<id>/commands/<name>/run`, `.../stop` | Run or stop a trusted command in the thread's checkout |
| `GET /v1/threads/<id>/commands/<name>/output` | Whether it runs or succeeded, and the end of its output |
| `PUT /v1/projects/commands` `{"dir", "config"}` | Replace the commands saved for a project, in the format of `.kiln/commands.json` |

Following changes:

1. Take a snapshot with `GET /v1/state`, or `GET /v1/threads/<id>`. Note its
   `epoch` and `seq`.
2. Ask for `GET /v1/events?epoch=<epoch>&after=<seq>`. Each event has the next
   `seq` and a `type`: `project`, `thread`, `thread_removed`, `message`,
   `message_changed`, `text`, `approvals`, `background`, `secrets` or `command`. Continue from the
   batch's `seq`.
3. If a batch has `"resync": true`, take a new snapshot. This happens when the
   server restarted or the device fell too far behind.

Each change after a snapshot arrives exactly once, in order. `request_id` is a
value the device picks. If a request is retried with the same `request_id`
within a day, the server returns the first result. This means a dropped
connection never starts a second turn or creates a second thread.

### Checking with two devices

You can check the setup with `curl` and `jq` on two devices. Each device pairs
with its own code:

```sh
server=https://server.example.ts.net:7443
pair() { curl -s --cacert cert.pem "$server/v1/pair" \
  -d "{\"code\":\"$1\",\"device_name\":\"$2\"}" | jq -r .token; }
api() { curl -s --cacert cert.pem -H "Authorization: Bearer $token" "$@"; }

token=$(pair 7KQ4M-XW2PD laptop)
api "$server/v1/projects" -d '{"dir":"/var/lib/kiln/projects/app"}'
api "$server/v1/threads" -d '{"project":"/var/lib/kiln/projects/app","agent":"Claude","request_id":"t1"}'
api "$server/v1/threads/1/messages" -d '{"text":"Run the tests","request_id":"m1"}'
```

On the second device, pair with another code and follow the same thread:

```sh
token=$(pair W3RT9-NB6KE desktop)
api "$server/v1/threads/1" | jq '.thread.status, .approvals'
api "$server/v1/threads/1/approvals/1" -d '{"decision":"allow"}'
```

Close the first device, or revoke it with `kiln-server auth session revoke DEVICE_ID`. The turn keeps
running, and the second device still sees it.
