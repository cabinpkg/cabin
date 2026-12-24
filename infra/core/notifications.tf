variable "billing_alert_email" {
  description = "Recipient of the billing budget alerts, set through TF_VAR_billing_alert_email and never in Git."
  type        = string
  sensitive   = true

  validation {
    condition     = can(regex("^[^@\\s]+@[^@\\s]+$", var.billing_alert_email))
    error_message = "billing_alert_email must be one email address; an empty read gives an empty one."
  }
}

variable "ops_alert_email" {
  description = "Recipient of Cloudflare's other alerts, the operations address, set through TF_VAR_ops_alert_email and never in Git."
  type        = string
  sensitive   = true

  validation {
    condition     = can(regex("^[^@\\s]+@[^@\\s]+$", var.ops_alert_email))
    error_message = "ops_alert_email must be one email address; an empty read gives an empty one."
  }
}

resource "cloudflare_notification_policy" "budget_alert" {
  for_each = {
    "1"  = { name = "$1 Alert", description = null, dollars = ["1", "2", "5", "10"] }
    "5"  = { name = "$5 Alert", description = null, dollars = ["5", "10", "25", "50"] }
    "10" = { name = "Default budget alert (auto-created)", description = "Default budget alert policy automatically created by Cloudflare", dollars = ["10", "20", "50", "100"] }
  }

  account_id  = local.account_id
  name        = each.value.name
  description = each.value.description
  alert_type  = "billing_budget_alert"
  filters     = { total_spend_dollars = each.value.dollars }
  mechanisms  = { email = [{ id = var.billing_alert_email }] }
}

# Cloudflare mitigates HTTP DDoS attacks on its own; this tells the operators.
resource "cloudflare_notification_policy" "http_ddos" {
  account_id = local.account_id
  name       = "HTTP DDoS attack"
  alert_type = "dos_attack_l7"
  mechanisms = { email = [{ id = var.ops_alert_email }] }
}
