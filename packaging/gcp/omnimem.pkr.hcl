# OmniMem's Google Compute Engine image: Debian 13, the server .deb, the
# embedding model already downloaded, and packaging/cloud's first-boot setup,
# which gives each instance its own MCP token. It is the Amazon Machine Image
# (packaging/aws) built on Google instead. scripts/gce-package.sh runs this
# and then tests the image; nothing here is specific to one release.
packer {
  required_plugins {
    googlecompute = {
      source  = "github.com/hashicorp/googlecompute"
      version = "~> 1.1"
    }
  }
}

variable "version" {
  type = string
}

# arm64 or amd64, as Debian and the .deb spell it.
variable "arch" {
  type = string
}

variable "deb" {
  type = string
}

variable "project" {
  type = string
}

# Tau T2A, the arm64 machine built on here, is only in us-central1,
# europe-west4 and asia-southeast1. The image itself is global.
variable "zone" {
  type = string
}

# The family the image joins: `--image-family` then means the newest one in
# it. scripts/gce-package.sh keeps pre-releases in a family of their own.
variable "family" {
  type = string
}

# The network tag the build instance carries, which the script's firewall
# rule lets SSH in to.
variable "tag" {
  type = string
}

# A network and subnetwork to build in, for a project with no default
# network. Empty uses the default.
variable "network" {
  type    = string
  default = ""
}

variable "subnetwork" {
  type    = string
  default = ""
}

locals {
  machine_type  = var.arch == "arm64" ? "t2a-standard-1" : "e2-small"
  source_family = var.arch == "arm64" ? "debian-13-arm64" : "debian-13"
  stamp         = formatdate("YYYYMMDD-hhmm", timestamp())
  # Google's names and labels take lower-case letters, digits and hyphens:
  # 7.3.0-rc1 is 7-3-0-rc1 there.
  version = lower(regex_replace(var.version, "[^0-9A-Za-z]+", "-"))
}

source "googlecompute" "omnimem" {
  project_id   = var.project
  zone         = var.zone
  machine_type = local.machine_type
  disk_size    = 10
  disk_type    = "pd-balanced"

  # Debian's own images, from Google's debian-cloud project.
  source_image_family     = local.source_family
  source_image_project_id = ["debian-cloud"]

  network    = var.network == "" ? null : var.network
  subnetwork = var.subnetwork == "" ? null : var.subnetwork
  tags       = [var.tag]
  labels = {
    purpose = "omnimem-image-build"
  }

  # Packer signs in with a key of its own in the instance's metadata, as a
  # user the guest agent makes for it. OS Login would ignore that key, and
  # the project's own keys have no business on a build.
  ssh_username = "packer"
  metadata = {
    enable-oslogin         = "FALSE"
    block-project-ssh-keys = "TRUE"
  }
  # The build needs nothing from Google's APIs, so it gets no service
  # account, and whoever runs this needs no right to act as one.
  disable_default_service_account = true

  image_name        = "omnimem-${local.version}-${var.arch}-${local.stamp}"
  image_family      = var.family
  image_description = "OmniMem ${var.version}, self-hosted semantic memory for AI agents, on Debian 13 (${var.arch})"
  image_labels = {
    omnimem-version = local.version
    arch            = var.arch
  }
}

build {
  sources = ["source.googlecompute.omnimem"]

  provisioner "shell" {
    inline = ["mkdir -m 0700 /tmp/omnimem-image"]
  }
  provisioner "file" {
    source      = var.deb
    destination = "/tmp/omnimem-image/omnimem.deb"
  }
  provisioner "file" {
    source      = "${path.root}/provision.sh"
    destination = "/tmp/omnimem-image/provision.sh"
  }
  provisioner "shell" {
    inline = ["sudo sh /tmp/omnimem-image/provision.sh"]
    # provision.sh ends by deleting the user Packer signed in as, so there
    # is nobody left to tidy the script away. /tmp is in memory on Debian 13.
    skip_clean = true
  }
}
