#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Krishiv's one-machine installer (I5, I7, I8, I11; OD1 forms 1 and 2). This file is a template: `cargo xtask
# install-bundle` fills the manifest below and the host CLI, refuses an image without a digest and any
# placeholder left over, and publishes the result as install.sh of one release.
#
#   sh install.sh [--dir DIR] [--form compose] [--reuse | --replace]
#
# POSIX sh, no sudo, one line per step; nothing is written outside DIR (default ~/krishiv). Exit codes: 0 done
# (or already installed), 1 a step failed, 2 preflight (one `missing: ...` line), 3 an install exists at DIR,
# 64 usage. The last line on stdout is `krishiv status --json` (I5): it carries `setup`, never a link.
# KRISHIV_INSTALL_COMPOSE_FILE=/abs/compose.yml takes the release's compose file from disk instead of its URL (the
# release's own scans, before it is published); its SHA-256 must still be the manifest's.
set -eu

# --- The release's manifest (I2): filled by the renderer, checked before anything is used. ---
KRISHIV_VERSION='@@VERSION@@'
COMPOSE_URL='@@COMPOSE_URL@@'
COMPOSE_SHA256='@@COMPOSE_SHA256@@'
BINARY_URL_X86_64='@@BINARY_URL_X86_64@@'
BINARY_SHA256_X86_64='@@BINARY_SHA256_X86_64@@'
BINARY_URL_AARCH64='@@BINARY_URL_AARCH64@@'
BINARY_SHA256_AARCH64='@@BINARY_SHA256_AARCH64@@'
# The images the compose file names, each by digest. Not read here: the compose file's SHA-256 above pins them;
# they are kept so the manifest states every pinned artifact (I2).
# shellcheck disable=SC2034 # set and never read, on purpose (the line above)
{
  IMAGE_PLATFORMD='@@IMAGE_PLATFORMD@@'
  IMAGE_POSTGRES='@@IMAGE_POSTGRES@@'
  IMAGE_MINIO='@@IMAGE_MINIO@@'
  IMAGE_DATAPLANE='@@IMAGE_DATAPLANE@@'
}
# The release workflow's keyless signer: checked by cosign when it is installed (G6 OD1 form 1).
SIGNER_IDENTITY='@@SIGNER_IDENTITY@@'
SIGNER_ISSUER='https://token.actions.githubusercontent.com'

PROJECT=krishiv
MIN_DOCKER=24
# 10 GB and 4 GB in kB (decimal gigabytes, so a machine sold as 4 GB passes).
MIN_DISK_KB=9765625
MIN_MEM_KB=3906250
PROC=${KRISHIV_INSTALL_PROC:-/proc}
# The compose file from this path instead of COMPOSE_URL (compose form only), checked against COMPOSE_SHA256 the
# same way. An absolute path: --dir may be relative to the current folder, this is not.
COMPOSE_FILE=${KRISHIV_INSTALL_COMPOSE_FILE:-}

say() { printf '%s\n' "$*"; }
fail() {
  printf '%s\n' "$1" >&2
  exit "${2:-1}"
}
have() { command -v "$1" >/dev/null 2>&1; }

usage() {
  fail 'usage: sh install.sh [--dir DIR] [--form compose] [--reuse | --replace]' 64
}

dir=${HOME:-}/krishiv
form=
mode=
while [ $# -gt 0 ]; do
  case $1 in
    --dir) [ $# -ge 2 ] || usage; dir=$2; shift 2 ;;
    --dir=*) dir=${1#--dir=}; shift ;;
    --form) [ $# -ge 2 ] || usage; form=$2; shift 2 ;;
    --form=*) form=${1#--form=}; shift ;;
    --reuse) [ -z "$mode" ] || usage; mode=reuse; shift ;;
    --replace) [ -z "$mode" ] || usage; mode=replace; shift ;;
    *) usage ;;
  esac
