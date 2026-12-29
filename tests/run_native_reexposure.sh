#!/usr/bin/env bash
# Optional native integration test. The production package neither builds
# nor installs the observer/harness; only this isolated process uses it.
set -euo pipefail
if [[ $# -lt 9 ]]; then
 echo 'Usage: run_native_reexposure.sh MODE APP APP_SHA WM WM_SHA WESTON_PREFIX HARNESS_DIR SYNTHETIC_ETC WORK [--pressure] [--observer SO SHA]' >&2
 exit 2
fi
mode=$1; app=$(realpath "$2"); apphash=$3; wm=$(realpath "$4"); wmhash=$5
weston=$(realpath "$6"); harness=$(realpath "$7"); etc=$(realpath "$8"); work=$(realpath "$9")
shift 9
q=$(cd -- "$(dirname -- "$0")" && pwd)
case "$mode" in
 ordinary) testpy="$q/native_no_mailbox.py";;
 timeout) testpy="$q/native_reexposure.py";;
 *) exit 2;;
esac
[[ "$apphash" =~ ^[a-f0-9]{64}$ && "$wmhash" =~ ^[a-f0-9]{64}$ ]]
printf '%s  %s\n' "$apphash" "$app" "$wmhash" "$wm" | sha256sum -c --quiet -
[[ -d "$work" && -z $(ls -A "$work") && $(stat -c %a "$work") == 700 && $(stat -c %u "$work") == "$(id -u)" ]]
[[ -x "$weston/bin/weston" && -f "$harness/native_myfm_dnd.py" && -f "$harness/private_document_portal.py" ]]
for p in passwd group nsswitch.conf machine-id; do [[ -f "$etc/$p" ]]; done
pressure=(); observer_mount=(); observer=no
while [[ $# -gt 0 ]]; do
 case "$1" in
 --pressure)
  cgroup=$(sed -n 's/^0:://p' /proc/self/cgroup)
  [[ "$cgroup" == /* && -f "/sys/fs/cgroup$cgroup/cpu.max" ]]
  read -r quota period < "/sys/fs/cgroup$cgroup/cpu.max"
  [[ "$quota" =~ ^[0-9]+$ && "$period" =~ ^[0-9]+$ && "$quota" -le "$period" ]]
  pressure=(--pressure);shift;;
 --observer)
  [[ $# -ge 3 && "$3" =~ ^[a-f0-9]{64}$ ]]
  so=$(realpath "$2");printf '%s  %s\n' "$3" "$so" | sha256sum -c --quiet -
  observer_mount=(--ro-bind "$so" /inputs/trace.so);observer=yes;shift 3;;
 *) exit 2;;
 esac
done
[[ "$mode" == ordinary && "$observer" == no || "$mode" == timeout && "$observer" == yes ]]
timeout --signal=TERM --kill-after=5s 60s bwrap --unshare-all --cap-drop ALL --die-with-parent --new-session --clearenv --ro-bind /usr /usr \
 --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 --dir /etc \
 --ro-bind /etc/fonts /etc/fonts --ro-bind "$etc/passwd" /etc/passwd --ro-bind "$etc/group" /etc/group \
 --ro-bind "$etc/nsswitch.conf" /etc/nsswitch.conf --ro-bind "$etc/machine-id" /etc/machine-id \
 --proc /proc --dev /dev --tmpfs /dev/shm --tmpfs /run --tmpfs /tmp --dir /source --dir /inputs \
 --ro-bind "$harness" /source/harness --ro-bind "$testpy" /source/test.py \
 --ro-bind "$app" /inputs/myterm --ro-bind "$wm" /inputs/mywm --ro-bind "$weston" /weston \
 "${observer_mount[@]}" --bind "$work" /fixture --chdir /fixture --setenv PATH /usr/bin --setenv HOME /fixture --setenv LC_ALL C.UTF-8 \
 /usr/bin/python3 -B /source/test.py --root /fixture --app /inputs/myterm --wm /inputs/mywm --weston /weston \
 --parent-pid "$(readlink /proc/self/ns/pid)" --parent-mnt "$(readlink /proc/self/ns/mnt)" --parent-net "$(readlink /proc/self/ns/net)" "${pressure[@]}"
