# infra/terraform

Reserved for infrastructure-as-code for the cloud tier (servers, storage,
DNS). Nothing is provisioned yet. See [docs/SPEC.md](../../docs/SPEC.md),
milestone 5.

Never commit state or variable files; the repo's `.gitignore` excludes
`*.tfstate*`, `*.tfvars` and `.terraform/`.
