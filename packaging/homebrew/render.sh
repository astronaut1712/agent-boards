#!/bin/sh
# Writes the Homebrew tap's casks for a release, from the templates next to this script and the
# release's SHA256SUMS:
#
#   sh packaging/homebrew/render.sh VERSION SHA256SUMS TAP_DIR
#
# into TAP_DIR/Casks/agent-boards.rb (the binary, for macOS and Linux) and
# TAP_DIR/Casks/agent-notch.rb (the notch app). Casks, like Homebrew's own for prebuilt tools
# such as Codex: a formula would be held up by Homebrew's checks for building from source
# (outdated Command Line Tools stop it). REPOSITORY is where the release is (default:
# $GITHUB_REPOSITORY, else astronaut1712/agent-boards) and TAP the tap's name, which the notch
# cask needs for its dependency (default: <its owner>/tap).
set -eu

if [ $# -ne 3 ]; then
  echo "usage: $0 VERSION SHA256SUMS TAP_DIR" >&2
  exit 2
fi
version=$1 sums=$2 out=$3
here=$(cd "$(dirname "$0")" && pwd)
repository=${REPOSITORY:-${GITHUB_REPOSITORY:-astronaut1712/agent-boards}}
tap=${TAP:-${repository%%/*}/tap}

# Only what these can hold, so nothing else lands in the Ruby.
check() {
  if ! printf '%s\n' "$2" | grep -Eq "$3"; then
    echo "$0: $1 '$2' isn't valid" >&2
    exit 1
  fi
}
check version "$version" '^[0-9]+\.[0-9]+\.[0-9]+$'
check repository "$repository" '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'
check tap "$tap" '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'

# The checksum of a release file, from SHA256SUMS.
sha() {
  s=$(awk -v f="$1" '$2 == f || $2 == "*" f { print $1 }' "$sums")
  check "checksum of $1" "$s" '^[0-9a-f]{64}$'
  printf '%s' "$s"
}

render() {
  sed -e "s|@VERSION@|$version|g" \
    -e "s|@REPOSITORY@|$repository|g" \
    -e "s|@TAP@|$tap|g" \
    -e "s|@SHA256_AARCH64_APPLE_DARWIN@|$(sha agent-boards-aarch64-apple-darwin.tar.gz)|" \
    -e "s|@SHA256_X86_64_APPLE_DARWIN@|$(sha agent-boards-x86_64-apple-darwin.tar.gz)|" \
    -e "s|@SHA256_AARCH64_UNKNOWN_LINUX_MUSL@|$(sha agent-boards-aarch64-unknown-linux-musl.tar.gz)|" \
    -e "s|@SHA256_X86_64_UNKNOWN_LINUX_MUSL@|$(sha agent-boards-x86_64-unknown-linux-musl.tar.gz)|" \
    -e "s|@SHA256_AGENTNOTCH_MACOS@|$(sha AgentNotch-macos.zip)|" \
    "$1" > "$2.tmp"
  if grep -q '@[A-Z0-9_]*@' "$2.tmp"; then
    echo "$0: $2 still has a placeholder" >&2
    exit 1
  fi
  mv "$2.tmp" "$2"
}

mkdir -p "$out/Casks"
render "$here/agent-boards.rb.in" "$out/Casks/agent-boards.rb"
render "$here/agent-notch.rb.in" "$out/Casks/agent-notch.rb"
echo "agent-boards $version: $out/Casks/agent-boards.rb, $out/Casks/agent-notch.rb"
