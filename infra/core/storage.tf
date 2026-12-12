# The registry's storage. The Worker binds it in api/wrangler.jsonc; the D1
# schema is applied by `cargo registry-migrate` (api/docs/runbook.md), never
# from here.

resource "cloudflare_d1_database" "registry" {
  account_id       = local.account_id
  name             = "registry"
  read_replication = { mode = "disabled" }

  lifecycle {
    prevent_destroy = true
  }
}

# prevent_destroy makes Terraform refuse a plan that deletes or replaces a
# bucket while this block stays in the configuration; it does nothing
# against the dashboard, Wrangler, or the API.
resource "cloudflare_r2_bucket" "registry" {
  for_each = toset(["archives", "uploads", "download-logs", "index"])

  account_id = local.account_id
  name       =   "registry-${each.key}"

  lifecycle {
    prevent_destroy = true
  }
}

# The Worker never deletes an upload or a download log: they expire here.
# Each write replaces a bucket's whole rule set, so every bucket keeps the
# multipart-abort rule it was created with. Rules are listed in the order
# the API returns them, which the provider compares by position.
resource "cloudflare_r2_bucket_lifecycle" "registry" {
  for_each = toset(["uploads", "download-logs"])

  account_id  = local.account_id
  bucket_name = cloudflare_r2_bucket.registry[each.key].name

  rules = [
    {
      id         = "Default Multipart Abort Rule"
      enabled    = true
      conditions = { prefix = "" }
      abort_multipart_uploads_transition = {
        condition = { type = "Age", max_age = 604800 }
      }
    },
    {
      id         = "expire-after-14-days"
      enabled    = true
      conditions = { prefix = "" }
      delete_objects_transition = {
        condition = { type = "Age", max_age = 1209600 }
      }
    },
  ]
}

# Archives and the index are permanent: no object expires.
resource "cloudflare_r2_bucket_lifecycle" "permanent" {
  for_each = toset(["archives", "index"])

  account_id  = local.account_id
  bucket_name = cloudflare_r2_bucket.registry[each.key].name

  rules = [
    {
      id         = "Default Multipart Abort Rule"
      enabled    = true
      conditions = { prefix = "" }
      abort_multipart_uploads_transition = {
        condition = { type = "Age", max_age = 604800 }
      }
    },
  ]
}
