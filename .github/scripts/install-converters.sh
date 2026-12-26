#!/usr/bin/env bash
# Installs the programs Write converts files with, on a GitHub runner (Ubuntu 24.04, x86-64):
# LibreOffice, poppler (pdftotext) and the fonts production uses (deploy/bootstrap.sh), and the Pandoc
# version production runs (deploy/package.py has the ARM64 file of the same release).
set -euo pipefail

PANDOC_VERSION=3.12.1
# The sha256 GitHub records for this file of the release.
PANDOC_SHA256=b4217ac7c54067c442f9d4cd38bcd0c184a43f3e7053431a12263a6f92a33ba2

sudo apt-get update -qq
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
  libreoffice-writer-nogui poppler-utils fonts-dejavu-core >/dev/null

package="$RUNNER_TEMP/pandoc-$PANDOC_VERSION-1-amd64.deb"
curl -fsSL --retry 3 -o "$package" \
  "https://github.com/jgm/pandoc/releases/download/$PANDOC_VERSION/pandoc-$PANDOC_VERSION-1-amd64.deb"
echo "$PANDOC_SHA256  $package" | sha256sum --check --strict
sudo dpkg -i "$package" >/dev/null

# Say what will be used, and stop here when one is missing or is not the version meant.
pandoc --version | head -1 | tee /dev/stderr | grep -qx "pandoc $PANDOC_VERSION"
soffice --version
pdftotext -v 2>&1 | head -1
