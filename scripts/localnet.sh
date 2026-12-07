#!/usr/bin/env bash
# 로컬 검증기 + D&D Pass 프로그램. 매번 깨끗한 원장으로 시작한다 (--reset).
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.local/share/solana/install/active_release/bin:$PATH"
[ -f target/deploy/ddpass.so ] || { echo "먼저 anchor build"; exit 1; }
exec solana-test-validator --reset --quiet --ledger test-ledger \
  --bpf-program DABmZLwFz58vxPSruSj1DDLjuMJzTPMbFCkWcgiD2bRC target/deploy/ddpass.so
