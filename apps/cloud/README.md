# apps/cloud

The Pons cloud tier (#15): an always-on Pons host. It is `ponsd` serving
the same remote API as any daemon (`/v1/rpc`, `/v1/op/*`, `/v1/events`), plus
git over HTTP (`/v1/git/<repo>`), packaged as a Docker image with
`tailscale` and `cloudflared` inside, so the machine opens no ports. Your laptop's Pons
connects to it (`pons cloud connect`, or Settings › Cloud host in the app),
clones repos from it, and lands back to it: the host is the source of
truth, and local repos are caches of it. The phone app talks to it like any
daemon (`remoteClient(url, token, { headers })`).

Two network modes (one machine, volume at `/data`, in both):

```
tailscale (default, no domain):
laptop / phone --tailnet (WireGuard)--> tailscaled: tailscale serve :7878 --> 127.0.0.1:7878 (ponsd)

cloudflare (needs a domain on Cloudflare):
laptop / phone --HTTPS--> Cloudflare (Access) --tunnel--> cloudflared --> 127.0.0.1:7878 (ponsd)
```

The mode is `PONS_NETWORK` (`tailscale` or `cloudflare`) when set;
otherwise `tailscale` when `TS_AUTHKEY` is set or the volume already holds
a tailnet identity (`/data/tailscale/tailscaled.state`), else `cloudflare`.

**Tailscale mode, how and why.** `tailscaled` runs with
`--tun=userspace-networking` as the unprivileged `pons` user, so the image
needs no `/dev/net/tun`, no `NET_ADMIN` and no root, and behaves the same on
Fly and plain Docker. Userspace networking gives the machine no local
tailnet address, so `ponsd` can't bind one (#107's `--tailscale` mode needs
a real interface). Instead `ponsd` stays on `127.0.0.1:7878` and
`tailscale serve --tcp=7878 tcp://127.0.0.1:7878` forwards the tailnet port
to it. Who gets in: only devices on your tailnet that the tailnet policy
lets reach `pons-cloud` port 7878 (WireGuard authenticates and encrypts
them, so plain `http://` is fine), and every request still needs a device
token. Nothing listens on a public address.

Files:

- `Dockerfile`: multi-stage build (Rust → Debian slim), non-root user `pons`,
  `/data` volume (repos in `/data/repos`, Pons state in `/data/.pons`),
  health check on `GET /v1/health`. `--build-arg WITH_AGENTS=1` adds Node.js
  and the Claude Code and Codex CLIs.
