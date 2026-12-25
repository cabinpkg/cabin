terraform {
  required_version = "~> 1.17.0"

  # Holds a run's private copy. The one state is in the operators' password
  # manager (api/README.md, "Infrastructure").
  backend "local" {}

  required_providers {
    cloudflare = {
      source  = "cloudflare/cloudflare"
      version = "5.30.0"
    }
  }
}

# Authenticates with CLOUDFLARE_API_TOKEN from the environment.
provider "cloudflare" {}

locals {
  account_id = "9c71e2a985a7a7e4746bae45cabc14b1"
  zone_id    = "a7e0d5a00e94fde2f472224f3c0dc23e"
}

# The canonical state is this workspace's. A checkout initialized without the
# state's -backend-config is on "default" and fails here instead of planning
# against an empty state of its own.
output "workspace" {
  value = terraform.workspace

  precondition {
    condition     = terraform.workspace == "cabin-core-prod"
    error_message = "Select the cabin-core-prod workspace of the canonical state: api/README.md, \"Infrastructure\"."
  }
}
