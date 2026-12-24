variable "environment" {
  description = "dev, staging or prod: names the key, its alias and control's IAM user."
  type        = string
}

variable "control_principal_arns" {
  description = "Extra principals that may use the key as control does. The IAM user this module creates is always one."
  type        = list(string)
  default     = []
}

variable "deletion_window_days" {
  description = "How long a key scheduled for deletion can still be recovered. Deleting the root destroys every KEK under it."
  type        = number
  default     = 30
}
