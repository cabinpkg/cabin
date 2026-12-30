variable "logpush_r2_access_key_id" {
  description = "Access key id of the R2 token the Logpush job writes with, set through TF_VAR_logpush_r2_access_key_id and never in Git."
  type        = string
  sensitive   = true
}

variable "logpush_r2_secret_access_key" {
  description = "Secret of that R2 token, set through TF_VAR_logpush_r2_secret_access_key and never in Git."
  type        = string
  sensitive   = true
}

# The archives host's requests, which the Worker counts downloads from. The
# Worker relies on every setting here and on this being the only such job
# (api/src/download_log.rs).
resource "cloudflare_logpush_job" "download_logs" {
  zone_id = local.zone_id
  name    = "download-logs"
  dataset = "http_requests"
  enabled = true
  # A request with a query is never a download, and a visitor can put anything
  # into one: it is not kept.
  filter = jsonencode({
    where = {
      and = [
        { key = "ClientRequestHost", operator = "eq", value = "static.cabinpkg.com" },
        { key = "ClientRequestURI", operator = "!contains", value = "?" },
      ]
    }
  })
  # A request Cloudflare mitigates as an attack is not a download.
  filter_attack_traffic = true
  destination_conf = format(
    "r2://%s/{DATE}?account-id=%s&access-key-id=%s&secret-access-key=%s",
    cloudflare_r2_bucket.registry["download-logs"].name,
    local.account_id,
    var.logpush_r2_access_key_id,
    var.logpush_r2_secret_access_key,
  )
  max_upload_bytes            = 5000000
  max_upload_records          = 10000
  max_upload_interval_seconds = 300
  output_options = {
    field_names = [
      "ClientRequestHost",
      "ClientRequestMethod",
      "ClientRequestSource",
      "ClientRequestURI",
      "ClientRequestUserAgent",
      "EdgeResponseStatus",
      "EdgeStartTimestamp",
    ]
    output_type      = "ndjson"
    sample_rate      = 1
    timestamp_format = "unixnano"
  }
}