- `entrypoint.sh`: configures everything from environment variables (below),
  then runs `ponsd` and `tailscaled` or `cloudflared`; if any of them exits,
  the container exits and the platform restarts it. A setup error (say, no
  `TS_AUTHKEY` on a host that hasn't joined yet) is one `ERROR:` line in the
  log, followed by a 30 second pause before the exit, so a restart loop is
  slow and the reason stays visible.
- `docker-compose.yml`: the same on any Linux VPS.
- `../../infra/cloud/fly.toml`: a Fly.io machine with a volume (the default
  target).
- `../../infra/cloudflare`: Cloudflare mode only: the tunnel, DNS record and
  Access application (its default origin `http://localhost:7878` is right,
  since `cloudflared` runs next to `ponsd`).

## What Pons does automatically

On every start, the entrypoint:

1. stores `PONS_OWNER_TOKEN` as the device token `owner` (admin scope; only
   its SHA-256 is written, and the variable is removed from the environment
   before anything else starts);
2. in Tailscale mode, moves `TS_AUTHKEY` into a 0600 file and removes it from
   the environment (it is never logged or put on a command line, and the
   file is deleted once the host has joined);
3. writes `~/.pons/remote.toml`: listen on `127.0.0.1:7878`; in Cloudflare
   mode, require Access assertions when `PONS_CF_TEAM_DOMAIN` and
   `PONS_CF_AUD` are set (it warns loudly when they aren't);
4. sets git's identity, and with `GITHUB_TOKEN` a credential helper for
   `https://github.com` that reads the token from a 0600 file (the variable is
   removed from the environment);
5. starts `ponsd`, then either
   - Tailscale: `tailscaled` (state in `/data/tailscale`), joins the tailnet
     as `TS_HOSTNAME` with the key on the first start (later starts reuse
     the saved identity), runs `tailscale serve`, and logs the URL to
     connect to; or
   - Cloudflare: `cloudflared tunnel run` with `TUNNEL_TOKEN`.

Then, from your machine:

- `pons cloud connect` tests the host (health and whoami) before saving
  anything, keeps the URL in `~/.pons/cloud.toml` and the token and Access
  secret in the OS keychain (never in a file, never shown to agents or MCP).
  It accepts `https://` URLs, and plain `http://` only for localhost, a
  `.ts.net` name or a Tailscale address;
- `pons cloud host-clone <git url>` makes the host clone a repo (with its own
  GitHub credentials) into `/data/repos` and serve it;
- `pons cloud clone <repo>` clones it here with remote `cloud` and git
  authority: landing here pushes to the host, `pons fetch` brings in what
  landed there, and the host adopts pushes into its trunk at once. Pons hands
  the token to git per command (`GIT_CONFIG_*` environment), so it never lands
  in `.git/config`.

| Variable | Needed | What |
|---|---|---|
| `PONS_OWNER_TOKEN` | yes | your device token, `pons_` + 64 hex digits |
| `PONS_NETWORK` | no | `tailscale` or `cloudflare`; picked automatically otherwise (above) |
| `TS_AUTHKEY` | Tailscale, first start | an auth key from the Tailscale admin console (below); not needed once the host has joined |
| `TS_HOSTNAME` | no | the host's tailnet name, default `pons-cloud` (`fly.toml` sets it) |
| `TS_SERVE_PORT` | no | the tailnet port, default 7878 (ponsd's port) |
| `TS_EXTRA_ARGS` | no | extra `tailscale up` flags for the first join |
| `TUNNEL_TOKEN` | Cloudflare | `terraform output -raw tunnel_token` in `infra/cloudflare` |
| `PONS_CF_TEAM_DOMAIN` | Cloudflare, recommended | `<team>.cloudflareaccess.com` (Zero Trust › Settings › Custom pages shows the team name) |
| `PONS_CF_AUD` | Cloudflare, recommended | `terraform output -raw access_aud` |
| `GITHUB_TOKEN` | to clone private GitHub repos, push to GitHub | a fine-grained token with Contents read/write on those repos |
| `PONS_GIT_NAME`, `PONS_GIT_EMAIL` | no | author of commits the host makes |

## OWNER SETUP

Everything below is what only you can do (accounts, billing, secrets).
There are two paths: **A. Tailscale** (no domain needed; for a free
personal tailnet with your Mac and iPhone already on it) and
**B. Cloudflare** (needs a domain on Cloudflare). Run the commands from the
root of the Pons repo on your Mac. Pick a Fly app name once and use it
everywhere (it must be unique on Fly; `pons-cloud-<yourname>` works).

### A. Tailscale (recommended)

1. Install the tools.

   ```sh
   brew install flyctl openssl
   ```

2. Make your owner token and save it in your password manager (it is shown
   only here; the host keeps only its hash).

   ```sh
   export PONS_OWNER_TOKEN="pons_$(openssl rand -hex 32)"
   echo "$PONS_OWNER_TOKEN"
   ```

3. Tailscale admin console, policy: open
   https://login.tailscale.com/admin/acls/file, add a tag owner for
   `tag:pons` as a top-level section, and save:

   ```json
   "tagOwners": {
     "tag:pons": ["autogroup:admin"]
   },
   ```

   The default policy (every device reaches every device) is enough. To
   also stop the host from reaching your Mac and iPhone, change the default
   grant's `"src": ["*"]` to `"src": ["autogroup:member"]`: your own devices
   still reach everything, and tagged devices (the host) reach nothing.

4. Tailscale admin console, auth key: open
   https://login.tailscale.com/admin/settings/keys and choose **Generate
   auth key**: Reusable off, Ephemeral off, Pre-approved on (shown when
   device approval is enabled), Tags on with `tag:pons`, expiry 1 day. Copy
   the `tskey-auth-...` value. The key is only used on the first start: the
   host's identity is then saved on the volume, and tagged devices don't
   expire, so you never need it again unless the volume is lost (then make
   a new key the same way).

5. Fly.io: sign in (add a card for billing in the dashboard), create the app
   and its volume.

   ```sh
   fly auth login
   fly apps create YOUR_FLY_APP
   fly volumes create pons_data --app YOUR_FLY_APP --region fra --size 10
   ```

6. Give the host its secrets. `read` keeps the key out of your shell
   history: paste the `tskey-auth-...` value and press Return.

   ```sh
   read -rs TS_AUTHKEY
   fly secrets set --app YOUR_FLY_APP --stage PONS_OWNER_TOKEN="$PONS_OWNER_TOKEN" TS_AUTHKEY="$TS_AUTHKEY"
   unset TS_AUTHKEY
   ```

   Optional, so the host can clone private GitHub repos and push to GitHub:

   ```sh
   fly secrets set --app YOUR_FLY_APP --stage GITHUB_TOKEN="YOUR_GITHUB_TOKEN"
   ```

7. Deploy.

   ```sh
   fly deploy . --config infra/cloud/fly.toml --dockerfile apps/cloud/Dockerfile --app YOUR_FLY_APP
   fly logs --app YOUR_FLY_APP
   ```

   The log should show `network mode: tailscale`, `owner token stored`,
   `joining the tailnet as pons-cloud`, and then
   `on the tailnet: connect with pons cloud connect http://pons-cloud.YOUR_TAILNET.ts.net:7878`.
   `pons-cloud` also shows up at https://login.tailscale.com/admin/machines
   with the tag `tag:pons`. Optionally drop the now unused key (this
   restarts the machine, which rejoins with its saved identity):

   ```sh
   fly secrets unset --app YOUR_FLY_APP TS_AUTHKEY
   ```

8. Connect this Mac to the host with the URL from the log (tests it first;
   the token goes to the keychain, and no Cloudflare options are needed).

   ```sh
   printf '%s' "$PONS_OWNER_TOKEN" | pons cloud connect http://pons-cloud.YOUR_TAILNET.ts.net:7878
   pons cloud status
   unset PONS_OWNER_TOKEN
   ```

   Or in the app: Settings › Cloud host, with that URL and the token. If
   MagicDNS is off in your tailnet, use the host's `100.x.y.z` address from
   the machines page instead: `http://100.x.y.z:7878`.

9. Put a repo on the host and clone it here.

   ```sh
   pons cloud host-clone https://github.com/YOU/YOUR_REPO.git
   pons cloud clone YOUR_REPO
   ```

10. Optional: a token for the iPhone app, which reaches the host over the
    tailnet at the same URL. Token management is host-only, so run it on
    the machine, as the `pons` user:

    ```sh
    fly ssh console --app YOUR_FLY_APP --user pons -C "env HOME=/data PONS_HOME=/data/.pons pons remote token create --name phone --scope write"
    ```

11. Optional: let the host run agents. Redeploy with the CLIs, then sign in
    to Claude Code on the machine once (its login lives on the volume):

    ```sh
    fly deploy . --config infra/cloud/fly.toml --dockerfile apps/cloud/Dockerfile --app YOUR_FLY_APP --build-arg WITH_AGENTS=1
    fly ssh console --app YOUR_FLY_APP --user pons -C "env HOME=/data claude"
    ```

If the log ends with `ERROR: this host has not joined a tailnet yet and
TS_AUTHKEY is not set` or `ERROR: tailscale up failed`, make a new key
(step 4), set it again (step 6) and redeploy. To see Tailscale's own status
on the machine:

```sh
fly ssh console --app YOUR_FLY_APP --user pons -C "tailscale status"
```

#### Tailscale on any Linux VPS with Docker

Steps 1 to 4 and 8 to 9 are the same. Instead of 5 to 7, put the secrets in
`apps/cloud/.env` (ignored by git and by the image build) on the server and
start it. No ports are published and no extra privileges are needed.

```sh
read -rs TS_AUTHKEY
printf 'PONS_OWNER_TOKEN=%s\nTS_AUTHKEY=%s\nTS_HOSTNAME=pons-cloud\n' "$PONS_OWNER_TOKEN" "$TS_AUTHKEY" > apps/cloud/.env
unset TS_AUTHKEY
chmod 600 apps/cloud/.env
docker compose -f apps/cloud/docker-compose.yml up -d --build
docker compose -f apps/cloud/docker-compose.yml logs -f pons
```

Device tokens on a VPS: `docker compose -f apps/cloud/docker-compose.yml exec pons pons remote token create --name phone --scope write`.

### B. Cloudflare

1. Install the tools.

   ```sh
   brew install flyctl terraform openssl
   ```

2. Make your owner token as in A.2.

3. Cloudflare (needs a domain on Cloudflare and an API token with the
   permissions listed in [infra/cloudflare/README.md](../../infra/cloudflare/README.md)).
   Write `infra/cloudflare/pons.auto.tfvars` (ignored by git) with your own
   values:

   ```sh
   cat > infra/cloudflare/pons.auto.tfvars <<'TF'
   account_id     = "YOUR_ACCOUNT_ID"
   zone_id        = "YOUR_ZONE_ID"
   hostname       = "pons.example.com"
   allowed_emails = ["you@example.com"]
   TF
   ```

   Then apply it:

   ```sh
   export CLOUDFLARE_API_TOKEN="YOUR_CLOUDFLARE_API_TOKEN"
   terraform -chdir=infra/cloudflare init
   terraform -chdir=infra/cloudflare apply
   ```

4. Fly.io: as in A.5.

5. Give the host its secrets. Replace `YOUR_TEAM` with your Zero Trust team
   name. `PONS_NETWORK=cloudflare` makes the mode explicit.

   ```sh
   fly secrets set --app YOUR_FLY_APP --stage PONS_NETWORK=cloudflare PONS_OWNER_TOKEN="$PONS_OWNER_TOKEN" TUNNEL_TOKEN="$(terraform -chdir=infra/cloudflare output -raw tunnel_token)" PONS_CF_TEAM_DOMAIN="YOUR_TEAM.cloudflareaccess.com" PONS_CF_AUD="$(terraform -chdir=infra/cloudflare output -raw access_aud)"
   ```

   Optional GitHub token: as in A.6.

6. Deploy as in A.7. The log should show `network mode: cloudflare`,
   `owner token stored`, `Cloudflare Access assertions required`,
   `cloudflared started` and `remote: listening on http://127.0.0.1:7878`.

7. Connect this Mac to the host (tests it first; the token and the Access
   secret go to the keychain).

   ```sh
   export PONS_CF_SECRET="$(terraform -chdir=infra/cloudflare output -raw service_token_client_secret)"
   printf '%s' "$PONS_OWNER_TOKEN" | pons cloud connect "$(terraform -chdir=infra/cloudflare output -raw url)" --cf-client-id "$(terraform -chdir=infra/cloudflare output -raw service_token_client_id)" --cf-secret-env PONS_CF_SECRET
   pons cloud status
   unset PONS_CF_SECRET PONS_OWNER_TOKEN
   ```

   Or in the app: Settings › Cloud host, with the URL, the token, and the
   service token's client id and secret.

8. Repos, device tokens and agents: as in A.9 to A.11.

#### Cloudflare on any Linux VPS with Docker

Steps 1 to 3 and 7 to 8 are the same. Instead of 4 to 6, put the secrets in
`apps/cloud/.env` on the server and start it:

```sh
cat > apps/cloud/.env <<EOF
PONS_NETWORK=cloudflare
PONS_OWNER_TOKEN=$PONS_OWNER_TOKEN
TUNNEL_TOKEN=$(terraform -chdir=infra/cloudflare output -raw tunnel_token)
PONS_CF_TEAM_DOMAIN=YOUR_TEAM.cloudflareaccess.com
PONS_CF_AUD=$(terraform -chdir=infra/cloudflare output -raw access_aud)
EOF
chmod 600 apps/cloud/.env
docker compose -f apps/cloud/docker-compose.yml up -d --build
```

## Try it locally (no accounts)

```sh
docker build -f apps/cloud/Dockerfile -t pons-cloud .
export PONS_OWNER_TOKEN="pons_$(openssl rand -hex 32)"
docker run --rm -d --name pons-cloud -e PONS_OWNER_TOKEN -e PONS_NETWORK=cloudflare -e PONS_LISTEN=0.0.0.0:7878 -p 127.0.0.1:7878:7878 pons-cloud
curl -s http://127.0.0.1:7878/v1/health
printf '%s' "$PONS_OWNER_TOKEN" | pons cloud connect http://127.0.0.1:7878 --host local
```

(`PONS_LISTEN=0.0.0.0` only because Docker's port mapping needs it; ponsd
warns about it. Never publish that port beyond localhost.)

## Caveats

- Tailscale mode: every tailnet client reaches ponsd through `tailscale
  serve` on 127.0.0.1, so ponsd sees them all as 127.0.0.1 and its
  failed-login limit (10 a minute) is shared by all of them. A device with
  a stolen token on your tailnet gets in like you; revoke tokens on the
  host (`pons remote token revoke`) and remove devices in the admin
  console. Tailscale's userspace networking is a bit slower than a kernel
  interface, which doesn't matter at Pons's traffic.
- Tailscale mode stores the node key in `/data/tailscale` on the volume:
  whoever can read the volume (Fly snapshots, `fly ssh`) can act as the
  host on your tailnet. With the policy in A.3 that host reaches nothing.

- One host, one volume: back the volume up (`fly volumes snapshots`, on by
  default on Fly) and treat it as the source of truth for repos that live
  only there.
- Pushing to the host's trunk (`git-receive-pack`, which landing here does)
  needs the owner role there: it moves trunk without the host's checks or
  protected-path approvals. Others land on the host through `/v1/rpc`.
- Agents and checks on the host run as the same user as `ponsd`, so a
  granted agent could read the GitHub token file. Use a fine-grained token
  limited to the repos the host serves.
- What's not built yet (offline queue, conflict handling, Postgres metadata,
  more than one host per repo): see "Cloud tier" in [docs/SPEC.md](../../docs/SPEC.md).
