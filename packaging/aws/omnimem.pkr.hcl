# OmniMem's Amazon Machine Image: Debian 13, the server .deb, the embedding
# model already downloaded, and packaging/cloud's first-boot setup, which
# gives each instance its own MCP token. scripts/ami-package.sh runs this and
# then tests the image; nothing here is specific to one release.
packer {
  required_plugins {
    amazon = {
      source  = "github.com/hashicorp/amazon"
      version = "~> 1.3"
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

variable "cloud_dir" {
  type = string
}

variable "region" {
  type = string
}

# A public subnet to build in, for an account with no default VPC. Empty
# uses the default VPC.
variable "subnet" {
  type    = string
  default = ""
}

locals {
  instance_type = var.arch == "arm64" ? "t4g.small" : "t3.small"
  stamp         = formatdate("YYYYMMDD-hhmm", timestamp())
}

source "amazon-ebs" "omnimem" {
  region        = var.region
  instance_type = local.instance_type
  ssh_username  = "admin"

  subnet_id                   = var.subnet == "" ? null : var.subnet
  associate_public_ip_address = var.subnet == "" ? null : true

  # Debian's own images, from Debian's account.
  source_ami_filter {
    owners      = ["136693071363"]
    most_recent = true
    filters = {
      name                = "debian-13-${var.arch}-*"
      virtualization-type = "hvm"
      root-device-type    = "ebs"
    }
  }

  ami_name        = "omnimem-${var.version}-${var.arch}-${local.stamp}"
  ami_description = "OmniMem ${var.version}, self-hosted semantic memory for AI agents, on Debian 13 (${var.arch})"
  # Instances launched from it must use IMDSv2 unless the launch says otherwise.
  imds_support = "v2.0"
  ena_support  = true

  metadata_options {
    http_tokens = "required"
  }

  tags = {
    Name    = "omnimem-${var.version}-${var.arch}"
    Version = var.version
  }
}

build {
  sources = ["source.amazon-ebs.omnimem"]

  provisioner "shell" {
    inline = ["mkdir -p /tmp/omnimem-ami/cloud"]
  }
  provisioner "file" {
    source      = var.deb
    destination = "/tmp/omnimem-ami/omnimem.deb"
  }
  provisioner "file" {
    source      = "${var.cloud_dir}/"
    destination = "/tmp/omnimem-ami/cloud"
  }
  provisioner "file" {
    source      = "${path.root}/provision.sh"
    destination = "/tmp/omnimem-ami/provision.sh"
  }
  provisioner "shell" {
    inline = ["sudo sh /tmp/omnimem-ami/provision.sh"]
  }
}
