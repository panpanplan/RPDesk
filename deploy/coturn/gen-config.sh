#!/usr/bin/env bash
# 从 .env 生成 coturn 配置（coturn 不自行展开环境变量）。
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; source .env; set +a
envsubst < coturn/turnserver.conf.template > coturn/turnserver.conf
echo "generated coturn/turnserver.conf"