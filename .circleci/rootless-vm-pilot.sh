#!/usr/bin/env bash
# AI-hint: CircleCI-only rootless build probe in an existing, transient delegated
# user service. Never create cgroups in system.slice or disable cgroup isolation.
set -euo pipefail
uid="$(id -u)"
test "$uid" -ne 0
unit="${1:?delegated user service required}"
[[ "$unit" =~ ^mios-pilot-[0-9]+\.service$ ]] || { echo "Unexpected pilot service name"; exit 1; }
test "$(stat -fc %T /sys/fs/cgroup)" = cgroup2fs
test "$(timeout --kill-after=5s 5 systemctl --user show "$unit" --property=Delegate --value)" = yes
cg="$(timeout --kill-after=5s 5 systemctl --user show "$unit" --property=ControlGroup --value)"
case "$cg" in
  /user.slice/user-"$uid".slice/user@"$uid".service/*/"$unit") ;;
  *) echo "Refusing cgroup outside this user's service: $cg"; exit 1;;
esac
self="$(awk -F: '$1=="0" {print $3}' /proc/self/cgroup)"
test "$self" = "$cg/supervisor"
cgdir="/sys/fs/cgroup$cg"
test -d "$cgdir"
test -w "$cgdir/cgroup.subtree_control"
test "$(stat -c %u "$cgdir")" = "$uid"
python3 -c 'import os,sys; raise SystemExit(0 if os.getxattr(sys.argv[1], "user.delegate")==b"1" else "missing verified delegation")' "$cgdir"
test -z "$(cat "$cgdir/cgroup.procs")"
for controller in cpu memory pids; do
    grep -qw "$controller" "$cgdir/cgroup.controllers" || { echo "Controller unavailable: $controller"; exit 1; }
done
# systemd exclusively owns the boundary. Per its delegation API, the delegatee
# enables controllers and creates children only in this explicitly delegated
# subtree. DelegateSubgroup=supervisor ensures the parent has no processes.
printf '+cpu +memory +pids\n' > "$cgdir/cgroup.subtree_control"
mkdir "$cgdir/build" "$cgdir/run"
printf '+cpu +memory +pids\n' > "$cgdir/run/cgroup.subtree_control"
echo "Verified delegated rootless cgroup v2: $cg"

# Private storage, configs and auth for this disposable VM only; no
# sudo, privileged containers, caches or exports.
pilot="$(mktemp -d "$HOME/mios-machine-pilot.XXXXXXXX")"
findmnt --noheadings --output TARGET,SOURCE,FSTYPE --target "$pilot"
test "$(stat -c %d "$pilot")" = "$(stat -c %d "$PWD")"
install -d -m 0700 "$pilot/home" "$pilot/config" "$pilot/data" "$pilot/runtime" "$pilot/context" "$pilot/storage" "$pilot/run"
export HOME="$pilot/home" XDG_CONFIG_HOME="$pilot/config" XDG_DATA_HOME="$pilot/data" XDG_RUNTIME_DIR="$pilot/runtime"
unset CONTAINER_HOST CONTAINER_CONNECTION DOCKER_HOST
export REGISTRY_AUTH_FILE="$pilot/auth.json"
printf '{"auths":{}}\n' > "$REGISTRY_AUTH_FILE"
chmod 0600 "$REGISTRY_AUTH_FILE"
export CONTAINERS_CONF_OVERRIDE="$pilot/cgroup-manager.conf"
printf '[engine]\ncgroup_manager = "cgroupfs"\n' > "$CONTAINERS_CONF_OVERRIDE"
p=(podman --remote=false --cgroup-manager=cgroupfs --root "$pilot/storage" --runroot "$pilot/run" --storage-driver overlay --storage-opt "overlay.mount_program=$(command -v fuse-overlayfs)")
test "$(timeout --kill-after=5s 15 "${p[@]}" info --format '{{.Host.Security.Rootless}}')" = true
test "$(timeout --kill-after=5s 10 "${p[@]}" info --format '{{.Host.CgroupManager}}')" = cgroupfs
test "$(timeout --kill-after=5s 15 "${p[@]}" info --format '{{.Store.GraphDriverName}}')" = overlay
timeout --kill-after=5s 20 "${p[@]}" unshare cat /proc/self/uid_map | awk '{print; if ($3 > 1) mapped=1} END {exit !mapped}'
base=registry.fedoraproject.org/fedora@sha256:4de6843a213aa8533d273f1de00ab7e71bec7d33c6481b810d63fc07efd3ca83
expected="$(python3 -c 'import tomllib; print(tomllib.load(open("usr/share/mios/mios.toml","rb"))["versions"]["fedora"])')"
[[ "$expected" =~ ^[0-9]+$ ]]
timeout --kill-after=5s 70 "${p[@]}" pull --authfile "$REGISTRY_AUTH_FILE" "$base"
printf 'FROM %s\nARG EXPECTED_FEDORA\nRUN set -eu; . /etc/os-release; test "$ID" = fedora; test "$VERSION_ID" = "$EXPECTED_FEDORA"; test "$(cat /sys/fs/cgroup/memory.max)" = 536870912; printf mios-pilot-verified > /mios-pilot-marker\n' "$base" > "$pilot/context/Containerfile"
tag=localhost/mios-machine-pilot:local
timeout --kill-after=5s 60 "${p[@]}" build --pull=never --network=none --no-cache --cgroup-parent="$cg/build" --cgroupns=private --memory=512m --cpu-period=100000 --cpu-quota=100000 --build-arg "EXPECTED_FEDORA=$expected" -t "$tag" "$pilot/context"
result="$(timeout --kill-after=5s 20 "${p[@]}" run --rm --pull=never --network=none --cap-drop=all --cgroup-parent="$cg/run" --cgroups=enabled --cgroupns=private --memory=512m --cpus=1 --pids-limit=64 "$tag" sh -ec 'test "$(cat /sys/fs/cgroup/memory.max)" = 536870912; test "$(cat /sys/fs/cgroup/pids.max)" = 64; cat /mios-pilot-marker')"
test "$result" = mios-pilot-verified
if timeout --kill-after=5s 20 "${p[@]}" run --rm --pull=never --network=none --cap-drop=all --cgroup-parent="$cg/run" --cgroups=enabled --cgroupns=private --memory=512m --cpus=1 --pids-limit=64 "$tag" test -f /absent-mios-pilot-marker; then
  echo "Negative test unexpectedly succeeded"; exit 1
else
  test "$?" -eq 1
fi
image_id="$(timeout --kill-after=5s 10 "${p[@]}" image inspect --format '{{.Id}}' "$tag")"
[[ "$image_id" =~ ^sha256:[0-9a-f]{64}$|^[0-9a-f]{64}$ ]]
printf 'synthetic image ID=%s\n' "$image_id"
test -z "$(git status --porcelain)"
echo "Rootless synthetic container build and negative control passed; NOT a MiOS image, release, or full-build admission."
