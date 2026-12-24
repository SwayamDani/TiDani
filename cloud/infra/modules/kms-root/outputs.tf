output "key_arns" {
  description = "KMS_KEY_ARNS for control: the primary first, then the replica."
  value       = [aws_kms_key.root.arn, aws_kms_replica_key.root.arn]
}

output "kms_key_arns_env" {
  description = "The same, as the comma-separated value control's KMS_KEY_ARNS takes."
  value       = join(",", [aws_kms_key.root.arn, aws_kms_replica_key.root.arn])
}

output "regions" {
  value = [data.aws_region.primary.region, data.aws_region.replica.region]
}

output "control_user_arn" {
  description = "Control's KMS_PRINCIPAL_ARN: the only principal its CloudTrail check allows to decrypt."
  value       = aws_iam_user.control.arn
}

output "control_user" {
  description = "The IAM user whose access key control uses."
  value       = aws_iam_user.control.name
}
