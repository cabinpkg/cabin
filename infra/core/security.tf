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

# The zone's whole custom-rules phase, in evaluation order. The refs are the
# rule ids the rules had before Terraform managed them.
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
      ref         = "4a73724ad44c4596bf811cba390e3ea5"
      description = "block-suspicious-paths"
      action      = "block"
      expression = chomp(<<-EOT
        (
          lower(http.request.uri.path) contains "/.env" or
          lower(http.request.uri.path) contains "/.git/" or
          ends_with(lower(http.request.uri.path), "/.git") or
          lower(http.request.uri.path) contains "/.aws/" or
          lower(http.request.uri.path) contains "/.next/" or
          lower(http.request.uri.path) contains "/.output/" or
          lower(http.request.uri.path) contains "/wp-" or
          ends_with(lower(http.request.uri.path), ".php") or
          lower(http.request.uri.path) contains ".php/" or
          lower(http.request.uri.path) contains "/proc/self/environ" or
          ends_with(lower(http.request.uri.path), ".tfstate") or
          ends_with(lower(http.request.uri.path), "/server.key") or
          lower(http.request.uri.path) in {
            "/firebase-credentials.json"
            "/sa.json"
            "/keys/service-account.js"
            "/keys/service-account.json"
            "/service-account.json"
            "/env.backup"
          }
        )
        EOT
      )
    },
    {
      # Machine clients must never meet a challenge: the registry routes under
      # /api/, the catalog record the cron reads, the README's demo image and
      # the BIMI logo mailbox providers fetch.
      ref         = "93574d4e3c424ff191967725ac92dfc4"
      description = "challenge-website-traffic"
      action      = "managed_challenge"
      expression = chomp(<<-EOT
        http.host eq "cabinpkg.com"
        and not cf.client.bot
        and not (
            starts_with(http.request.uri.path, "/api/")
            or http.request.uri.path in {
              "/demo.gif"
              "/bimi.svg"
              "/catalog-provenance.json"
            }
        )
        EOT
      )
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
