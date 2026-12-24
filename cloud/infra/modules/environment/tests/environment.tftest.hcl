# Each environment against mocked providers (`terraform test`: no accounts, nothing created):
# that what Terraform makes is what the Workers' wrangler.jsonc bind to by name. A name that
# drifts on either side fails here, not at deploy. What each module makes is tested in its own
# tests/.

mock_provider "cloudflare" {
  # The provider checks ids even when mocked.
  mock_data "cloudflare_zone" {
    defaults = { id = "0123456789abcdef0123456789abcdef", zone_id = "0123456789abcdef0123456789abcdef" }
  }
}

mock_provider "aws" {
  mock_data "aws_caller_identity" {
    defaults = { account_id = "123456789012" }
  }
  mock_resource "aws_kms_key" {
    defaults = { arn = "arn:aws:kms:us-east-1:123456789012:key/mrk-0123", key_id = "mrk-0123" }
  }
  mock_resource "aws_iam_user" {
    defaults = { arn = "arn:aws:iam::123456789012:user/swarm-server" }
  }
}

mock_provider "aws" {
  alias = "replica"
  mock_resource "aws_kms_replica_key" {
    defaults = { arn = "arn:aws:kms:eu-west-1:123456789012:key/mrk-0123", key_id = "mrk-0123" }
  }
}

variables {
  cloudflare_account_id = "0123456789abcdef0123456789abcdef"
  zone_name             = "swarm.example"
  api_hostname          = "api.swarm.example"
}

run "dev" {
  command = apply

  variables {
    environment = "dev"
  }

  assert {
    condition = alltrue([
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"name\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"bucket_name\": \"${output.cloudflare.r2_buckets["default/audit"]}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"database_name\": \"swarm-dev-directory\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"name\": \"${output.cloudflare.gateway_script}\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"service\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"database_name\": \"swarm-dev-directory\""),
      strcontains(file("${path.module}/../../../workers/query/wrangler.jsonc"), "\"name\": \"${output.cloudflare.query_script}\""),
      strcontains(file("${path.module}/../../../workers/query/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.query_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["query-events"].queue}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["email"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"name\": \"${output.cloudflare.consumers_script}\""),
      strcontains(file("${path.module}/../../../workers/admin/wrangler.jsonc"), "\"name\": \"${output.cloudflare.admin_script}\""),
      strcontains(file("${path.module}/../../../workers/admin/wrangler.jsonc"), "\"service\": \"${output.cloudflare.control_script}\", \"entrypoint\": \"AdminApi\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["query-events"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"dead_letter_queue\": \"${output.cloudflare.queues["query-events"].dead_letter}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["email"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"dead_letter_queue\": \"${output.cloudflare.queues["email"].dead_letter}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"bucket_name\": \"${output.cloudflare.r2_buckets["default/query-events"]}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.control_script}\""),
    ])
    error_message = "control's, the gateway's, query's and consumers' env.dev name the scripts, buckets, queues and directory Terraform makes"
  }

  assert {
    condition     = output.kms.control_user == "swarm-control-dev" && length(output.kms.key_arns) == 2
    error_message = "dev's key root and its server user"
  }
}

run "staging" {
  command = apply

  variables {
    environment     = "staging"
    audit_lock_days = 1
  }

  assert {
    condition     = output.cloudflare.audit_lock_days == 1
    error_message = "a staging audit bucket is locked for a day"
  }

  assert {
    condition = alltrue([
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"name\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"bucket_name\": \"${output.cloudflare.r2_buckets["default/audit"]}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"database_name\": \"swarm-staging-directory\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"name\": \"${output.cloudflare.gateway_script}\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"service\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"database_name\": \"swarm-staging-directory\""),
      strcontains(file("${path.module}/../../../workers/query/wrangler.jsonc"), "\"name\": \"${output.cloudflare.query_script}\""),
      strcontains(file("${path.module}/../../../workers/query/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.query_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["query-events"].queue}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["email"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"name\": \"${output.cloudflare.consumers_script}\""),
      strcontains(file("${path.module}/../../../workers/admin/wrangler.jsonc"), "\"name\": \"${output.cloudflare.admin_script}\""),
      strcontains(file("${path.module}/../../../workers/admin/wrangler.jsonc"), "\"service\": \"${output.cloudflare.control_script}\", \"entrypoint\": \"AdminApi\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["query-events"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"dead_letter_queue\": \"${output.cloudflare.queues["query-events"].dead_letter}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["email"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"dead_letter_queue\": \"${output.cloudflare.queues["email"].dead_letter}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"bucket_name\": \"${output.cloudflare.r2_buckets["default/query-events"]}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.control_script}\""),
    ])
    error_message = "control's and the gateway's env.staging name what Terraform makes"
  }
}

run "prod" {
  command = apply

  variables {
    environment   = "prod"
    jurisdictions = ["default", "eu"]
  }

  assert {
    condition = alltrue([
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"name\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"bucket_name\": \"${output.cloudflare.r2_buckets["default/audit"]}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"database_name\": \"swarm-prod-directory\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"name\": \"${output.cloudflare.gateway_script}\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"service\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/gateway/wrangler.jsonc"), "\"database_name\": \"swarm-prod-directory\""),
      strcontains(file("${path.module}/../../../workers/query/wrangler.jsonc"), "\"name\": \"${output.cloudflare.query_script}\""),
      strcontains(file("${path.module}/../../../workers/query/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.control_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.query_script}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["query-events"].queue}\""),
      strcontains(file("${path.module}/../../../workers/control/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["email"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"name\": \"${output.cloudflare.consumers_script}\""),
      strcontains(file("${path.module}/../../../workers/admin/wrangler.jsonc"), "\"name\": \"${output.cloudflare.admin_script}\""),
      strcontains(file("${path.module}/../../../workers/admin/wrangler.jsonc"), "\"service\": \"${output.cloudflare.control_script}\", \"entrypoint\": \"AdminApi\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["query-events"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"dead_letter_queue\": \"${output.cloudflare.queues["query-events"].dead_letter}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"queue\": \"${output.cloudflare.queues["email"].queue}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"dead_letter_queue\": \"${output.cloudflare.queues["email"].dead_letter}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"bucket_name\": \"${output.cloudflare.r2_buckets["default/query-events"]}\""),
      strcontains(file("${path.module}/../../../workers/consumers/wrangler.jsonc"), "\"script_name\": \"${output.cloudflare.control_script}\""),
    ])
    error_message = "control's and the gateway's env.prod name what Terraform makes"
  }
}