done
case $form in
  '' | compose) ;;
  # Not in this release: `platformd` has no `start`, and nothing here sets up its database or its computes. The
  # code for the form below stays, unreached, until it does.
  binary) fail 'the binary form is not in this release: install Docker 24 or later with Docker Compose 2, then run install.sh without --form' 64 ;;
  *) usage ;;
esac
if [ -n "$COMPOSE_FILE" ]; then
  case $COMPOSE_FILE in /*) ;; *) fail 'KRISHIV_INSTALL_COMPOSE_FILE must be an absolute path' 64 ;; esac
  [ "$mode" != reuse ] || fail 'KRISHIV_INSTALL_COMPOSE_FILE is for a new install, not --reuse' 64
  form=compose
fi
[ -n "$dir" ] || usage
case $dir in /*) ;; *) dir=$(pwd)/$dir ;; esac
dir=${dir%/}
[ -n "$dir" ] || fail 'refusing --dir /' 64
# The real path of an existing --dir and of HOME, so the guards below compare like with like.
if [ -d "$dir" ]; then dir=$(cd "$dir" && pwd -P) || fail "cannot read --dir $dir" 64; fi
home_real=
if [ -n "${HOME:-}" ] && [ -d "$HOME" ]; then home_real=$(cd "$HOME" && pwd -P) || home_real=; fi

# --- The form (I1): decided before preflight, so preflight checks the ports of the form that runs. ---
major() { printf '%s\n' "$1" | sed -n 's/^v\{0,1\}\([0-9][0-9]*\).*/\1/p'; }
docker_ok() {
  have docker || return 1
  v=$(docker version --format '{{.Server.Version}}' 2>/dev/null) || return 1
  m=$(major "$v")
  [ -n "$m" ] && [ "$m" -ge "$MIN_DOCKER" ] || return 1
  c=$(docker compose version --short 2>/dev/null) || return 1
  m=$(major "$c")
  [ -n "$m" ] && [ "$m" -ge 2 ]
}
binary_arch() {
  [ "$(uname -s)" = Linux ] || return 1
  case $(uname -m) in
    x86_64 | amd64) echo x86_64 ;;
    aarch64 | arm64) echo aarch64 ;;
    *) return 1 ;;
  esac
}
form_given=$form
if [ -z "$form" ]; then
  # Without a Docker that fits, preflight stops and names it.
  form=compose
fi

dc() { docker compose --project-directory "$dir" -p "$PROJECT" -f "$dir/compose.yml" "$@"; }

# --- An install already there (I3). ---
marker=$dir/.install.json
marker_field() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p" "$marker" 2>/dev/null | head -n 1; }
write_marker() {
  printf '{"version":"%s","form":"%s","compose_project":"%s"%s}\n' "$KRISHIV_VERSION" "$form" "$PROJECT" "$1" \
    >"$marker"
}
# 0: the `krishiv` project has containers or volumes; 1: none (or no docker); 2: Docker did not answer.
project_objects() {
  have docker || return 1
  objs=$(docker ps -aq --filter "label=com.docker.compose.project=$PROJECT" 2>/dev/null) || return 2
  vols=$(docker volume ls -q --filter "label=com.docker.compose.project=$PROJECT" 2>/dev/null) || return 2
  [ -n "$objs$vols" ]
}
# The folder a `krishiv` compose project was started from (compose projects are global by name).
project_dir() {
  docker ps -a --filter "label=com.docker.compose.project=$PROJECT" \
    --format '{{.Label "com.docker.compose.project.working_dir"}}' 2>/dev/null | head -n 1
}
# A pid file's process is platformd (a live pid alone may be another process after a reboot).
pid_is_platformd() {
  [ -s "$1" ] || return 1
  p=$(cat "$1")
  kill -0 "$p" 2>/dev/null || return 1
  [ ! -r "$PROC/$p/comm" ] || [ "$(cat "$PROC/$p/comm")" = platformd ]
}
dir_nonempty() { [ -d "$dir" ] && [ -n "$(ls -A "$dir" 2>/dev/null)" ]; }
status_line() { "$dir/krishiv" status --json 2>/dev/null | tail -n 1; }
exists() {
  fail "an install exists at $1: rerun with --reuse to keep it and its data, or --replace to delete it and its data" 3
}

