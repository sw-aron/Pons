# infra/cloud

Where the Pons cloud host (`apps/cloud`) runs.

- `fly.toml`: a Fly.io machine (shared-cpu-2x, 2 GB) with a 10 GB volume at
  `/data`, no public services (cloudflared inside the machine dials out),
  restarted if it exits. Deploy from the repo root:
  `fly deploy . --config infra/cloud/fly.toml --dockerfile apps/cloud/Dockerfile --app <your app>`.
- The Cloudflare side (tunnel, DNS, Access) is `../cloudflare`, reused as is.
- Any other Docker host works too: `apps/cloud/docker-compose.yml`.

Fly has no maintained Terraform provider, so the machine is described by
`fly.toml` and created with `fly apps create` and `fly volumes create`; the
full owner checklist is in [apps/cloud/README.md](../../apps/cloud/README.md).
Secrets are set with `fly secrets set`, never committed.
