#!/bin/sh
# CI runs these tools on Linux x86-64. Check archives before extraction.
set -eu
: "${RUNNER_TEMP:?}"
install_tool() {
  path=$1
  checksum=$2
  binary=$3
  archive="$RUNNER_TEMP/$binary.tar.gz"
  curl -fsSL --retry 3 "https://github.com/$path" -o "$archive"
  echo "$checksum  $archive" | sha256sum -c -
  tar -xOzf "$archive" "${4:-$binary}" > "$RUNNER_TEMP/$binary"
  chmod 755 "$RUNNER_TEMP/$binary"
}
case "$1" in
  policy)
    install_tool EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz \
      f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c cargo-deny cargo-deny-0.22.3-x86_64-unknown-linux-musl/cargo-deny
    install_tool rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz \
      8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8 actionlint
    install_tool zizmorcore/zizmor/releases/download/v1.33.1/zizmor-x86_64-unknown-linux-gnu.tar.gz \
      3e6a301c7a820a2501915f5a9de8c0486da82bdec7965f068477538a98743d43 zizmor
    ;;
  image)
    install_tool aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-64bit.tar.gz \
      c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6 trivy
    ;;
  *) exit 2 ;;
esac