where=$dir
other=
had_marker=no
existing=no
mver=
mform=
if [ -f "$marker" ]; then
  had_marker=yes
  existing=yes
  mver=$(marker_field version)
  mform=$(marker_field form)
  # Nothing to do only when init ran too (I11): otherwise the rerun stops at exit 3 and --reuse runs init.
  if [ -z "$mode" ] && [ "$mver" = "$KRISHIV_VERSION" ] && [ "$mform" = "$form" ] && [ -x "$dir/krishiv" ] \
    && [ "$(marker_field init)" = 'done' ]; then
    line=$(status_line) || line=
    case $line in
      *'"ready":true'*)
        say "form: $form"
        say 'install: already installed, nothing changed'
        say "$line"
        exit 0
        ;;
    esac
  fi
elif dir_nonempty; then
  existing=yes
elif project_objects; then
  existing=yes
  wd=$(project_dir)
  if [ -n "$wd" ] && [ "$wd" != "$dir" ]; then
    other=$wd
    where="$wd (compose project $PROJECT)"
  fi
fi
if [ "$existing" = yes ] && [ -z "$mode" ]; then exists "$where"; fi
if [ "$existing" = no ]; then mode=; fi

# --reuse starts what this script made, as it is: the marker is required, the version must be this one.
if [ "$mode" = reuse ]; then
  if [ "$had_marker" = no ]; then
    fail "cannot reuse $where: it has no .install.json from this script (nothing was changed)" 3
  fi
  if [ "$mver" != "$KRISHIV_VERSION" ]; then
    fail "cannot reuse the install at $dir: it is version $mver and this script installs $KRISHIV_VERSION (0.1 has no upgrade; nothing was changed)" 3
  fi
  if [ -n "$form_given" ] && [ "$form_given" != "$mform" ]; then
    fail "cannot reuse the install at $dir: it is the $mform form (nothing was changed)" 3
  fi
  # A restore stops the install and switches its database: a start in the middle of one would undo the stop.
  if [ -f "$dir/.restore" ] && [ "$(sed -n 's/^step=//p' "$dir/.restore" | head -n 1)" != held ]; then
    fail "cannot reuse the install at $dir: a restore of it is not finished; run it again, or: krishiv-host restore --undo (nothing was changed)" 3
  fi
  form=$mform
fi
# --replace never deletes a folder this script did not make, nor HOME or /: checked before asking.
if [ "$mode" = replace ]; then
  case $dir in / | "$home_real") fail "refusing to delete $dir" 3 ;; esac
  if [ "$had_marker" = no ] && dir_nonempty; then
    fail "refusing to delete $dir: it has no .install.json; choose an empty --dir" 3
  fi
  # A project started from another folder: that folder goes too when this script made it (its marker; never
  # HOME or /), else only the project's containers and volumes go and the prompt says the folder is kept.
  other_real=
  if [ -n "$other" ] && [ -d "$other" ]; then other_real=$(cd "$other" && pwd -P) || other_real=; fi
  case $other_real in
    '' | / | "$home_real") other_real= ;;
    *) grep -q "\"compose_project\":\"$PROJECT\"" "$other_real/.install.json" 2>/dev/null || other_real= ;;
  esac
fi
say "form: $form"

