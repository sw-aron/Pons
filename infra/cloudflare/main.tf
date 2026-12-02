# Cloudflare Tunnel + Access in front of ponsd's HTTP listener.
#
#   phone / laptop --HTTPS--> Cloudflare edge (Access) --tunnel--> cloudflared --> http://localhost:7878 (ponsd)
#
# cloudflared dials out, so the host opens no ports. Access stops anyone who
# isn't allowed before a request reaches ponsd; ponsd still requires its own
# device token (`pons remote token create`) on every request.

resource "cloudflare_zero_trust_tunnel_cloudflared" "pons" {
  account_id = var.account_id
  name       = var.tunnel_name
  config_src = "cloudflare"
}

resource "cloudflare_zero_trust_tunnel_cloudflared_config" "pons" {
  account_id = var.account_id
  tunnel_id  = cloudflare_zero_trust_tunnel_cloudflared.pons.id
  config = {
    ingress = [
      {
        hostname = var.hostname
        service  = var.origin
      },
      {
        service = "http_status:404"
      },
    ]
  }
}

resource "cloudflare_dns_record" "pons" {
  zone_id = var.zone_id
  name    = var.hostname
  type    = "CNAME"
  content = "${cloudflare_zero_trust_tunnel_cloudflared.pons.id}.cfargotunnel.com"
  proxied = true
  ttl     = 1
  comment = "Pons daemon via Cloudflare Tunnel (managed by infra/cloudflare)"
}

data "cloudflare_zero_trust_tunnel_cloudflared_token" "pons" {
  account_id = var.account_id
  tunnel_id  = cloudflare_zero_trust_tunnel_cloudflared.pons.id
}

# Email one-time PIN sign-in.
resource "cloudflare_zero_trust_access_identity_provider" "otp" {
  count      = var.create_otp_idp ? 1 : 0
  account_id = var.account_id
  name       = "Email one-time PIN"
  type       = "onetimepin"
  config     = {}
}

# People: allowed emails, signing in through the browser.
resource "cloudflare_zero_trust_access_policy" "people" {
  account_id       = var.account_id
  name             = "Pons: allowed people"
  decision         = "allow"
  session_duration = var.session_duration
  include = [
    for email in var.allowed_emails : {
      email = { email = email }
    }
  ]
}

# Devices and CLIs that can't do a browser sign-in (the phone app, another
# machine): an Access service token, sent as CF-Access-Client-Id and
# CF-Access-Client-Secret headers alongside ponsd's own bearer token.
resource "cloudflare_zero_trust_access_service_token" "devices" {
  account_id = var.account_id
  name       = "pons-devices"
  duration   = "8760h"
}

resource "cloudflare_zero_trust_access_policy" "devices" {
  account_id = var.account_id
  name       = "Pons: device service token"
  decision   = "non_identity"
  include = [
    {
      service_token = { token_id = cloudflare_zero_trust_access_service_token.devices.id }
    },
  ]
}

resource "cloudflare_zero_trust_access_application" "pons" {
  account_id                = var.account_id
  name                      = "Pons daemon"
  domain                    = var.hostname
  type                      = "self_hosted"
  session_duration          = var.session_duration
  app_launcher_visible      = false
  auto_redirect_to_identity = false
  allowed_idps = compact([
    var.create_otp_idp ? cloudflare_zero_trust_access_identity_provider.otp[0].id : "",
    var.github_idp_id == null ? "" : var.github_idp_id,
  ])
  policies = [
    {
      id         = cloudflare_zero_trust_access_policy.people.id
      precedence = 1
    },
    {
      id         = cloudflare_zero_trust_access_policy.devices.id
      precedence = 2
    },
  ]
}
