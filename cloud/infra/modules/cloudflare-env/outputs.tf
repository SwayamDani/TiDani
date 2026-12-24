output "zone_id" {
  value = data.cloudflare_zone.this.zone_id
}

output "d1_directory_id" {
  description = "database_id for the d1_databases binding in wrangler.toml."
  value       = cloudflare_d1_database.directory.id
}

output "r2_buckets" {
  description = "Bucket names by \"jurisdiction/kind\"."
  value       = { for k, b in cloudflare_r2_bucket.this : k => b.name }
}

output "queues" {
  description = "Queue names by purpose, and their dead-letter queues."
  value = {
    for q in local.queues : q => {
      queue       = cloudflare_queue.this[q].queue_name
      dead_letter = cloudflare_queue.dead_letter[q].queue_name
    }
  }
}

output "gpu_tunnel_id" {
  description = "cloudflared on the GPU pool runs with this tunnel's token (cloudflare_zero_trust_tunnel_cloudflared_token)."
  value       = cloudflare_zero_trust_tunnel_cloudflared.gpu_pool.id
}

output "web_script" {
  description = "The name wrangler must deploy the website's Worker under (client/apps/web) for its route to reach it."
  value       = "${local.prefix}-web"
}

output "gateway_script" {
  description = "The name wrangler must deploy the gateway Worker under for the route to reach it."
  value       = "${local.prefix}-gateway"
}

output "control_script" {
  description = "The name wrangler must deploy the control Worker under: the gateway's CONTROL service binding names it."
  value       = "${local.prefix}-control"
}

output "query_script" {
  description = "The name wrangler must deploy the query Worker (QueryDO) under: control's QUERY binding names it."
  value       = "${local.prefix}-query"
}

output "consumers_script" {
  description = "The name wrangler must deploy the consumers Worker (queue consumers) under."
  value       = "${local.prefix}-consumers"
}

output "turnstile_sitekey" {
  description = "The sign-in widget's site key, for the web UI's build. Null without turnstile_domains."
  value       = one(cloudflare_turnstile_widget.sign_in[*].sitekey)
}

output "turnstile_secret" {
  description = "The gateway's TURNSTILE_SECRET (`wrangler secret put TURNSTILE_SECRET`). Null without turnstile_domains."
  value       = one(cloudflare_turnstile_widget.sign_in[*].secret)
  sensitive   = true
}

output "audit_lock_days" {
  description = "How long an archived audit object stays write-once."
  value       = var.audit_lock_days
}

output "admin_script" {
  description = "The name wrangler must deploy the admin Worker under for its route to reach it."
  value       = "${local.prefix}-admin"
}

output "admin_access_aud" {
  description = "The admin Worker's ACCESS_AUD: the Access application's audience tag. Null without an admin plane."
  value       = one(cloudflare_zero_trust_access_application.admin[*].aud)
}
