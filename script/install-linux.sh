#!/usr/bin/env bash
# Build dependencies for Lodestone on Ubuntu 24.04 (GPUI: Wayland/X11, Vulkan, fonts, audio).
set -euo pipefail
sudo apt-get update
sudo apt-get install -y \
  build-essential clang cmake pkg-config git curl \
  libasound2-dev libfontconfig-dev libfreetype-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libx11-dev libx11-xcb-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libvulkan1 libvulkan-dev mesa-vulkan-drivers \
  libssl-dev libzstd-dev libdbus-1-dev libsqlite3-dev
