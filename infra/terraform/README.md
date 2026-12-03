# infra/terraform

Reserved. The cloud tier's infrastructure lives in
[`../cloudflare`](../cloudflare) (Terraform: tunnel, DNS, Access) and
[`../cloud`](../cloud) (the Fly.io machine for `apps/cloud`). See
[apps/cloud/README.md](../../apps/cloud/README.md).

Never commit state or variable files; the repo's `.gitignore` excludes
`*.tfstate*`, `*.tfvars` and `.terraform/`.
