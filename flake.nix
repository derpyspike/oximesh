# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
{
  # The OxiMesh build environment, the same on a laptop and in CI:
  #
  #   nix develop                       # a shell with everything
  #   nix develop -c esp-toolchain      # once: the Xtensa toolchain (espup)
  #   nix develop -c cargo xtask release --defaults spain
  #
  # Rust comes through rustup, as rust-toolchain.toml pins it (1.95.0 for
  # the host and nRF52). The ESP32-S3 needs Espressif's Xtensa Rust and GCC,
  # which nixpkgs does not have: `esp-toolchain` installs the pinned version
  # with espup into ~/.rustup/toolchains/esp, where xtask finds it.
  description = "OxiMesh: a multiprotocol LoRa mesh firmware in Rust and Embassy";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      # The Xtensa toolchain the images are built with (`rustc +esp`:
      # 1.97.0-nightly, GCC esp-15.2.0_20250920).
      espToolchainVersion = "1.97.0.0";
    in
    {
      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.rustup
            pkgs.espup
            pkgs.espflash
            pkgs.git
            pkgs.coreutils
            pkgs.gcc
            pkgs.pkg-config
            pkgs.protobuf
            pkgs.python3
            (pkgs.writeShellScriptBin "esp-toolchain" ''
              # Installs (or keeps) the pinned Xtensa toolchain for the ESP32-S3.
              if rustup run esp rustc --version 2>/dev/null | grep -q "(${espToolchainVersion})"; then
                echo "esp toolchain ${espToolchainVersion} already installed"
                exit 0
              fi
              exec espup install --targets esp32s3 --toolchain-version ${espToolchainVersion}
            '')
          ];
          shellHook = ''
            rustup show active-toolchain >/dev/null 2>&1 || rustup toolchain install
            if ! rustup run esp rustc --version >/dev/null 2>&1; then
              echo "OxiMesh: no esp toolchain yet; run 'esp-toolchain' once for the ESP32-S3 boards."
            fi
          '';
        };
      });
    };
}
