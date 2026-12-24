# The key root (RFC 0001 P1): one multi-region KMS key per environment, a replica in a second
# region, and the IAM user the control Worker signs in as. Control wraps each KEK with the
# encryption context {scope, kek_version, org_id} (cloud/packages/kms/src/root.ts); the key
# policy allows nothing else, and never an org: scope without org_id.
#
# Put each environment's key in an AWS account of its own, so every Decrypt in its CloudTrail
# is this key's: control's check (src/kms-audit.ts) alerts on any it didn't make.

data "aws_caller_identity" "this" {}
data "aws_region" "primary" {}
data "aws_region" "replica" {
  provider = aws.replica
}

locals {
  account_root = "arn:aws:iam::${data.aws_caller_identity.this.account_id}:root"
  key_users    = concat([aws_iam_user.control.arn], var.control_principal_arns)

  key_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "Admin"
        Effect    = "Allow"
        Principal = { AWS = local.account_root }
        Action    = "kms:*"
        Resource  = "*"
      },
      {
        Sid       = "ControlUse"
        Effect    = "Allow"
        Principal = { AWS = local.key_users }
        Action    = ["kms:Encrypt", "kms:Decrypt"]
        Resource  = "*"
        Condition = {
          "ForAllValues:StringEquals" = { "kms:EncryptionContextKeys" = ["scope", "kek_version", "org_id"] }
          Null = {
            "kms:EncryptionContext:scope"       = "false"
            "kms:EncryptionContext:kek_version" = "false"
          }
        }
      },
      # These are Denies, not conditions on ControlUse: "Admin" lets IAM policies grant access,
      # so an Allow here only adds to the IAM user's own. Only a Deny holds whoever is asking.
      {
        Sid       = "ContextRequired"
        Effect    = "Deny"
        Principal = "*"
        Action    = ["kms:Encrypt", "kms:Decrypt"]
        Resource  = "*"
        Condition = {
          Null = { "kms:EncryptionContext:scope" = "true" }
        }
      },
      {
        Sid       = "NothingElseInTheContext"
        Effect    = "Deny"
        Principal = "*"
        Action    = ["kms:Encrypt", "kms:Decrypt"]
        Resource  = "*"
        Condition = {
          "ForAnyValue:StringNotEquals" = { "kms:EncryptionContextKeys" = ["scope", "kek_version", "org_id"] }
        }
      },
      {
        Sid       = "OrgScopesNameTheirOrg"
        Effect    = "Deny"
        Principal = "*"
        Action    = ["kms:Encrypt", "kms:Decrypt"]
        Resource  = "*"
        Condition = {
          StringLike = { "kms:EncryptionContext:scope" = "org:*" }
          Null       = { "kms:EncryptionContext:org_id" = "true" }
        }
      },
    ]
  })
}

resource "aws_iam_user" "control" {
  name = "swarm-control-${var.environment}"
  tags = { environment = var.environment }
}

# Its access key is made by hand (`aws iam create-access-key`), so the secret never sits in
# Terraform state, and goes straight into control's secrets (`wrangler secret put`).
resource "aws_iam_user_policy" "control" {
  name = "swarm-kms-root"
  user = aws_iam_user.control.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid      = "UseTheRoot"
        Effect   = "Allow"
        Action   = ["kms:Encrypt", "kms:Decrypt"]
        Resource = [aws_kms_key.root.arn, aws_kms_replica_key.root.arn]
      },
      {
        # control's CloudTrail check (src/kms-audit.ts). LookupEvents takes no resource.
        Sid      = "ReadKmsEvents"
        Effect   = "Allow"
        Action   = "cloudtrail:LookupEvents"
        Resource = "*"
      },
    ]
  })
}

resource "aws_kms_key" "root" {
  description             = "Swarm ${var.environment}: root of the key hierarchy (wraps KEKs)"
  multi_region            = true
  enable_key_rotation     = true
  deletion_window_in_days = var.deletion_window_days
  policy                  = local.key_policy
  tags                    = { environment = var.environment }
}

resource "aws_kms_alias" "root" {
  name          = "alias/swarm-${var.environment}-root"
  target_key_id = aws_kms_key.root.key_id
}

resource "aws_kms_replica_key" "root" {
  provider                = aws.replica
  description             = "Swarm ${var.environment}: root of the key hierarchy (replica)"
  primary_key_arn         = aws_kms_key.root.arn
  deletion_window_in_days = var.deletion_window_days
  policy                  = local.key_policy
  tags                    = { environment = var.environment }
}

resource "aws_kms_alias" "replica" {
  provider      = aws.replica
  name          = "alias/swarm-${var.environment}-root"
  target_key_id = aws_kms_replica_key.root.key_id
}
