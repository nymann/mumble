#!/usr/bin/env bash
# Cargo runner: ad-hoc sign the main binary with a stable identifier so
# macOS TCC grants (Input Monitoring, Accessibility) survive `cargo` rebuilds,
# then exec the binary. Wired up via .cargo/config.toml.
set -euo pipefail
bin="$1"
shift
if [[ "$(basename "$bin")" == "mumble" ]]; then
    # Sign with the self-signed `mumble-dev` cert so the designated
    # requirement pins both the identifier and the cert (stable across
    # rebuilds). Required for macOS TCC (Input Monitoring) to honor the
    # grant after `cargo build` replaces the binary.
    codesign --force --sign mumble-dev \
        --identifier dev.nymann.mumble \
        "$bin" 2>/dev/null
fi
exec "$bin" "$@"
