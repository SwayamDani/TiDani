# The staging environment. Credentials come from the environment, never from files here:
# CLOUDFLARE_API_TOKEN for Cloudflare, and the usual AWS chain (AWS_PROFILE, ...) for the
# AWS account that holds this environment's KMS key.

terraform {
  required_version = ">= 1.9"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 6.0"
    }
    cloudflare = {
      source  = "cloudflare/cloudflare"
      version = "~> 5.0"
    }
  }
  # State in an S3-compatible bucket: terraform init -backend-config=backend.hcl (see backend.hcl.example).
  backend "s3" {}
}

provider "cloudflare" {}

provider "aws" {
  region = var.kms_primary_region
}

provider "aws" {
  alias  = "replica"
  region = var.kms_replica_region
}

variable "cloudflare_account_id" {
  description = "The staging Cloudflare account."
  type        = string
}

variable "kms_primary_region" {
  type    = string
  default = "us-east-1"
}

variable "kms_replica_region" {
  type    = string
  default = "eu-west-1"
}

variable "gateway_deployed" {
  description = "Set true once wrangler has deployed swarm-staging-gateway."
  type        = bool
  default     = false
}

variable "web_deployed" {
  description = "Set true once wrangler has deployed swarm-staging-web."
  type        = bool
  default     = false
}

variable "control_principal_arns" {
  description = "Other principals that use the KMS root as control does."
  type        = list(string)
  default     = []
}

module "env" {
  source                = "../../modules/environment"
  environment           = "staging"
  cloudflare_account_id = var.cloudflare_account_id
  zone_name             = "example.com"
  api_hostname          = "api-staging.example.com"
  jurisdictions         = ["default", "eu"]
  gateway_deployed      = var.gateway_deployed
  web_hostname          = "app.example.com"
  web_deployed          = var.web_deployed
  # A day, not the 7 years of prod: a locked object and its bucket can neither be changed nor removed until it ends.
  audit_lock_days        = 1
  managed_waf            = false # example.com is on the Free plan, which refuses the Managed Ruleset
  control_principal_arns = var.control_principal_arns
  providers = {
    aws         = aws
    aws.replica = aws.replica
  }
}

output "kms_key_arns" {
  description = "Control's KMS_KEY_ARNS."
  value       = module.env.kms.kms_key_arns_env
}

output "cloudflare" {
  value = module.env.cloudflare
}

output "turnstile_secret" {
  description = "The gateway's TURNSTILE_SECRET, once turnstile_domains is set."
  value       = module.env.turnstile_secret
  sensitive   = true
}
