#!/usr/bin/env bash
# Install the released Docker image and the root-owned host update boundary.
# This script is intended to be piped to bash by a root operator.
set -euo pipefail

REPOSITORY=Arbitern-labs/Arbitern
CHANNEL=${ARBITERN_RELEASE_CHANNEL:-stable}
MANIFEST_OVERRIDE=${ARBITERN_RELEASE_MANIFEST_URL:-}
RELEASE_BASE_URL=https://github.com/${REPOSITORY}/releases/download
ROOT=/opt/arbitern
STATE=/var/lib/arbitern
DATA=$STATE/data
UPDATE_DIR=$STATE/update
BACKUPS=$STATE/backups
ENV_DIR=/etc/arbitern
ENV_FILE=$ENV_DIR/arbitern.env
COMPOSE_FILE=$ROOT/docker-compose.yml
HEALTH_URL=http://127.0.0.1:8888/api/v1/health

say() { echo "[arbitern] $*"; }
fail() { echo "[arbitern] ERROR: $*" >&2; exit 1; }

case "$CHANNEL" in
  stable) DEFAULT_MANIFEST_URL=https://github.com/${REPOSITORY}/releases/latest/download/latest.json ;;
  rc) DEFAULT_MANIFEST_URL=$RELEASE_BASE_URL/rc-channel/latest-rc.json ;;
  *) fail "ARBITERN_RELEASE_CHANNEL must be stable or rc" ;;
esac

[ "$(id -u)" -eq 0 ] || fail "run as root: curl -fsSL <install.sh url> | sudo bash"
if ! command -v systemctl >/dev/null 2>&1 || [ ! -d /run/systemd/system ]; then
  fail "systemd is required"
fi
case "$(uname -m)" in
  x86_64|amd64) ;;
  *) fail "only amd64 is supported (this machine: $(uname -m))" ;;
esac
# shellcheck source=/etc/os-release
os_id=$(sed -n 's/^ID=//p' /etc/os-release 2>/dev/null | tr -d '"')
pretty_name=$(sed -n 's/^PRETTY_NAME=//p' /etc/os-release 2>/dev/null | tr -d '"')
case "$os_id" in
  debian|ubuntu) ;;
  *) say "WARNING: Debian/Ubuntu is the supported platform (this system: ${pretty_name:-unknown}); continuing anyway." >&2 ;;
esac

if ! command -v curl >/dev/null 2>&1 || ! command -v python3 >/dev/null 2>&1 || ! command -v flock >/dev/null 2>&1; then
  command -v apt-get >/dev/null 2>&1 || fail "curl and python3 are required"
  say "Installing curl, certificates and Python for release manifest checks ..."
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq ca-certificates curl python3 util-linux >/dev/null
fi
exec 9>/run/arbitern-update.lock
flock 9
if [ -z "$MANIFEST_OVERRIDE" ] && [ -f "$ENV_FILE" ]; then
  previous_channel=$(sed -n 's/^ARBITERN_RELEASE_CHANNEL=//p' "$ENV_FILE" | tail -n1)
  if [ "${previous_channel:-stable}" = "$CHANNEL" ]; then
    MANIFEST_OVERRIDE=$(sed -n 's/^ARBITERN_RELEASE_MANIFEST_URL=//p' "$ENV_FILE" | tail -n1)
  fi
fi
MANIFEST_URL=${MANIFEST_OVERRIDE:-$DEFAULT_MANIFEST_URL}

if ! command -v docker >/dev/null 2>&1 || ! docker compose version >/dev/null 2>&1; then
  command -v apt-get >/dev/null 2>&1 || fail "Docker Engine and the Compose plugin are required"
  say "Docker Engine or the Compose plugin is missing; installing Docker with the official convenience script ..."
  curl -fsSL https://get.docker.com | sh
fi
if ! docker compose version >/dev/null 2>&1; then
  command -v apt-get >/dev/null 2>&1 || fail "Docker Compose plugin is missing"
  say "Installing the Docker Compose plugin ..."
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq docker-compose-plugin >/dev/null
fi
systemctl enable --now docker >/dev/null 2>&1 || true

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
manifest=$tmp/latest.json
manifest_query_separator='?'
case "$MANIFEST_URL" in *\?*) manifest_query_separator='&';; esac
curl -fsSL --retry 3 -H 'Cache-Control: no-cache' \
  --connect-timeout 10 --max-time 60 \
  "${MANIFEST_URL}${manifest_query_separator}t=$(date +%s)" -o "$manifest"
version=$(python3 - "$manifest" "$CHANNEL" <<'PY'
import json, re, sys

try:
    document = json.load(open(sys.argv[1], encoding="utf-8"))
    version = document["version"]
    image = document["image"]
except (OSError, ValueError, KeyError, TypeError) as error:
    raise SystemExit(f"invalid release manifest: {error}")
number = r"(?:0|[1-9][0-9]*)"
pattern = rf"{number}\.{number}\.{number}"
if sys.argv[2] == "rc":
    pattern += rf"(?:-rc\.{number})?"
if not isinstance(version, str) or not re.fullmatch(pattern, version):
    raise SystemExit("invalid release manifest version")
expected = f"ghcr.io/arbitern-labs/arbitern:v{version}"
if image != expected:
    raise SystemExit("release manifest image does not match its version")
print(version)
PY
)
tag="v${version}"

