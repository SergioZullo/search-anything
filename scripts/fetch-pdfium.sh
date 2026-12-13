#!/bin/bash
# Fetches only the pinned PDFium for this platform into Vendor/pdfium (out of git): the library the Rust engine's PDF
# reader loads, and what scripts/package-mac.sh puts in the app. The download, its SHA-256 check against
# scripts/vendor-checksums.json and the platform choice are fetch-vendor.sh's; this is that script told to do PDFium alone.
# Does nothing when the pinned build is already there. Needs curl, tar and python3.
set -euo pipefail
exec "$(dirname "$0")/fetch-vendor.sh" pdfium
