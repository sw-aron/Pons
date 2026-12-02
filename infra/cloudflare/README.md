# infra/cloudflare

Cloudflare Tunnel plus Cloudflare Access in front of `ponsd`'s HTTP listener,
so the phone app and other machines can reach your daemon without opening a
port. See "Remote access" in [docs/SPEC.md](../../docs/SPEC.md).

```
phone / laptop --HTTPS--> Cloudflare (Access) --tunnel--> cloudflared --> http://localhost:7878 (ponsd)
```

What it creates: a tunnel and its ingress config, a proxied CNAME for your
hostname, an Access application with two policies (allowed emails signing in
by one-time PIN or GitHub, and a service token for devices), and optionally
the one-time-PIN login method.

## Needs (owner)

- A domain on Cloudflare (its zone id) and your account id.
- An API token with: Account › Cloudflare Tunnel: Edit, Account › Access:
  Apps and Policies: Edit, Account › Access: Service Tokens: Edit, Account ›
  Access: Organizations, Identity Providers, and Groups: Edit, Zone › DNS:
  Edit.
- `terraform` 1.6+ and `cloudflared` on the host running `ponsd`.

## Apply

```sh
cd infra/cloudflare
export CLOUDFLARE_API_TOKEN=...          # never commit it
cat > pons.auto.tfvars <<'TF'            # ignored by git (*.tfvars)
account_id     = "..."
zone_id        = "..."
hostname       = "pons.example.com"
allowed_emails = ["you@example.com"]
# create_otp_idp = false                 # if the account already has one-time PIN
# github_idp_id  = "..."                 # to offer GitHub sign-in too
TF
terraform init
terraform apply
```

Then, on the host:

```sh
# 1. Serve ponsd on localhost and require the Access assertion.
pons daemon serve-remote --listen 127.0.0.1:7878 \
  --cf-team-domain <team>.cloudflareaccess.com \
  --cf-aud "$(terraform output -raw access_aud)"

# 2. Run the tunnel as a service.
sudo cloudflared service install "$(terraform output -raw tunnel_token)"

# 3. A device token for the phone (shown once).
pons remote token create --name phone --scope write
```

On the phone, use `terraform output url` as the base URL, the device token as
the bearer token, and the service token
(`terraform output service_token_client_id`, `terraform output -raw
service_token_client_secret`) as the `CF-Access-Client-Id` and
`CF-Access-Client-Secret` headers (`remoteClient(url, token, { headers })`).

Check it from anywhere:

```sh
curl -H "CF-Access-Client-Id: ..." -H "CF-Access-Client-Secret: ..." https://pons.example.com/v1/health
```

State holds the tunnel token and service token secret: keep it local (the
default) or in an encrypted backend, never in git (`*.tfstate*` is ignored).
