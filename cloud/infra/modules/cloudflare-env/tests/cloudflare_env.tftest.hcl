# One Cloudflare environment against a mocked provider (`terraform test`: no account, nothing
# created): the buckets, their lock and lifecycle, the queues, the route and the widget.

mock_provider "cloudflare" {
  # The provider checks ids even when mocked.
  mock_data "cloudflare_zone" {
    defaults = { id = "0123456789abcdef0123456789abcdef", zone_id = "0123456789abcdef0123456789abcdef" }
  }
}

variables {
  environment  = "dev"
  account_id   = "0123456789abcdef0123456789abcdef"
  zone_name    = "swarm.example"
  api_hostname = "api.swarm.example"
}

run "one_jurisdiction" {
  command = apply

  variables {
    jurisdictions = ["default"]
  }

  assert {
    condition     = output.r2_buckets == { "default/audit" = "swarm-dev-audit-default", "default/exports" = "swarm-dev-exports-default", "default/query-events" = "swarm-dev-query-events-default" }
    error_message = "one bucket of each kind, in the default jurisdiction"
  }

  # control's audit archive (src/audit.ts) relies on the bucket refusing an overwrite.
  assert {
    condition     = keys(cloudflare_r2_bucket_lock.audit) == ["default/audit"]
    error_message = "the audit bucket, and only it, is locked"
  }

  assert {
    condition = alltrue([
      cloudflare_r2_bucket_lock.audit["default/audit"].rules[0].enabled,
      cloudflare_r2_bucket_lock.audit["default/audit"].rules[0].prefix == "",
      cloudflare_r2_bucket_lock.audit["default/audit"].rules[0].condition.type == "Age",
      cloudflare_r2_bucket_lock.audit["default/audit"].rules[0].condition.max_age_seconds == 2555 * 86400,
    ])
    error_message = "every object in the audit bucket is write-once for seven years"
  }

  assert {
    condition     = keys(cloudflare_r2_bucket_lifecycle.query_events) == ["default/query-events"] && cloudflare_r2_bucket_lifecycle.query_events["default/query-events"].rules[0].delete_objects_transition.condition.max_age == 400 * 86400
    error_message = "raw query events expire after 400 days (plan §9), and nothing else does"
  }

  assert {
    condition     = output.queues["audit"] == { queue = "swarm-dev-audit", dead_letter = "swarm-dev-audit-dlq" } && length(output.queues) == 3
    error_message = "the email, audit and query-events queues, each with its dead-letter queue"
  }

  assert {
    condition     = cloudflare_d1_database.directory.name == "swarm-dev-directory" && cloudflare_d1_database.directory.read_replication.mode == "auto"
    error_message = "the directory database, read-replicated"
  }

  assert {
    condition     = length(cloudflare_ruleset.api_waf) == 1 && cloudflare_ruleset.api_waf[0].rules[0].action == "execute"
    error_message = "by default the Managed Ruleset runs on the API hostname"
  }

  assert {
    condition     = length(cloudflare_workers_route.gateway) == 0 && length(cloudflare_workers_route.web) == 0 && length(cloudflare_turnstile_widget.sign_in) == 0 && output.turnstile_sitekey == null
    error_message = "no route before the gateway or website is deployed, and no widget without domains"
  }

  assert {
    condition = alltrue([
      output.gateway_script == "swarm-dev-gateway", output.control_script == "swarm-dev-control",
      output.query_script == "swarm-dev-query", output.consumers_script == "swarm-dev-consumers",
      output.web_script == "swarm-dev-web",
    ])
    error_message = "the script names wrangler deploys under"
  }
}

run "two_jurisdictions_routed" {
  command = apply

  variables {
    environment       = "prod"
    jurisdictions     = ["default", "eu"]
    gateway_deployed  = true
    web_hostname      = "app.swarm.example"
    web_deployed      = true
    turnstile_domains = ["app.swarm.example"]
  }

  assert {
    condition     = cloudflare_workers_route.web[0].pattern == "app.swarm.example/*" && cloudflare_workers_route.web[0].script == "swarm-prod-web"
    error_message = "the website's hostname goes to its Worker"
  }

  assert {
    condition     = length(output.r2_buckets) == 6 && output.r2_buckets["eu/audit"] == "swarm-prod-audit-eu" && cloudflare_r2_bucket.this["eu/audit"].jurisdiction == "eu"
    error_message = "each kind of bucket in each jurisdiction, made in it"
  }

  assert {
    condition     = keys(cloudflare_r2_bucket_lock.audit) == ["default/audit", "eu/audit"]
    error_message = "both audit buckets are locked"
  }

  assert {
    condition     = cloudflare_workers_route.gateway[0].pattern == "api.swarm.example/*" && cloudflare_workers_route.gateway[0].script == "swarm-prod-gateway"
    error_message = "the API hostname goes to the gateway"
  }

  assert {
    condition     = length(cloudflare_turnstile_widget.sign_in[0].domains) == 1 && contains(cloudflare_turnstile_widget.sign_in[0].domains, "app.swarm.example") && cloudflare_turnstile_widget.sign_in[0].mode == "managed"
    error_message = "the sign-in widget, on the web UI's hostname"
  }
}

run "audit_lock_is_adjustable" {
  command = apply

  variables {
    jurisdictions   = ["default"]
    audit_lock_days = 1
  }

  assert {
    condition     = cloudflare_r2_bucket_lock.audit["default/audit"].rules[0].condition.max_age_seconds == 86400 && output.audit_lock_days == 1
    error_message = "the lock lasts as long as asked"
  }
}

run "managed_waf_is_optional" {
  command = apply

  variables {
    jurisdictions = ["default"]
    managed_waf   = false
  }

  assert {
    condition     = length(cloudflare_ruleset.api_waf) == 0
    error_message = "a Free zone gets no Managed Ruleset rule"
  }
}

run "jurisdictions_are_a_closed_set" {
  command = plan

  variables {
    jurisdictions = ["mars"]
  }

  expect_failures = [var.jurisdictions]
}

run "admin_plane" {
  command = apply

  variables {
    jurisdictions  = ["default"]
    admin_hostname = "admin.swarm.example"
    admin_emails   = ["ops@swarm.example"]
    admin_deployed = true
  }

  assert {
    condition     = cloudflare_zero_trust_access_application.admin[0].domain == "admin.swarm.example" && cloudflare_zero_trust_access_application.admin[0].type == "self_hosted"
    error_message = "the admin hostname behind its own Access application"
  }

  assert {
    condition     = cloudflare_zero_trust_access_policy.admins[0].decision == "allow" && [for i in cloudflare_zero_trust_access_policy.admins[0].include : i.email.email] == ["ops@swarm.example"]
    error_message = "only the listed operators pass"
  }

  assert {
    condition     = cloudflare_workers_route.admin[0].pattern == "admin.swarm.example/*" && cloudflare_workers_route.admin[0].script == output.admin_script
    error_message = "the admin route reaches the admin Worker"
  }
}

run "no_admin_plane" {
  command = apply

  variables {
    jurisdictions  = ["default"]
    admin_hostname = "admin.swarm.example"
  }

  assert {
    condition     = length(cloudflare_zero_trust_access_application.admin) == 0 && length(cloudflare_workers_route.admin) == 0
    error_message = "with nobody let through, no application and no route: the admin Worker is unreachable"
  }
}
