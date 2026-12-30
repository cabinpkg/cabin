# Records Cabin owns. The custom domains' AAAA records and Email Sending's
# cf-bounce records are read-only records their services create and delete.

# Disabling or re-keying DNSSEC while the registrar still publishes the old
# DS record makes validating resolvers reject the whole zone.
resource "cloudflare_zone_dnssec" "cabinpkg_com" {
  zone_id = local.zone_id
  status  = "active"

  lifecycle {
    prevent_destroy = true
  }
}

# Fastmail receives mail for the domain.
resource "cloudflare_dns_record" "fastmail_mx" {
  for_each = { in1 = 10, in2 = 20 }

  zone_id  = local.zone_id
  name     = "cabinpkg.com"
  type     = "MX"
  content  = "${each.key}-smtp.messagingengine.com"
  priority = each.value
  ttl      = 1
  comment  = "Fastmail"
}

resource "cloudflare_dns_record" "fastmail_dkim" {
  for_each = toset(["fm1", "fm2", "fm3"])

  zone_id = local.zone_id
  name    = "${each.key}._domainkey.cabinpkg.com"
  type    = "CNAME"
  content = "${each.key}.cabinpkg.com.dkim.fmhosted.com"
  proxied = false
  ttl     = 1
  comment = "Fastmail"
}

resource "cloudflare_dns_record" "spf" {
  zone_id = local.zone_id
  name    = "cabinpkg.com"
  type    = "TXT"
  content = "\"v=spf1 include:spf.messagingengine.com -all\""
  ttl     = 1
  comment = "Fastmail"
}

# Strict alignment: Email Sending's mail passes DMARC through its d=cabinpkg.com
# DKIM signature. Reports go to Cloudflare's DMARC Management.
resource "cloudflare_dns_record" "dmarc" {
  zone_id = local.zone_id
  name    = "_dmarc.cabinpkg.com"
  type    = "TXT"
  content = "\"v=DMARC1; p=reject; adkim=s; aspf=s; rua=mailto:21d1cfb528bd41d69819c1ac51b5765d@dmarc-reports.cloudflare.net;\""
  ttl     = 1
  comment = "Fastmail & Cloudflare"
}

resource "cloudflare_dns_record" "bimi" {
  zone_id = local.zone_id
  name    = "default._bimi.cabinpkg.com"
  type    = "TXT"
  content = "\"v=BIMI1; l=https://cabinpkg.com/bimi.svg; a=;\""
  ttl     = 1
}

resource "cloudflare_dns_record" "github_domain_verification" {
  zone_id = local.zone_id
  name    = "_gh-cabinpkg-o.cabinpkg.com"
  type    = "TXT"
  content = "\"e1e710e7fa\""
  ttl     = 1
  comment = "GitHub Org Verified Domain"
}

# Cloudflare Email Sending sends the Worker's mail from noreply@cabinpkg.com.
# Email Routing stays off: cloudflare_email_routing_settings would turn it on,
# and the domain's mail is Fastmail's.
resource "cloudflare_email_sending_subdomain" "cabinpkg_com" {
  zone_id                    = local.zone_id
  name                       = "cabinpkg.com"
  preview_enabled            = false
  drop_suppressed_recipients = false

  # Enabling sending on a zone without a DMARC record publishes Cloudflare's
  # default one, and two DMARC records at one name void both.
  depends_on = [cloudflare_dns_record.dmarc]
}