# --- Preflight (I1): one line naming everything missing, exit 2. Nothing is written before it passes. ---
port_in_use() {
  if have ss; then
    ss -ltn 2>/dev/null | awk 'NR > 1 { print $4 }' | grep -Eq "[:.]$1\$"
  elif have lsof; then
    lsof -nP "-iTCP:$1" -sTCP:LISTEN >/dev/null 2>&1
  elif have nc; then
    nc -z 127.0.0.1 "$1" >/dev/null 2>&1
  else
    return 1
  fi
}
# Whether this install's platformd runs (then the ports it holds are its own): the compose service, or the
# binary's pid file in <dir>/run.
running() {
  if [ "$form" = compose ]; then
    [ -f "$dir/compose.yml" ] && [ -n "$(dc ps --status running -q platformd 2>/dev/null)" ]
  else
    pid_is_platformd "$dir/run/platformd.pid"
  fi
}
free_kb() {
  p=$dir
  while [ ! -d "$p" ]; do p=$(dirname "$p"); done
  df -Pk "$p" 2>/dev/null | awk 'NR == 2 { print $4 }'
}
mem_kb() {
  if [ -r "$PROC/meminfo" ]; then
    awk '/^MemTotal:/ { print $2 }' "$PROC/meminfo"
  elif have sysctl; then
    b=$(sysctl -n hw.memsize 2>/dev/null) && echo $((b / 1024))
  fi
}
sha256_of() {
  if have sha256sum; then
    sha256sum "$1" | awk '{ print $1 }'
  else
    shasum -a 256 "$1" | awk '{ print $1 }'
  fi
}
missing=
need() { missing=${missing:+$missing | }$1; }
form_ports() { if [ "$form" = compose ]; then echo 8470 8471 8473; else echo 8470 8471 8472; fi; }
check_ports() {
  for p in $(form_ports); do
    if port_in_use "$p"; then need "port $p in use"; fi
  done
}
if [ "$form" = compose ]; then
  docker_ok || need "docker>=$MIN_DOCKER"
else
  binary_arch >/dev/null || need 'Linux x86_64 or arm64'
fi
# Replace checks the ports after its teardown; reuse skips them only while this install holds them (T7: no
# other process may answer /readyz).
if [ "$mode" != replace ] && ! { [ "$mode" = reuse ] && running; }; then check_ports; fi
kb=$(free_kb)
if [ -n "$kb" ] && [ "$kb" -lt "$MIN_DISK_KB" ]; then need "10 GB free disk in $dir"; fi
if [ "$form" = compose ]; then
  kb=$(mem_kb)
  if [ -n "$kb" ] && [ "$kb" -lt "$MIN_MEM_KB" ]; then need '4 GB memory'; fi
fi
have curl || need curl
have sha256sum || have shasum || need sha256sum
[ -z "$missing" ] || fail "missing: $missing" 2
say 'preflight: ok'

# --- --replace (I3): `yes` from the terminal, never from a pipe; the old install goes, or nothing does. ---
if [ "$mode" = replace ]; then
  # In a subshell: a failed redirection on `:` would end a non-interactive shell.
  if ! (: </dev/tty) 2>/dev/null; then
    fail "--replace needs a terminal to confirm: nothing was deleted at $where" 3
  fi
  if [ -n "$other" ] && [ -z "$other_real" ]; then
    printf 'type yes to delete compose project %s (its containers and volumes; started from %s, which is kept): ' \
      "$PROJECT" "$other" >/dev/tty
  else
    printf 'type yes to delete the install at %s and its data: ' "$where" >/dev/tty
  fi
  answer=
  read -r answer </dev/tty || answer=
  [ "$answer" = yes ] || fail "not replaced: nothing was deleted at $where" 3
  kept="nothing was deleted at $where"
  if [ "$had_marker" = yes ] && [ "$mform" = binary ]; then
    if [ -x "$dir/krishiv" ]; then "$dir/krishiv" stop >/dev/null 2>&1 || true; fi
    pidf=$dir/run/platformd.pid
    if pid_is_platformd "$pidf"; then fail "replace failed: platformd still runs ($dir/run/platformd.pid); $kept"; fi
  fi
  if have docker; then
    if [ -f "$dir/compose.yml" ]; then
      dc --profile backup down -v --remove-orphans >/dev/null 2>&1 || true
    else
      (cd / && docker compose -p "$PROJECT" down -v --remove-orphans) >/dev/null 2>&1 || true
    fi
    vols=$(docker volume ls -q --filter "label=com.docker.compose.project=$PROJECT" 2>/dev/null) || vols=
    for v in $vols; do docker volume rm "$v" >/dev/null 2>&1 || true; done
    # What decides is what is left, not the exit codes above; a Docker that does not answer decides nothing.
    left=0
    project_objects || left=$?
    if [ "$left" -eq 2 ]; then
      fail "replace failed: cannot reach Docker to check compose project $PROJECT; $kept"
    elif [ "$left" -eq 0 ]; then
      fail "replace failed: compose project $PROJECT still has containers or volumes (docker ps -a; docker volume ls --filter label=com.docker.compose.project=$PROJECT); $kept"
    fi
  fi
  if [ -n "$other_real" ]; then rm -rf -- "$other_real"; fi
  if [ -d "$dir" ]; then rm -rf -- "$dir"; fi
  say 'replace: old install deleted'
  check_ports
  [ -z "$missing" ] || fail "missing: $missing" 2
  mode=
  had_marker=no
