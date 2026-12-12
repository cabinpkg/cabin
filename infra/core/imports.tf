# Brings the resources that existed before Terraform into the state. Remove
# this file once the first apply has imported them. The bucket lifecycles have
# no import: the first apply writes the same rules over them.

import {
  to = cloudflare_list.banned_ips
  id = "${local.account_id}/ce1b4b1fb9a14362b40268f07a9ec607"
}

import {
  to = cloudflare_ruleset.custom_rules
  id = "zones/${local.zone_id}/33789d396abc4ee1b12e4e095df19259"
}

import {
  to = cloudflare_ruleset.rate_limiting
  id = "zones/${local.zone_id}/cb3b55bef8e0432bbeff5e729f943a18"
}

import {
  to = cloudflare_bot_management.cabinpkg_com
  id = local.zone_id
}

import {
  to = cloudflare_managed_transforms.cabinpkg_com
  id = local.zone_id
}

import {
  to = cloudflare_zone_dnssec.cabinpkg_com
  id = local.zone_id
}

import {
  for_each = {
    in1 = "fd202e22e10eeae900d7a048df248a33"
    in2 = "9bae0af73895ac0a06b1febe51c15189"
  }
  to = cloudflare_dns_record.fastmail_mx[each.key]
  id = "${local.zone_id}/${each.value}"
}

import {
  for_each = {
    fm1 = "09f0e5b99d4cb94b73f944472483e29a"
    fm2 = "60b08114ed5a5b44ed2444d70ab01575"
    fm3 = "e2122bca714bb557d50ddd8df96fffd0"
  }
  to = cloudflare_dns_record.fastmail_dkim[each.key]
  id = "${local.zone_id}/${each.value}"
}

import {
  to = cloudflare_dns_record.spf
  id = "${local.zone_id}/c74146118a70bb3970e0b4c414838855"
}

import {
  to = cloudflare_dns_record.dmarc
  id = "${local.zone_id}/add418729f537f3ffde8bfe0441d27d9"
}

import {
  to = cloudflare_dns_record.bimi
  id = "${local.zone_id}/7457e95daa06d9ccf041b899c8c3ec90"
}

import {
  to = cloudflare_dns_record.github_domain_verification
  id = "${local.zone_id}/8f9a50a62cba52a7d8654838279e513a"
}

import {
  to = cloudflare_email_sending_subdomain.cabinpkg_com
  id = "${local.zone_id}/d29100fe300843a9854adef46236ca15"
}

import {
  for_each = local.zone_settings
  to       = cloudflare_zone_setting.cabinpkg_com[each.key]
  id       = "${local.zone_id}/${each.key}"
}

import {
  to = cloudflare_tiered_cache.cabinpkg_com
  id = local.zone_id
}

import {
  to = cloudflare_d1_database.registry
  id = "${local.account_id}/7d9e918c-825c-45b2-8d7e-2c8dbf0d7279"
}

import {
  for_each = toset(["archives", "uploads", "download-logs", "index"])
  to       = cloudflare_r2_bucket.registry[each.key]
  id       = "${local.account_id}/registry-${each.key}/default"
}

import {
  for_each = {
    "1"  = "4a3e108ed5d242669802eaf7b16977b7"
    "5"  = "f0a0e5c41d1e426499a2edfae335e855"
    "10" = "ea1df09c8cb844d6a85c9e3221afe4d0"
  }
  to = cloudflare_notification_policy.budget_alert[each.key]
  id = "${local.account_id}/${each.value}"
}
