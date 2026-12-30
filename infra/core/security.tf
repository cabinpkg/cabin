# Edited only here: an apply puts the list back to this one, so an address
# added in the dashboard disappears with the next apply.
resource "cloudflare_list" "banned_ips" {
  account_id = local.account_id
  name       = "banned_ips"
  kind       = "ip"
  items = [for ip in [
    "20.226.43.61",
    "34.76.33.44",
    "35.247.192.50",
    "45.138.12.6",
    "46.101.100.145",
    "93.123.109.247",
    "108.181.190.197",
    "136.69.235.33",
    "136.70.212.196",
    "141.95.145.207",
    "157.230.120.237",
    "195.178.110.159",
  ] : { ip = ip }]
}

# The zone's whole custom-rules phase, in evaluation order. The hex refs are
# the rule ids the rules had before Terraform managed them.
resource "cloudflare_ruleset" "custom_rules" {
  zone_id = local.zone_id
  name    = "default"
  kind    = "zone"
  phase   = "http_request_firewall_custom"

  rules = [
    {
      ref         = "46a1635a8d314d818e333b228b92af17"
      description = "block-banned-ips"
      action      = "block"
      expression  = format("ip.src in $%s", cloudflare_list.banned_ips.name)
    },
    {
      # A package name or version can match the inner patterns (a `wp-` name,
      # a 1.0.0-rc.php version), so they skip the paths that carry one.
      # crates/xtask-registry-guard/tests/waf.rs runs it on both kinds of path.
      ref         = "4a73724ad44c4596bf811cba390e3ea5"
      description = "block-suspicious-paths"
      action      = "block"
      expression  = chomp(file("${path.module}/rules/block-suspicious-paths.txt"))
    },
    {
      # The public hosts answer only reads of the paths their buckets serve,
      # without a query. Until the registry opens anonymous reads they serve
      # only config.json, which is public already: the read gate
      # (docs/remote-registry.md, "Read routes") covers what the buckets hold.
      # One rule carries both, since the Free plan allows five.
      # crates/xtask-registry-guard/tests/waf.rs runs each.
      ref         = "public-hosts"
      description = "public-hosts"
      action      = "block"
      expression = format(
        "(%s) or (%s)",
        chomp(file("${path.module}/rules/public-hosts.txt")),
        chomp(file("${path.module}/rules/private-alpha.txt")),
      )
    },
    {
      # Stops the archives it names on every host, ahead of the cache and the
      # Worker (api/README.md, "Block a revision"). The all-zero revision is a
      # probe no package has. crates/xtask-registry-guard/tests/waf.rs runs it.
      ref         = "blocked-revisions"
      description = "blocked-revisions"
      action      = "block"
      expression  = chomp(file("${path.module}/rules/blocked-revisions.txt"))
    },
    {
      # Machine clients must never meet a challenge: the registry routes under
      # /api/, the catalog record the cron reads, the README's demo image, the
      # BIMI logo mailbox providers fetch and the notices the assets link to.
      # Nor may a reader without scripts who looks for the rules or a contact:
      # the policies, at the address the links use and the one it redirects to,
      # and security.txt. A page that opens without the check earns no pass for
      # the files behind it, so the site's build output (/_astro/) and its logo
      # open too.
      # crates/xtask-registry-guard/tests/waf.rs runs it.
      ref         = "93574d4e3c424ff191967725ac92dfc4"
      description = "challenge-website-traffic"
      action      = "managed_challenge"
      expression  = chomp(file("${path.module}/rules/challenge-website-traffic.txt"))
    },
  ]
}

# The Free plan's one rate limiting rule. Its period and mitigation timeout
# are fixed at 10 seconds.
resource "cloudflare_ruleset" "rate_limiting" {
  zone_id = local.zone_id
  name    = "default"
  kind    = "zone"
  phase   = "http_ratelimit"

  rules = [
    {
      ref         = "29a97922445f458a95c3de9d4437c45c"
      description = "api-rate-limit"
      action      = "block"
      expression  = "(starts_with(http.request.uri.path, \"/api/\"))"
      ratelimit = {
        characteristics     = ["ip.src", "cf.colo.id"]
        period              = 10
        requests_per_period = 50
        mitigation_timeout  = 10
      }
    },
  ]
}

# Bot Fight Mode challenged the registry's machine clients, and the Free plan
# cannot exempt hosts or paths from it.
resource "cloudflare_bot_management" "cabinpkg_com" {
  zone_id    = local.zone_id
  fight_mode = false
}

resource "cloudflare_managed_transforms" "cabinpkg_com" {
  zone_id                 = local.zone_id
  managed_request_headers = []
  managed_response_headers = [
    { id = "remove_x-powered-by_header", enabled = true },
  ]
}
