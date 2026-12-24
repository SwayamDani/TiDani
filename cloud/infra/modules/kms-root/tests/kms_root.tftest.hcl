# The key root (P1) against mocked AWS (`terraform test`: no account, nothing created): one
# multi-region key that rotates, its replica, and a policy that lets control do exactly what
# cloud/packages/kms/src/root.ts does.

mock_provider "aws" {
  mock_data "aws_caller_identity" {
    defaults = { account_id = "123456789012" }
  }
  mock_data "aws_region" {
    defaults = { region = "us-east-1" }
  }
  mock_resource "aws_kms_key" {
    defaults = { arn = "arn:aws:kms:us-east-1:123456789012:key/mrk-0123", key_id = "mrk-0123" }
  }
  mock_resource "aws_iam_user" {
    defaults = { arn = "arn:aws:iam::123456789012:user/swarm-control-dev" }
  }
}

mock_provider "aws" {
  alias = "replica"
  mock_data "aws_region" {
    defaults = { region = "eu-west-1" }
  }
  mock_resource "aws_kms_replica_key" {
    defaults = { arn = "arn:aws:kms:eu-west-1:123456789012:key/mrk-0123", key_id = "mrk-0123" }
  }
}

variables {
  environment = "dev"
}

run "root" {
  command = apply

  assert {
    condition     = aws_kms_key.root.multi_region && aws_kms_key.root.enable_key_rotation
    error_message = "the root is multi-region and rotates"
  }

  assert {
    condition     = aws_kms_replica_key.root.primary_key_arn == aws_kms_key.root.arn && aws_kms_alias.root.name == aws_kms_alias.replica.name
    error_message = "the replica is the primary's, under the same alias"
  }

  assert {
    condition     = output.kms_key_arns_env == "arn:aws:kms:us-east-1:123456789012:key/mrk-0123,arn:aws:kms:eu-west-1:123456789012:key/mrk-0123"
    error_message = "KMS_KEY_ARNS: the primary first, then the replica"
  }

  assert {
    condition     = output.regions == ["us-east-1", "eu-west-1"] && output.control_user == "swarm-control-dev"
    error_message = "the two regions, and control's IAM user"
  }

  # The policy: Encrypt and Decrypt only, only under {scope, kek_version, org_id}, and never an
  # org: scope without its org_id.
  assert {
    condition = alltrue([
      for s in jsondecode(aws_kms_key.root.policy).Statement : s.Sid != "ControlUse" || (
        s.Action == ["kms:Encrypt", "kms:Decrypt"]
        && s.Condition["ForAllValues:StringEquals"]["kms:EncryptionContextKeys"] == ["scope", "kek_version", "org_id"]
        && contains(s.Principal.AWS, "arn:aws:iam::123456789012:user/swarm-control-dev")
      )
    ])
    error_message = "control may Encrypt and Decrypt, and only under the encryption context it uses"
  }

  # Denies: the real key let a call with no context through when these were Allow conditions.
  assert {
    condition = alltrue([
      for sid in ["ContextRequired", "NothingElseInTheContext", "OrgScopesNameTheirOrg"] :
      length([for s in jsondecode(aws_kms_key.root.policy).Statement : s if s.Sid == sid && s.Effect == "Deny"]) == 1
    ])
    error_message = "a missing context, a stray context key and an org scope with no org_id are each refused by a Deny"
  }

  assert {
    condition = anytrue([
      for s in jsondecode(aws_kms_key.root.policy).Statement : s.Sid == "OrgScopesNameTheirOrg" ? (s.Condition.StringLike["kms:EncryptionContext:scope"] == "org:*" && s.Condition.Null["kms:EncryptionContext:org_id"] == "true") : false
    ])
    error_message = "an org: scope without its org_id is refused"
  }

  assert {
    condition     = aws_kms_replica_key.root.policy == aws_kms_key.root.policy
    error_message = "the replica takes the same policy"
  }
}
