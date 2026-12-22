#!/usr/bin/env bash
# Run inside WSL Ubuntu by install.bat. Puts the message broker and Rust in the
# home folder and builds the alert engine. Safe to run again.
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUN="$HOME/arivien-run"
mkdir -p "$RUN/debs" "$RUN/broker"
if ! command -v gcc >/dev/null || ! command -v curl >/dev/null; then
  echo "Installing the C compiler. Ubuntu may ask for your Ubuntu password."
  sudo apt-get update -q && sudo apt-get install -y -q gcc libc6-dev curl ca-certificates
fi
if [ ! -x "$RUN/broker/usr/sbin/mosquitto" ]; then
  echo "Getting the message broker..."
  cd "$RUN/debs"
  pkgs="$(apt-get install -s --no-install-recommends mosquitto 2>/dev/null | awk '/^Inst/{print $2}')"
  if [ -z "$pkgs" ]; then
    echo "Ubuntu's package list is empty. It may ask for your Ubuntu password to refresh it."
    sudo apt-get update -q
    pkgs="$(apt-get install -s --no-install-recommends mosquitto | awk '/^Inst/{print $2}')"
  fi
  [ -n "$pkgs" ] || pkgs="mosquitto"
  apt-get download $pkgs
  for d in *.deb; do dpkg -x "$d" "$RUN/broker"; done
fi
if [ ! -x "$HOME/.cargo/bin/cargo" ]; then
  echo "Getting Rust..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --no-modify-path
fi
echo "Building the alert engine (a few minutes the first time)..."
cd "$REPO/engine"
CARGO_TARGET_DIR="$RUN/target" "$HOME/.cargo/bin/cargo" build --release --locked
echo "Engine ready."
