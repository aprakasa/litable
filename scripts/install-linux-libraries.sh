#!/usr/bin/env bash
# Installs what Litable needs to build on Debian and Ubuntu.
set -euo pipefail

sudo apt-get update
sudo apt-get install --yes --no-install-recommends \
    gcc g++ pkg-config libfontconfig-dev
