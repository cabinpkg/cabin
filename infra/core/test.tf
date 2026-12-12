# Temporary: an isolated database and buckets for the registry tests that
# need the real platform. A test Worker on workers.dev binds them; it is
# deployed by hand and is not part of this configuration. Remove this file,
# and that Worker, once those tests have run.
resource "cloudflare_d1_database" "test" {
  account_id       = local.account_id
  name             = "registry-test"
  read_replication = { mode = "disabled" }
}

resource "cloudflare_r2_bucket" "test" {
  for_each = toset(["archives", "uploads", "download-logs", "index"])

  account_id = local.account_id
  name       = "registry-test-${each.key}"
  # Lets the removal delete what they hold; read from state, so set from the start.
  force_destroy = true
}
