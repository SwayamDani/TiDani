# One Cloudflare environment (RFC 0001 plan, P0.6): the directory database, R2 buckets per
# jurisdiction, the queues, the tunnel to the GPU pool, and the gateway's route. Workers and
# Durable Objects are deployed by wrangler, which binds to what this creates by name.

locals {
  prefix = "swarm-${var.environment}"
  # Queue → consumer Worker (RFC "Cross-tenant work"): at-least-once, each with a dead-letter queue.
  queues = ["email", "audit", "query-events"]
  # What R2 holds, per jurisdiction (plan §9, RFC "Backups"):
  #   query-events: raw events as Parquet, org_id/date, expired after query_events_retention_days
  #   audit:        audit log older than 90 days and the hourly chain heads, write-once
  #   exports:      the nightly logical export of every OrgDO
  buckets = {
    for pair in setproduct(var.jurisdictions, ["query-events", "audit", "exports"]) :
    "${pair[0]}/${pair[1]}" => { jurisdiction = pair[0], kind = pair[1] }
  }
}

data "cloudflare_zone" "this" {
  filter = {
    name    = var.zone_name
    account = { id = var.account_id }
  }
}

# Global, no plaintext PII: email blind index → user, org, jurisdiction (RFC "The directory").
resource "cloudflare_d1_database" "directory" {
  account_id = var.account_id
  name       = "${local.prefix}-directory"
  read_replication = {
    mode = "auto"
  }
}

resource "cloudflare_r2_bucket" "this" {
  for_each     = local.buckets
  account_id   = var.account_id
  name         = "${local.prefix}-${each.value.kind}-${each.value.jurisdiction}"
  jurisdiction = each.value.jurisdiction
}

resource "cloudflare_r2_bucket_lifecycle" "query_events" {
  for_each     = { for k, b in local.buckets : k => b if b.kind == "query-events" }
  account_id   = var.account_id
  bucket_name  = cloudflare_r2_bucket.this[each.key].name
  jurisdiction = each.value.jurisdiction
  rules = [{
    id         = "expire-raw-events"
    enabled    = true
    conditions = { prefix = "" }
    delete_objects_transition = {
      condition = { type = "Age", max_age = var.query_events_retention_days * 86400 }
    }
  }]
}

resource "cloudflare_r2_bucket_lock" "audit" {
  for_each     = { for k, b in local.buckets : k => b if b.kind == "audit" }
  account_id   = var.account_id
  bucket_name  = cloudflare_r2_bucket.this[each.key].name
  jurisdiction = each.value.jurisdiction
  rules = [{
    id        = "worm"
    enabled   = true
    prefix    = ""
    condition = { type = "Age", max_age_seconds = var.audit_lock_days * 86400 }
  }]
}

resource "cloudflare_queue" "this" {
  for_each   = toset(local.queues)
  account_id = var.account_id
  queue_name = "${local.prefix}-${each.key}"
}

resource "cloudflare_queue" "dead_letter" {
  for_each   = toset(local.queues)
  account_id = var.account_id
  queue_name = "${local.prefix}-${each.key}-dlq"
}

# The GPU pool (LLM, rerank, STT) has no public endpoint: cloudflared on the pool dials out to
# this tunnel, and the pipeline reaches it through Cloudflare (RFC "GPU pool access").
resource "cloudflare_zero_trust_tunnel_cloudflared" "gpu_pool" {
  account_id = var.account_id
  name       = "${local.prefix}-gpu-pool"
  config_src = "cloudflare"
}

resource "cloudflare_workers_route" "gateway" {
  count   = var.gateway_deployed ? 1 : 0
  zone_id = data.cloudflare_zone.this.zone_id
  pattern = "${var.api_hostname}/*"
  script  = "${local.prefix}-gateway"
}

# The website (frontend revamp, Phase 3): static assets on their own Worker, every path.
resource "cloudflare_workers_route" "web" {
  count   = var.web_deployed && var.web_hostname != null ? 1 : 0
  zone_id = data.cloudflare_zone.this.zone_id
  pattern = "${coalesce(var.web_hostname, "-")}/*"
  script  = "${local.prefix}-web"
}

# P2.1: Cloudflare's managed WAF rules on the API hostname. Request bodies here are JSON from
# our own clients; chat prompts travel over the WebSocket, which the WAF does not inspect. The
# OWASP core ruleset is left off: its SQL and script patterns match ordinary questions.
resource "cloudflare_ruleset" "api_waf" {
  count       = var.managed_waf ? 1 : 0
  zone_id     = data.cloudflare_zone.this.zone_id
  name        = "${local.prefix}-api-waf"
  description = "Managed WAF rules for the API"
  kind        = "zone"
  phase       = "http_request_firewall_managed"
  rules = [{
    description = "Cloudflare Managed Ruleset on ${var.api_hostname}"
    expression  = "(http.host eq \"${var.api_hostname}\")"
    action      = "execute"
    enabled     = true
    action_parameters = {
      id = "efb7b8c949ac4650a09736fc376e9aee" # Cloudflare Managed Ruleset
    }
  }]
}

# P2.1: the Turnstile widget the sign-in pages render. The gateway checks its tokens on
# /auth/register, /auth/login and /auth/request-otp (TURNSTILE_MODE, TURNSTILE_SECRET).
resource "cloudflare_turnstile_widget" "sign_in" {
  count      = length(var.turnstile_domains) > 0 ? 1 : 0
  account_id = var.account_id
  name       = "${local.prefix}-sign-in"
  domains    = var.turnstile_domains
  mode       = "managed"
}

# P7: the superadmin plane (the admin Worker) on its own hostname, behind Cloudflare Access.
# Access signs people in and lets only admin_emails through; the Worker verifies the JWT it
# adds against this application's AUD (ACCESS_AUD) and the team's keys (ACCESS_TEAM_DOMAIN).
locals {
  admin_plane = var.admin_hostname != "" && length(var.admin_emails) > 0
}

resource "cloudflare_zero_trust_access_policy" "admins" {
  count      = local.admin_plane ? 1 : 0
  account_id = var.account_id
  name       = "${local.prefix}-admins"
  decision   = "allow"
  include    = [for email in var.admin_emails : { email = { email = email } }]
}

resource "cloudflare_zero_trust_access_application" "admin" {
  count            = local.admin_plane ? 1 : 0
  account_id       = var.account_id
  name             = "${local.prefix}-admin"
  domain           = var.admin_hostname
  type             = "self_hosted"
  session_duration = "8h"
  policies         = [{ id = cloudflare_zero_trust_access_policy.admins[0].id, precedence = 1 }]
}

resource "cloudflare_workers_route" "admin" {
  count   = local.admin_plane && var.admin_deployed ? 1 : 0
  zone_id = data.cloudflare_zone.this.zone_id
  pattern = "${var.admin_hostname}/*"
  script  = "${local.prefix}-admin"
}
