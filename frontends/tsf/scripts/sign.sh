#!/usr/bin/env bash
# 签名钩子:给一个文件做 Authenticode 签名。build-installer.sh 和 NSIS 的 !finalize 都调它。
#   scripts/sign.sh <文件>
# 签名命令由环境变量 PINSHUO_SIGN_CMD 给,在 bash 里执行,待签文件的路径在 $PINSHUO_SIGN_FILE;命令必须原地签名。
# 例(证书和密码不进仓库,放在 CI 的密钥或本机环境里):
#   PINSHUO_SIGN_CMD='osslsigncode sign -pkcs12 "$CERT" -pass "$CERT_PASS" -h sha256 -t http://timestamp.digicert.com -in "$PINSHUO_SIGN_FILE" -out "$PINSHUO_SIGN_FILE.signed" && mv "$PINSHUO_SIGN_FILE.signed" "$PINSHUO_SIGN_FILE"'
#   PINSHUO_SIGN_CMD='jsign --storetype TRUSTEDSIGNING ... "$PINSHUO_SIGN_FILE"'      # Azure Trusted Signing
# 没设 PINSHUO_SIGN_CMD:默认只提示并放过(本机构建、没有证书);PINSHUO_REQUIRE_SIGN=1 时改为失败(发行构建用,免得发出没签名的包)。
set -euo pipefail
file=${1:?usage: sign.sh <file>}
if [ -z "${PINSHUO_SIGN_CMD:-}" ]; then
  if [ "${PINSHUO_REQUIRE_SIGN:-0}" = 1 ]; then
    echo "sign: PINSHUO_SIGN_CMD is not set but PINSHUO_REQUIRE_SIGN=1: refusing to leave $file unsigned" >&2
    exit 1
  fi
  echo "sign: PINSHUO_SIGN_CMD not set, $file stays unsigned" >&2
  exit 0
fi
PINSHUO_SIGN_FILE="$file" bash -c "$PINSHUO_SIGN_CMD"
echo "sign: signed $file" >&2
