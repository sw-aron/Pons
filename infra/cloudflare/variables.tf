variable "account_id" {
  description = "Cloudflare account id (dashboard, right column of any zone's overview)."
  type        = string
}

variable "zone_id" {
  description = "Zone id of the domain the hostname lives under."
  type        = string
}

variable "hostname" {
  description = "Public hostname for your daemon, e.g. pons.example.com. Must be in the zone."
  type        = string
}

variable "tunnel_name" {
  description = "Name of the Cloudflare Tunnel."
  type        = string
  default     = "pons"
}

variable "origin" {
  description = "Where cloudflared forwards to: ponsd's HTTP listener (`pons daemon serve-remote`)."
  type        = string
  default     = "http://localhost:7878"
}

variable "allowed_emails" {
  description = "People allowed through Access (browser sign-in by email one-time PIN or GitHub)."
  type        = list(string)
}

variable "create_otp_idp" {
  description = "Create the one-time-PIN login method. Set false if the account already has one (only one is allowed)."
  type        = bool
  default     = true
}

variable "github_idp_id" {
  description = "Optional id of an existing GitHub identity provider in Zero Trust, to offer GitHub sign-in as well."
  type        = string
  default     = null
}

variable "session_duration" {
  description = "How long an Access session lasts."
  type        = string
  default     = "24h"
}
