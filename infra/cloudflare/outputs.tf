output "url" {
  description = "Base URL for remote clients (remoteClient(url, token))."
  value       = "https://${var.hostname}"
}

output "tunnel_id" {
  value = cloudflare_zero_trust_tunnel_cloudflared.pons.id
}

output "tunnel_token" {
  description = "Run on the host: cloudflared service install <token>."
  value       = data.cloudflare_zero_trust_tunnel_cloudflared_token.pons.token
  sensitive   = true
}

output "access_aud" {
  description = "The Access application's AUD tag, for `pons daemon serve-remote --cf-aud`."
  value       = cloudflare_zero_trust_access_application.pons.aud
}

output "service_token_client_id" {
  value = cloudflare_zero_trust_access_service_token.devices.client_id
}

output "service_token_client_secret" {
  value     = cloudflare_zero_trust_access_service_token.devices.client_secret
  sensitive = true
}
