# The registry's storage. The Worker binds it in api/wrangler.jsonc; the D1
# schema is applied by `cargo registry-migrate` (api/README.md), never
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
  name       = "registry-${each.key}"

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

# The public hosts: index.cabinpkg.com serves the index and
# static.cabinpkg.com/archives/ the archives, with no Worker in the way.
# Whatever these buckets hold is public through them.
resource "cloudflare_r2_custom_domain" "public" {
  for_each = {
    index    = "index.cabinpkg.com"
    archives = "static.cabinpkg.com"
  }

  account_id  = local.account_id
  zone_id     = local.zone_id
  bucket_name = cloudflare_r2_bucket.registry[each.key].name
  domain      = each.value
  enabled     = true
  min_tls     = "1.2"

  # Never serve before the WAF rules that limit what the hosts answer.
  depends_on = [cloudflare_ruleset.custom_rules]
}

# The website's source viewer range-reads archives from the browser, without
# credentials (website/src/scripts/source.ts). The edge's cache key includes
# the Origin header, so a copy cached for the CLI never answers the viewer.
resource "cloudflare_r2_bucket_cors" "archives" {
  account_id  = local.account_id
  bucket_name = cloudflare_r2_bucket.registry["archives"].name

  rules = [
    {
      id = "source-viewer"
      allowed = {
        origins = ["https://cabinpkg.com"]
        methods = ["GET", "HEAD"]
        headers = ["range"]
      }
      expose_headers  = ["Content-Range", "Accept-Ranges", "ETag"]
      max_age_seconds = 86400
    },
  ]
}

# An archive's key never names other bytes: the lock refuses overwriting or
# deleting any archive and leaves new keys writable. Deleting an archive (a
# takedown or a wipe) first needs a plan that leaves `rules` empty: Terraform
# cannot destroy the lock, so removing this block leaves the rule in force.
resource "cloudflare_r2_bucket_lock" "archives" {
  account_id  = local.account_id
  bucket_name = cloudflare_r2_bucket.registry["archives"].name

  rules = [
    {
      id        = "immutable-archives"
      enabled   = true
      prefix    = ""
      condition = { type = "Indefinite" }
    },
  ]
}
