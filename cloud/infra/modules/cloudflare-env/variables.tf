variable "environment" {
  description = "dev, staging or prod."
  type        = string
}

variable "account_id" {
  description = "This environment's Cloudflare account. Each environment has its own."
  type        = string
}

variable "zone_name" {
  description = "The zone the gateway serves, already in this account (e.g. swarm.example, staging.swarm.example)."
  type        = string
}

variable "api_hostname" {
  description = "Hostname of the public API inside the zone; the gateway Worker takes every path under it."
  type        = string
}

variable "jurisdictions" {
  description = "R2 jurisdictions with buckets: default, eu, fedramp (RFC 0001 \"Data residency\")."
  type        = list(string)
  default     = ["default"]
  validation {
    condition     = alltrue([for j in var.jurisdictions : contains(["default", "eu", "fedramp"], j)])
    error_message = "jurisdictions are default, eu or fedramp."
  }
}

variable "gateway_deployed" {
  description = "Route the API hostname to the gateway Worker. Off until wrangler has deployed the script once: a route must name a script that exists."
  type        = bool
  default     = false
}

variable "web_hostname" {
  description = "Hostname of the website (client/apps/web) inside the zone, or null for none. It shares a site with api_hostname, for the refresh cookie."
  type        = string
  default     = null
}

variable "web_deployed" {
  description = "Route the website's hostname to its Worker. Off until wrangler has deployed the script once."
  type        = bool
  default     = false
}

variable "query_events_retention_days" {
  description = "Raw query events in R2 (plan §9: 400 days)."
  type        = number
  default     = 400
}

variable "audit_lock_days" {
  description = "Write-once retention of archived audit log objects."
  type        = number
  default     = 2555 # 7 years
}

variable "turnstile_domains" {
  description = "Hostnames that render the sign-in Turnstile widget (the web UI's). Empty: no widget, and the gateway's TURNSTILE_MODE stays off."
  type        = list(string)
  default     = []
}

variable "managed_waf" {
  description = "Execute Cloudflare's Managed Ruleset on the API hostname. It needs a Pro or higher zone: a Free zone refuses the rule, so staging on one sets this false."
  type        = bool
  default     = true
}

variable "admin_hostname" {
  description = "The superadmin plane's hostname (the admin Worker), behind Cloudflare Access. Empty: no admin plane."
  type        = string
  default     = ""
}

variable "admin_emails" {
  description = "Who Access lets through to the admin plane, by email. Empty: nobody (no application is made)."
  type        = list(string)
  default     = []
}

variable "admin_deployed" {
  description = "Whether the admin Worker is deployed yet: its route is made only then, as the gateway's is."
  type        = bool
  default     = false
}
