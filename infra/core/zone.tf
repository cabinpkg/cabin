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
