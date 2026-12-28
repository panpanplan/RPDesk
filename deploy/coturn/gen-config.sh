#!/usr/bin/env bash
# 从 .env 生成 coturn 配置（coturn 不自行展开环境变量）。
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; source .env; set +a

: "${TURN_TLS_PORT:=5349}"
export TURN_TLS_PORT

# 可选的 443/TLS 额外监听行：仅当显式设置 TURN_ALT_TLS_PORT 时启用，
# 避免在未准备好 443（端口冲突/无权限）的主机上写入无效配置。
if [ -n "${TURN_ALT_TLS_PORT:-}" ]; then
  export TURN_ALT_TLS_LINE="alt-tls-listening-port=${TURN_ALT_TLS_PORT}"
else
  export TURN_ALT_TLS_LINE=""
fi

envsubst < coturn/turnserver.conf.template > coturn/turnserver.conf
echo "generated coturn/turnserver.conf (tls=${TURN_TLS_PORT}, alt_tls=${TURN_ALT_TLS_PORT:-off})"
