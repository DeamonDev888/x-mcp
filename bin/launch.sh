#!/bin/sh
set -e
cd "$(dirname "$0")/.."
[ -x target/release/x-mcp ] || cargo build --release
exec target/release/x-mcp "$@"
