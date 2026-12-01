#!/usr/bin/env bash
# Print a release's maturity stage from its version.
#
#   packaging/stage.sh label <version>       Pre-alpha, Alpha, Beta, Release candidate, or nothing
#   packaging/stage.sh prerelease <version>  true or false
#
# Keep in step with `stage` in crates/kiln-app/src/update/release.rs.
set -euo pipefail

what=$1
version=$2
core=${version%%[-+]*}
suffix=
[[ $version == *-* ]] && suffix=${version#*-}
suffix=${suffix%%+*}

label=
case ${suffix%%.*} in
  alpha) label=Alpha ;;
  beta) label=Beta ;;
  rc) label="Release candidate" ;;
  "")
    case $core in
      0.0.*) label=Pre-alpha ;;
      0.*) label=Alpha ;;
    esac
    ;;
  *) echo "unsupported pre-release $version" >&2; exit 1 ;;
esac

case $what in
  label) echo "$label" ;;
  prerelease) [[ -n $label ]] && echo true || echo false ;;
  *) echo "unknown query $what" >&2; exit 1 ;;
esac