mkdir -p "$ROOT" "$DATA" "$UPDATE_DIR" "$BACKUPS" "$ENV_DIR"
install -d -m 0755 "$ROOT"
chown 10001:10001 "$DATA"
chmod 0700 "$DATA"
chown root:10001 "$UPDATE_DIR"
chmod 1770 "$UPDATE_DIR"
chown root:root "$BACKUPS"
chmod 0700 "$BACKUPS"
chmod 0755 "$ENV_DIR"

download_asset() {
  local name=$1 destination=$2
  say "Downloading release asset ${name} ..."
  curl -fsSL --retry 3 --connect-timeout 10 --max-time 60 -o "$destination" "${RELEASE_BASE_URL}/${tag}/${name}"
}

download_asset docker-compose.yml "$tmp/docker-compose.yml"
download_asset arbitern-update "$tmp/arbitern-update"
download_asset arbitern-update.path "$tmp/arbitern-update.path"
download_asset arbitern-update.service "$tmp/arbitern-update.service"
install -m 0644 "$tmp/docker-compose.yml" "$COMPOSE_FILE"
install -m 0755 "$tmp/arbitern-update" /usr/local/bin/arbitern-update
install -m 0644 "$tmp/arbitern-update.path" /etc/systemd/system/arbitern-update.path
install -m 0644 "$tmp/arbitern-update.service" /etc/systemd/system/arbitern-update.service

update_env() {
  python3 - "$ENV_FILE" "$version" "$MANIFEST_OVERRIDE" "$CHANNEL" <<'PY'
import os, pathlib, sys, tempfile

path = pathlib.Path(sys.argv[1])
version = sys.argv[2]
manifest = sys.argv[3]
values = {
    "ARBITERN_VERSION": f"v{version}",
    "ARBITERN_AUTH_MODE": "standalone",
    "ARBITERN_UPDATE_DIR": "/update",
    "ARBITERN_RELEASE_MANIFEST_URL": manifest,
    "ARBITERN_RELEASE_CHANNEL": sys.argv[4],
}
lines = path.read_text(encoding="utf-8").splitlines() if path.exists() else []
seen = set()
output = []
for line in lines:
    if not line or line.lstrip().startswith("#") or "=" not in line:
        output.append(line)
        continue
    key = line.split("=", 1)[0]
    if key in values:
        output.append(f"{key}={values[key]}")
        seen.add(key)
    else:
        output.append(line)
for key, value in values.items():
    if key not in seen:
        output.append(f"{key}={value}")
content = "\n".join(output).rstrip("\n") + "\n"
path.parent.mkdir(mode=0o755, parents=True, exist_ok=True)
fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
try:
    os.fchmod(fd, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as stream:
        stream.write(content)
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)
finally:
    try:
        os.unlink(temporary)
    except FileNotFoundError:
        pass
PY
}
update_env

systemctl daemon-reload
systemctl enable --now arbitern-update.path >/dev/null
say "Pulling ${tag} ..."
env -u ARBITERN_VERSION docker compose --env-file "$ENV_FILE" -f "$COMPOSE_FILE" pull
env -u ARBITERN_VERSION docker compose --env-file "$ENV_FILE" -f "$COMPOSE_FILE" up -d

deadline=$((SECONDS + 180))
healthy=0
while [ "$SECONDS" -lt "$deadline" ]; do
  if curl -fsS -o /dev/null --max-time 5 "$HEALTH_URL" 2>/dev/null; then
    healthy=1
    break
  fi
  sleep 3
done
[ "$healthy" -eq 1 ] || fail "the console did not become healthy within 180 seconds"

ip=$(curl -4 -fsS --max-time 5 https://api.ipify.org 2>/dev/null || hostname -I | awk '{print $1}')
echo
say "Arbitern ${version} installed."
say "Console:    http://${ip}:8888"
setup_code_value=$(python3 - "$DATA" 2>/dev/null <<'PY'
import os, re, stat, sys

data = os.open(sys.argv[1], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
try:
    control = os.open("control", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=data)
    try:
        descriptor = os.open("setup-code.txt", os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=control)
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1 or metadata.st_uid != 10001:
                raise SystemExit("setup code file is not a regular application-owned file")
            if metadata.st_mode & 0o077:
                raise SystemExit("setup code file is not private")
            value = os.read(descriptor, 64).decode("ascii")
            if not re.fullmatch(r"[A-Z2-9]{4}-[A-Z2-9]{4}", value):
                raise SystemExit("setup code file has an invalid format")
            print(value)
        finally:
            os.close(descriptor)
    finally:
        os.close(control)
finally:
    os.close(data)
PY
  ) || setup_code_value=
if [ -n "$setup_code_value" ]; then
  say "Setup code: ${setup_code_value}"
  say "Enter it on first visit, then bind an authenticator app."
elif [ -e "$DATA/control/setup-code.txt" ] || [ -L "$DATA/control/setup-code.txt" ]; then
  say "Could not read a valid setup code from $DATA/control/setup-code.txt." >&2
else
  say "Authenticator already bound: log in with the 6-digit code from your authenticator app."
fi
cat <<MSG

[arbitern] The console uses plain HTTP. Disable withdrawals on exchange API keys,
[arbitern] apply an IP whitelist, and put a TLS reverse proxy in front for encryption.
[arbitern] Lost your authenticator: sudo arbitern-update reset-auth
[arbitern] Update logs:       sudo journalctl -u arbitern-update
[arbitern] Container logs:    sudo docker compose --env-file $ENV_FILE -f $COMPOSE_FILE logs
MSG
