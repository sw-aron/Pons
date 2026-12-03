# apps/cloud

The Pons cloud tier (#15): an always-on Pons host. It is `ponsd` serving
the same remote API as any daemon (`/v1/rpc`, `/v1/op/*`, `/v1/events`), plus
git over HTTP (`/v1/git/<repo>`), packaged as a Docker image with
`cloudflared` inside, so the machine opens no ports. Your laptop's Pons
connects to it (`pons cloud connect`, or Settings › Cloud host in the app),
clones repos from it, and lands back to it: the host is the source of
truth, and local repos are caches of it. The phone app talks to it like any
daemon (`remoteClient(url, token, { headers })`).

```
laptop / phone --HTTPS--> Cloudflare (Access) --tunnel--> cloudflared --> 127.0.0.1:7878 (ponsd)   [one machine, volume at /data]
```

Files:

- `Dockerfile`: multi-stage build (Rust → Debian slim), non-root user `pons`,
  `/data` volume (repos in `/data/repos`, Pons state in `/data/.pons`),
  health check on `GET /v1/health`. `--build-arg WITH_AGENTS=1` adds Node.js
  and the Claude Code and Codex CLIs.
- `entrypoint.sh`: configures everything from environment variables (below),
  then runs `ponsd` and `cloudflared`; if either exits, the container exits
  and the platform restarts it.
- `docker-compose.yml`: the same on any Linux VPS.
- `../../infra/cloud/fly.toml`: a Fly.io machine with a volume (the default
  target).
- `../../infra/cloudflare`: the tunnel, DNS record and Access application
  (unchanged; its default origin `http://localhost:7878` is right, since
  `cloudflared` runs next to `ponsd`).

## What Pons does automatically

On every start, the entrypoint:

1. stores `PONS_OWNER_TOKEN` as the device token `owner` (admin scope; only
   its SHA-256 is written, and the variable is removed from the environment
   before anything else starts);
2. writes `~/.pons/remote.toml`: listen on `127.0.0.1:7878`, and require
   Cloudflare Access assertions when `PONS_CF_TEAM_DOMAIN` and `PONS_CF_AUD`
   are set (it warns loudly when they aren't);
3. sets git's identity, and with `GITHUB_TOKEN` a credential helper for
   `https://github.com` that reads the token from a 0600 file (the variable is
   removed from the environment);
4. starts `ponsd`, and `cloudflared tunnel run` with `TUNNEL_TOKEN`.

Then, from your machine:

- `pons cloud connect` tests the host (health and whoami) before saving
  anything, keeps the URL in `~/.pons/cloud.toml` and the token and Access
  secret in the OS keychain (never in a file, never shown to agents or MCP);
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
| `TUNNEL_TOKEN` | for remote access | `terraform output -raw tunnel_token` in `infra/cloudflare` |
| `PONS_CF_TEAM_DOMAIN` | recommended | `<team>.cloudflareaccess.com` (Zero Trust › Settings › Custom pages shows the team name) |
| `PONS_CF_AUD` | recommended | `terraform output -raw access_aud` |
| `GITHUB_TOKEN` | to clone private GitHub repos, push to GitHub | a fine-grained token with Contents read/write on those repos |
| `PONS_GIT_NAME`, `PONS_GIT_EMAIL` | no | author of commits the host makes |

## OWNER SETUP

Everything below is what only you can do (accounts, billing, DNS, secrets,
applying infrastructure). Run the commands from the root of the Pons repo
on your Mac. Pick a Fly app name once and use it everywhere (it must be
unique on Fly; `pons-cloud-<yourname>` works).

1. Install the tools.

   ```sh
   brew install flyctl terraform openssl
   ```

2. Make your owner token and save it in your password manager (it is shown
   only here; the host keeps only its hash).

   ```sh
   export PONS_OWNER_TOKEN="pons_$(openssl rand -hex 32)"
   echo "$PONS_OWNER_TOKEN"
   ```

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

4. Fly.io: sign in (add a card for billing in the dashboard), create the app
   and its volume.

   ```sh
   fly auth login
   fly apps create YOUR_FLY_APP
   fly volumes create pons_data --app YOUR_FLY_APP --region fra --size 10
   ```

5. Give the host its secrets. Replace `YOUR_TEAM` with your Zero Trust team
   name.

   ```sh
   fly secrets set --app YOUR_FLY_APP --stage PONS_OWNER_TOKEN="$PONS_OWNER_TOKEN" TUNNEL_TOKEN="$(terraform -chdir=infra/cloudflare output -raw tunnel_token)" PONS_CF_TEAM_DOMAIN="YOUR_TEAM.cloudflareaccess.com" PONS_CF_AUD="$(terraform -chdir=infra/cloudflare output -raw access_aud)"
   ```

   Optional, so the host can clone private GitHub repos and push to GitHub:

   ```sh
   fly secrets set --app YOUR_FLY_APP --stage GITHUB_TOKEN="YOUR_GITHUB_TOKEN"
   ```

6. Deploy.

   ```sh
   fly deploy . --config infra/cloud/fly.toml --dockerfile apps/cloud/Dockerfile --app YOUR_FLY_APP
   fly logs --app YOUR_FLY_APP
   ```

   The log should show `owner token stored`, `Cloudflare Access assertions
   required`, `cloudflared started` and `remote: listening on http://127.0.0.1:7878`.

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

8. Put a repo on the host and clone it here.

   ```sh
   pons cloud host-clone https://github.com/YOU/YOUR_REPO.git
   pons cloud clone YOUR_REPO
   ```

9. Optional: tokens for other devices (the phone app). Token management is
   host-only, so run it on the machine, as the `pons` user:

   ```sh
   fly ssh console --app YOUR_FLY_APP --user pons -C "env HOME=/data PONS_HOME=/data/.pons pons remote token create --name phone --scope write"
   ```

10. Optional: let the host run agents. Redeploy with the CLIs, then sign in
    to Claude Code on the machine once (its login lives on the volume):

    ```sh
    fly deploy . --config infra/cloud/fly.toml --dockerfile apps/cloud/Dockerfile --app YOUR_FLY_APP --build-arg WITH_AGENTS=1
    fly ssh console --app YOUR_FLY_APP --user pons -C "env HOME=/data claude"
    ```

### Instead of Fly: any Linux VPS with Docker

Steps 1 to 3 and 7 to 8 are the same. Instead of 4 to 6, put the secrets in
`apps/cloud/.env` (ignored by git and by the image build) on the server and
start it:

```sh
cat > apps/cloud/.env <<EOF
PONS_OWNER_TOKEN=$PONS_OWNER_TOKEN
TUNNEL_TOKEN=$(terraform -chdir=infra/cloudflare output -raw tunnel_token)
PONS_CF_TEAM_DOMAIN=YOUR_TEAM.cloudflareaccess.com
PONS_CF_AUD=$(terraform -chdir=infra/cloudflare output -raw access_aud)
EOF
chmod 600 apps/cloud/.env
docker compose -f apps/cloud/docker-compose.yml up -d --build
```

Device tokens on a VPS: `docker compose -f apps/cloud/docker-compose.yml exec pons pons remote token create --name phone --scope write`.

## Try it locally (no accounts)

```sh
docker build -f apps/cloud/Dockerfile -t pons-cloud .
export PONS_OWNER_TOKEN="pons_$(openssl rand -hex 32)"
docker run --rm -d --name pons-cloud -e PONS_OWNER_TOKEN -e PONS_LISTEN=0.0.0.0:7878 -p 127.0.0.1:7878:7878 pons-cloud
curl -s http://127.0.0.1:7878/v1/health
printf '%s' "$PONS_OWNER_TOKEN" | pons cloud connect http://127.0.0.1:7878 --host local
```

(`PONS_LISTEN=0.0.0.0` only because Docker's port mapping needs it; ponsd
warns about it. Never publish that port beyond localhost.)

## Caveats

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
