#!/usr/bin/env bash
# Exercise the updater with isolated host paths and simulated Docker and curl.
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
report_directory=${1:?usage: test-host-updater.sh REPORT_DIRECTORY}
sandbox=$(mktemp -d -- "$report_directory/host-updater.XXXXXX")
cleanup() {
  if (( $? == 0 )); then
    rm -rf -- "$sandbox"
  else
    printf 'Host simulation files: %s\n' "$sandbox" >&2
  fi
}
trap cleanup EXIT

mkdir -p "$sandbox/bin" "$sandbox/scratch"
export TMPDIR=$sandbox/scratch
export PATH="$sandbox/bin:$PATH"
unset ARBITERN_RELEASE_CHANNEL ARBITERN_RELEASE_MANIFEST_URL

cat >"$sandbox/bin/docker" <<'MOCK'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$DOCKER_LOG"
MOCK
cat >"$sandbox/bin/curl" <<'MOCK'
#!/usr/bin/env bash
set -eu
url= destination=
while (($#)); do
  case "$1" in
    http*) url=$1 ;;
    -o) shift; destination=$1 ;;
  esac
  shift
done
printf '%s\n' "$url" >>"$CURL_LOG"
case "$url" in
  */api/v1/health) exit 0 ;;
  */latest.json\?*|*/latest-rc.json\?*)
    printf '{"version":"%s","image":"ghcr.io/arbitern-labs/arbitern:v%s"}\n' \
      "$MANIFEST_VERSION" "$MANIFEST_VERSION" >"$destination"
    ;;
  *) exit 1 ;;
esac
MOCK
# The updater adjusts fixture ownership when restoring data. Only request
# ownership needs to be real because the updater verifies it with fstat.
printf '#!/usr/bin/env bash\nexit 0\n' >"$sandbox/bin/chown"
chmod +x "$sandbox/bin/"*

exercise() {
  local name=$1 channel=$2 current=$3 target=$4 expected=$5 manifest=${6:-}
  local host=$sandbox/$name
  local state=$host/state
  local env_file=$host/arbitern.env
  export CURL_LOG=$host/curl.log DOCKER_LOG=$host/docker.log MANIFEST_VERSION=$target
  mkdir -p "$state/data" "$state/update" "$state/backups" "$host/opt"
  : >"$CURL_LOG"
  : >"$DOCKER_LOG"
  printf 'ARBITERN_VERSION=v%s\n' "$current" >"$env_file"
  if [[ -n "$channel" ]]; then
    printf 'ARBITERN_RELEASE_CHANNEL=%s\n' "$channel" >>"$env_file"
  fi
  printf '%s\n' "$target" >"$state/update/request"
  if (( EUID == 0 )); then
    command /usr/bin/chown 10001:10001 "$state/update/request"
  else
    sudo -n /usr/bin/chown 10001:10001 "$state/update/request"
  fi

  python3 - "$repo/deploy/arbitern-update" "$host" >"$host/updater" <<'PY'
from pathlib import Path
from shlex import quote
import sys

source, host = (Path(value).resolve() for value in sys.argv[1:])
paths = {
    "ROOT": host / "opt",
    "STATE": host / "state",
    "ENV_FILE": host / "arbitern.env",
}
for line in source.read_text().splitlines():
    key = line.partition("=")[0]
    if key in paths:
        line = f"{key}={quote(str(paths[key]))}"
    print(line.replace("/run/arbitern-update.lock", quote(str(host / "update.lock"))))
PY

  local result=0
  bash "$host/updater" >"$host/updater.log" 2>&1 || result=$?
  [[ ! -e "$state/update/request" ]]
  rg -qxF "ARBITERN_VERSION=v$expected" "$env_file"
  if [[ -z "$manifest" ]]; then
    [[ "$result" == 1 && ! -s "$CURL_LOG" && ! -s "$DOCKER_LOG" ]]
  else
    [[ "$result" == 0 ]]
    rg -qF "$manifest?" "$CURL_LOG"
    python3 - "$state/update/status.json" "$expected" <<'PY'
import json
from pathlib import Path
import sys

status = json.loads(Path(sys.argv[1]).read_text())
assert status["phase"] == "done" and status["version"] == sys.argv[2], status
PY
    if [[ "$expected" == "$target" ]]; then
      rg -qxF "pull ghcr.io/arbitern-labs/arbitern:v$target" "$DOCKER_LOG"
    else
      ! rg -q '^pull ' "$DOCKER_LOG" || return 1
    fi
  fi
  printf 'PASS %s\n' "$name"
}

exercise stable-final '' 1.1.0 1.2.0 1.2.0 /releases/latest/download/latest.json
exercise stable-refuses-rc stable 1.2.0 1.2.0-rc.1 1.2.0
exercise rc-upgrade rc 1.2.0-rc.1 1.2.0-rc.2 1.2.0-rc.2 /releases/download/rc-channel/latest-rc.json
exercise rc-stale rc 1.2.0-rc.2 1.2.0-rc.1 1.2.0-rc.2 /releases/download/rc-channel/latest-rc.json
