#!/bin/bash
# zig cc wrapper for Rust's riscv64 musl target.
#
# cc-rs and rustc pass the Rust-style triple (--target=riscv64-unknown-linux-musl
# or --target riscv64gc-unknown-linux-musl, with or without the gc infix);
# zig's target parser rejects those ("UnknownOperatingSystem" — its parser has
# no "unknown" vendor position). So: rewrite every --target whose value begins
# with riscv64 to zig's own riscv64-linux-musl, and if no target flag appears
# at all (rustc's link step need not pass one), add ours. Everything else
# passes through byte-for-byte.
set -u
args=()
have_target=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --target=*)
      case "${1#--target=}" in
        riscv64*) args+=(-target riscv64-linux-musl); have_target=1 ;;
        *) args+=("$1") ;;
      esac
      ;;
    --target)
      case "${2-}" in
        riscv64*) args+=(-target riscv64-linux-musl); have_target=1; shift ;;
        *) args+=("$1") ;;
      esac
      ;;
    *) args+=("$1") ;;
  esac
  shift
done
[ "$have_target" -eq 1 ] || args+=(-target riscv64-linux-musl)
exec /opt/zig/zig cc "${args[@]}"