fi

# --- Until the marker is written, a failure removes what this run made in --dir (I3: a rerun sees a fresh
# folder). Downloads go to a temporary folder outside --dir, removed on any exit. ---
created_dir=no
emptied_dir=no
old_mode=
marker_done=no
dl=
if [ "$mode" != reuse ]; then
  if [ ! -e "$dir" ]; then
    created_dir=yes
  elif ! dir_nonempty; then
    emptied_dir=yes
    old_mode=$(stat -c %a "$dir" 2>/dev/null || stat -f %Lp "$dir" 2>/dev/null) || old_mode=
  fi
fi
cleanup() {
  st=$?
  if [ -n "$dl" ]; then rm -rf -- "$dl"; fi
  if [ "$st" -ne 0 ] && [ "$marker_done" = no ]; then
    if [ "$created_dir" = yes ]; then
      rm -rf -- "$dir"
    elif [ "$emptied_dir" = yes ]; then
      (cd "$dir" && rm -rf -- ./* ./.[!.]* ./..?*) 2>/dev/null || true
      if [ -n "$old_mode" ]; then chmod "$old_mode" "$dir" 2>/dev/null || true; fi
    fi
  fi
  exit "$st"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [ "$mode" = reuse ]; then
  # --reuse changes no file (only the two folders' modes): what it starts must all be there.
  gone=
  if [ "$form" = compose ]; then
    for f in compose.yml external.toml krishiv secrets/postgres_password secrets/database_owner_url secrets/database_app_url \
      secrets/database_xorg_url secrets/database_position_url secrets/database_housekeeping_url \
      secrets/minio_user secrets/minio_password secrets/object_store; do
      [ -s "$dir/$f" ] || gone="${gone:+$gone, }$f"
    done
  else
    for f in bin/platformd krishiv; do [ -e "$dir/$f" ] || gone="${gone:+$gone, }$f"; done
  fi
  [ -z "$gone" ] || fail "cannot reuse the install at $dir: missing $gone (rerun with --replace to start again)"
  if [ "$form" = compose ]; then
    # The secret files are readable by everyone who can enter these folders: close them again if they were opened.
    chmod 700 "$dir" "$dir/secrets" || fail "cannot make $dir and $dir/secrets private (mode 0700)"
  fi
  say 'reuse: starting the install as it is'
  marker_done=yes
else
  # --- Fetch, pinned (I2): each download is checked before use. ---
  umask 077
  dl=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-install.XXXXXX") || fail 'cannot make a temporary folder'
  fetch() {
    curl -fsSL --proto '=https' --tlsv1.2 -o "$2" "$1" || fail "fetch failed: $1"
  }
  verify() {
    got=$(sha256_of "$1")
    [ "$got" = "$2" ] || fail "checksum mismatch: $3 (expected $2, got $got); nothing was installed"
    if have cosign; then
      fetch "$4.sigstore.json" "$1.sigstore.json"
      cosign verify-blob --bundle "$1.sigstore.json" --certificate-identity "$SIGNER_IDENTITY" \
        --certificate-oidc-issuer "$SIGNER_ISSUER" "$1" >/dev/null 2>&1 \
        || fail "signature check failed: $3; nothing was installed"
      say "signature: $3 ok"
    else
      say "signature: $3 NOT checked: cosign is not installed. The SHA-256 above only shows the file is the one this installer names, not who built it. Install cosign (https://docs.sigstore.dev/cosign/) and run this again to check the release signature"
    fi
  }
  if [ "$form" = compose ] && [ -n "$COMPOSE_FILE" ]; then
    # The release's own scans start the bundle before it is published (security-scans.yml `live`): the same
    # checksum as a download; the signature only when cosign and a .sigstore.json beside the file are both there.
    cp "$COMPOSE_FILE" "$dl/compose.yml" 2>/dev/null || fail "cannot read KRISHIV_INSTALL_COMPOSE_FILE $COMPOSE_FILE"
    got=$(sha256_of "$dl/compose.yml")
    [ "$got" = "$COMPOSE_SHA256" ] \
      || fail "checksum mismatch: compose.yml (expected $COMPOSE_SHA256, got $got); nothing was installed"
    if have cosign && [ -f "$COMPOSE_FILE.sigstore.json" ]; then
      cosign verify-blob --bundle "$COMPOSE_FILE.sigstore.json" --certificate-identity "$SIGNER_IDENTITY" \
        --certificate-oidc-issuer "$SIGNER_ISSUER" "$dl/compose.yml" >/dev/null 2>&1 \
        || fail 'signature check failed: compose.yml; nothing was installed'
      say 'signature: compose.yml ok'
    else
      say 'signature: compose.yml not checked (no cosign, or no .sigstore.json beside the file)'
    fi
    say "fetch: compose.yml from $COMPOSE_FILE (sha256 ok)"
  elif [ "$form" = compose ]; then
    fetch "$COMPOSE_URL" "$dl/compose.yml"
    verify "$dl/compose.yml" "$COMPOSE_SHA256" compose.yml "$COMPOSE_URL"
    say 'fetch: compose.yml (sha256 ok)'
  else
    arch=$(binary_arch)
    if [ "$arch" = x86_64 ]; then
      url=$BINARY_URL_X86_64
      sum=$BINARY_SHA256_X86_64
    else
      url=$BINARY_URL_AARCH64
      sum=$BINARY_SHA256_AARCH64
    fi
    fetch "$url" "$dl/platformd.tar.gz"
    verify "$dl/platformd.tar.gz" "$sum" "platformd ($arch)" "$url"
    mkdir -p "$dl/bin"
    tar -xzf "$dl/platformd.tar.gz" -C "$dl/bin" || fail 'unpack failed: platformd'
    [ -x "$dl/bin/platformd" ] || fail 'unpack failed: no platformd in the archive'
    say "fetch: platformd $arch (sha256 ok)"
  fi

  # --- Files, the host CLI, the marker (I1, I3). ---
  mkdir -p "$dir"
  chmod 700 "$dir"
  if [ "$form" = compose ]; then
    mv -f "$dl/compose.yml" "$dir/compose.yml"
    mkdir -p "$dir/secrets"
    chmod 700 "$dir/secrets"
    random_hex() { od -An -N24 -tx1 /dev/urandom | tr -d ' \n'; }
    # What keeps other users of this machine out is the folder's mode (0700, and --dir's). The files are 0644, because
    # Compose mounts each one as it is, with this user's id and mode, and platformd and MinIO run as user 65532 in
    # their containers: with 0600 neither could read its own. A container gets only the files its service lists.
    # postgres_password stays 0600: the Postgres image reads it as root, before it changes to its own user.
    put_secret() {
      printf '%s' "$2" >"$dir/secrets/$1"
      chmod "${3:-644}" "$dir/secrets/$1"
    }
    pg=$(random_hex)
    mp=$(random_hex)
    put_secret postgres_password "$pg" 600
    for r in owner app xorg position housekeeping; do
      put_secret "database_${r}_url" "postgres://krishiv_platform_$r:$(random_hex)@postgres:5432/krishiv"
    done
    put_secret minio_user krishiv
    put_secret minio_password "$mp"
    put_secret object_store "{\"access_key_id\":\"krishiv\",\"secret_access_key\":\"$mp\"}"
    unset pg mp
    say 'secrets: written (folder mode 0700, not printed)'
    # No secret is in it, and the service `external` reads it as a user of its own: 0644, like the files above.
    cat >"$dir/external.toml" <<'KRISHIV_EXTERNAL_TOML_EOF'
# The service `external` tests connections to databases outside of Krishiv. After a change here:
#   docker compose -f compose.yml up -d --force-recreate external
[external]
ops_listen = "127.0.0.1:9462"
platformd_socket = "/run/krishiv/programs/platformd.sock"
# Addresses that no test may connect to, like "10.20.0.0/16" or "192.168.1.10/32". Put this machine's own address on
# your network here, and every range with a service that the people of your workspaces should not reach.
egress_deny = []
# true: a test may also connect to this machine through Docker's gateway, for a database that runs on it.
allow_host = false
KRISHIV_EXTERNAL_TOML_EOF
    chmod 644 "$dir/external.toml"
    mkdir -p "$dir/bin"
    chmod 700 "$dir/bin"
    cat >"$dir/bin/krishiv-host" <<'KRISHIV_HOST_CLI_EOF'
@@HOST_CLI@@
KRISHIV_HOST_CLI_EOF
    chmod 700 "$dir/bin/krishiv-host"
    # The pointer a 0.1 installation's person knows; removed one release on. Removed first: writing through an
    # old link would overwrite its target.
    rm -f "$dir/krishiv"
    # shellcheck disable=SC2016 # the pointer expands $0 and $@ when it runs, not here
    printf '#!/bin/sh\nexec "$(dirname "$0")/bin/krishiv-host" "$@"\n' >"$dir/krishiv"
    chmod 700 "$dir/krishiv"
  else
    mkdir -p "$dir/bin"
    mv -f "$dl/bin/platformd" "$dir/bin/platformd"
    ln -sf platformd "$dir/bin/krishiv-host"
    ln -sf bin/platformd "$dir/krishiv"
  fi
  say "cli: $dir/krishiv"
  # Written before the first start: the binary finds its run directory from it (I3).
  write_marker ''
  marker_done=yes
  say 'marker: written'
fi

# --- Start, wait for health (I7, I8), init without a link (I11), the JSON line (I5). ---
if [ "$form" = compose ]; then
  # Postgres alone, then the roles (until init is done), then the migration, then the rest; on every start. The
  # five database roles, each with its own password, before platformd starts. Postgres runs it on its own
  # socket as the admin; the SQL goes over stdin, so no password is in a process listing. The admin's URL is in
  # no file: only the roles' URLs are. Run again on --reuse until init is done.
  if [ "$(marker_field init)" != 'done' ]; then
    # Every password is read and checked before the pipe starts, so psql never sees a cut-short script.
    alters=''
    for r in owner app xorg position housekeeping; do
      password=$(sed -n 's|^postgres://krishiv_platform_[a-z]*:\([0-9a-f]*\)@.*|\1|p' "$dir/secrets/database_${r}_url") \
        || fail "start failed: cannot read $dir/secrets/database_${r}_url"
      case "$password" in
        *[!0-9a-f]* | '') fail "start failed: $dir/secrets/database_${r}_url is not a role URL with a 48-digit hex password" ;;
      esac
      [ "${#password}" -eq 48 ] \
        || fail "start failed: $dir/secrets/database_${r}_url is not a role URL with a 48-digit hex password"
      alters="${alters}ALTER ROLE krishiv_platform_${r} PASSWORD '${password}';
"
    done
  fi
  dc up -d --wait --quiet-pull postgres >/dev/null 2>&1 || fail 'start failed: docker compose up postgres'
  if [ "$(marker_field init)" != 'done' ]; then
    {
      # The ALTER ROLE lines carry plain passwords: this session logs no statement text, whatever a person has set
      # log_statement, log_min_duration_statement, log_min_error_statement or the two sampled logs are set to (the
      # admin may set all five).
      printf "SET log_statement = 'none';\nSET log_min_duration_statement = -1;\nSET log_min_error_statement = 'panic';\n"
      printf "SET log_min_duration_sample = -1;\nSET log_transaction_sample_rate = 0;\n"
      cat <<'KRISHIV_ROLES_SQL_EOF'
@@ROLES_SQL@@
KRISHIV_ROLES_SQL_EOF
      printf '%s' "$alters"
      printf 'ALTER DATABASE krishiv OWNER TO krishiv_platform_owner;\n'
    } | dc exec -T postgres psql -q -1 -v ON_ERROR_STOP=1 -U krishiv -d krishiv >/dev/null 2>&1 \
      || fail 'start failed: the database roles could not be made'
    say 'database: roles made'
  fi
  # `serve` refuses a schema this release may not run on, so the migration owner migrates first, on every start
  # this script makes (a fresh install and each --reuse); migrations already applied are skipped. The compose
  # file's one-off `migrate` service is the only container with the owner's URL. On failure its last lines go to
  # stderr (`--rm` removes its log), with any database URL or `password=` value cut out.
  if ! migrate_out=$(dc run --rm --no-deps -T migrate </dev/null 2>&1); then
    printf '%s\n' 'start failed: platformd migrate' >&2
    printf '%s\n' "$migrate_out" | tail -n 20 | sed -e 's|postgres[a-z]*://[^[:space:]]*|<database URL>|g' -e 's|password=[^[:space:]]*|password=<cut>|g' >&2
    exit 1
  fi
  say 'database: migrated'
  dc up -d --wait --quiet-pull >/dev/null 2>&1 || fail "start failed: docker compose up (see: $dir/krishiv status --json)"
  # Backups that were set up go on; an install without its worker is still up, so this is told and is no failure.
  if [ -e "$dir/secrets/backup_worker_key" ]; then
    dc --profile backup up -d --no-deps --quiet-pull backup-worker >/dev/null 2>&1 \
      || say 'backup worker: did not start, so no backups are made'
  fi
else
  "$dir/krishiv" start >/dev/null 2>&1 || fail "start failed: $dir/krishiv start"
  i=0
  until curl -fsS -o /dev/null http://127.0.0.1:8471/readyz 2>/dev/null; do
    i=$((i + 1))
    [ "$i" -lt 120 ] || fail "start failed: not ready after 120 s (see: $dir/krishiv status --json)"
    sleep 1
  done
fi
say 'start: healthy'
# The marker records init, so an install that stopped between the marker and init gets it on --reuse.
if [ "$(marker_field init)" != 'done' ]; then
  if [ "$form" = compose ]; then
    dc exec -T platformd platformd init --no-link </dev/null >/dev/null 2>&1 || fail 'init failed: platformd init --no-link'
  else
    "$dir/bin/platformd" init --no-link >/dev/null 2>&1 || fail 'init failed: platformd init --no-link'
  fi
  write_marker ',"init":"done"'
  say 'init: done'
fi
line=$(status_line) || line=
[ -n "$line" ] || fail "status failed: $dir/krishiv status --json"
say "$line"
