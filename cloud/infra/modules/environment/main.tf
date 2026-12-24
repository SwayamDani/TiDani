# One environment: its Cloudflare account and its KMS root. envs/<name>/ instantiates it.

variable "environment" {
  type = string
}

variable "cloudflare_account_id" {
  type = string
}

variable "zone_name" {
  type = string
}

variable "api_hostname" {
  type = string
}

variable "jurisdictions" {
  type    = list(string)
  default = ["default"]
}

variable "gateway_deployed" {
  type    = bool
  default = false
}

variable "web_hostname" {
  type    = string
  default = null
}

variable "web_deployed" {
  type    = bool
  default = false
}

variable "audit_lock_days" {
  type    = number
  default = 2555
}

variable "managed_waf" {
  type    = bool
  default = true
}

variable "turnstile_domains" {
  type    = list(string)
  default = []
}

variable "control_principal_arns" {
  type    = list(string)
  default = []
}

variable "admin_hostname" {
  type    = string
  default = ""
}

variable "admin_emails" {
  type    = list(string)
  default = []
}

variable "admin_deployed" {
  type    = bool
  default = false
}

module "cloudflare" {
  source            = "../cloudflare-env"
  environment       = var.environment
  account_id        = var.cloudflare_account_id
  zone_name         = var.zone_name
  api_hostname      = var.api_hostname
  jurisdictions     = var.jurisdictions
  gateway_deployed  = var.gateway_deployed
  web_hostname      = var.web_hostname
  web_deployed      = var.web_deployed
  turnstile_domains = var.turnstile_domains
  managed_waf       = var.managed_waf
  audit_lock_days   = var.audit_lock_days
  admin_hostname    = var.admin_hostname
  admin_emails      = var.admin_emails
  admin_deployed    = var.admin_deployed
}

module "kms" {
  source                 = "../kms-root"
  environment            = var.environment
  control_principal_arns = var.control_principal_arns
  providers = {
    aws         = aws
    aws.replica = aws.replica
  }
}

output "cloudflare" {
  # Everything but the Turnstile secret, which has its own sensitive output.
  value = { for k, v in module.cloudflare : k => v if k != "turnstile_secret" }
}

output "turnstile_secret" {
  value     = module.cloudflare.turnstile_secret
  sensitive = true
}

output "kms" {
  value = module.kms
}
