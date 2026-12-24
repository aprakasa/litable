#!/usr/bin/env bash
# Installs what GPUI needs to build on Debian and Ubuntu.
set -euo pipefail

sudo apt-get update
sudo apt-get install --yes --no-install-recommends \
    clang gcc g++ pkg-config \
    libfontconfig-dev libssl-dev libvulkan1 libwayland-dev \
    libx11-xcb-dev libxkbcommon-x11-dev libzstd-dev
