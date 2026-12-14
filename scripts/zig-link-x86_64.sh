#!/bin/sh
# Optional Cargo linker for portable x86-64 builds on newer Linux hosts.
set -eu
exec zig cc -target x86_64-linux-gnu.2.34 "$@"
