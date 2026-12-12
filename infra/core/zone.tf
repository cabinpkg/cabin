# The settings Cabin sets explicitly; the others are left to Cloudflare.
locals {
  zone_settings = {
    always_online       = "on"
    always_use_https    = "on"
    hotlink_protection  = "on"
    ipv6                = "on"
    replace_insecure_js = "on"
    websockets          = "off"
  }
}

resource "cloudflare_zone_setting" "cabinpkg_com" {
  for_each = local.zone_settings

  zone_id    = local.zone_id
  setting_id = each.key
  value      = each.value
}

# Smart tiered cache topology.
resource "cloudflare_tiered_cache" "cabinpkg_com" {
  zone_id = local.zone_id
  value   = "on"
}

# The edge keeps the public hosts' responses for as long as each object's own
# Cache-Control says (api/src/publication.rs); JSON is not cached without this
# rule. A 404 is never kept, so a placed archive or document is served at once.
resource "cloudflare_ruleset" "cache_rules" {
  zone_id = local.zone_id
  name    = "default"
  kind    = "zone"
  phase   = "http_request_cache_settings"

  rules = [
    {
      ref         = "public-hosts-cache"
      description = "public-hosts-cache"
      action      = "set_cache_settings"
      expression  = "http.host in {\"index.cabinpkg.com\" \"static.cabinpkg.com\"}"
      action_parameters = {
        cache = true
        edge_ttl = {
          mode            = "respect_origin"
          status_code_ttl = [{ status_code = 404, value = -1 }]
        }
        browser_ttl = { mode = "respect_origin" }
      }
    },
  ]
}
