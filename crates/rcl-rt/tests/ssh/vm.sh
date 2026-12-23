#!/bin/sh
# Starts a virtual machine as the server of the tests ssh and matrix. A
# container shares the kernel of its host, so only such a machine shows that
# reboot restarts a real system, and what SELinux does with a file.
#
# $1 is the directory of keys.sh, and $2 a directory for the image and the
# disk. $3 is the system: debian (Debian 13, the default) or almalinux
# (AlmaLinux 10, a Red Hat system with SELinux in enforcing mode).
# RCL_TEST_SSH_PASSWORD is the password of the user rcl, who may use sudo with
# it. The port 22 of the machine is RCL_TEST_VM_PORT (default 2222) on
# 127.0.0.1. Needs qemu-system-x86_64, qemu-img, cloud-localds, curl and the
# OpenSSH client. KVM is used if the user may open /dev/kvm; without it the
# machine takes minutes to start.
#
# Prints the lines that the tests read from the environment. qemu goes on in
# the background; its process id is in $2/qemu.pid.
set -eu
keys=$1
dir=$2
password=${RCL_TEST_SSH_PASSWORD:?the password of the user rcl}
port=${RCL_TEST_VM_PORT:-2222}
system=${3:-debian}
# The image, its digest, and the addresses that hold it: AlmaLinux moves a
# release to its vault when the next one comes.
case $system in
debian)
    version=20261217-2695
    image=debian-13-genericcloud-amd64-$version.qcow2
    check=sha512sum
    sum=95353a3ba8480eb3560ccbb6cff82738d9d0fb066cc30fff9ce8d6978468f8cb82d5b935b8f150d3f481f33dba62be6b2236e7a79111e33569762269867a2e42
    from=https://cloud.debian.org/images/cloud/trixie/$version
    ;;
almalinux)
    release=10.3
    image=AlmaLinux-10-GenericCloud-$release-20261207.0.x86_64.qcow2
    check=sha256sum
    sum=b8efabfc602bc911b9345a004906b4bcc42e8ef164f9f207076ccd3305020c78
    from="https://repo.almalinux.org/almalinux/$release/cloud/x86_64/images
        https://vault.almalinux.org/$release/cloud/x86_64/images"
    ;;
*)
    echo "vm.sh knows no system $system" >&2
    exit 1
    ;;
esac
mkdir -p "$dir"
if [ ! -e "$dir/$image" ]; then
    # An image that did not arrive as a whole must not get the final name.
    for url in $from; do
        curl -fsSL --retry 3 -o "$dir/image.part" "$url/$image" && break
    done
    echo "$sum  $dir/image.part" | $check -c - >&2
    mv "$dir/image.part" "$dir/$image"
fi
echo "$sum  $dir/$image" | $check -c - >&2
rm -f "$dir/disk.qcow2"
qemu-img create -q -f qcow2 -F qcow2 -b "$image" "$dir/disk.qcow2"
# What the tests of refused labels need: a type that every user may read and
# remove but nobody may give to a file, a directory where the policy asks for
# it, and a file that has it. Only permissive mode lets a file get it.
labels=
if [ "$system" = almalinux ]; then
    module='(type rcl_refused_t) (roletype object_r rcl_refused_t)
        (allow unconfined_t rcl_refused_t (file (getattr open read ioctl lock map link unlink)))
        (filecon "/var/www/refused/.*" any (system_u object_r rcl_refused_t ((s0) (s0))))'
    module=$(echo "$module" | tr -s ' \n' ' ')
    labels="
  - echo '$module' >/root/rcl.cil && semodule -i /root/rcl.cil
  - mkdir -p /var/www/refused && restorecon /var/www /var/www/refused
  - echo old >/var/www/refused/old && chown rcl:rcl /var/www/refused/old
  - setenforce 0 && chcon -t rcl_refused_t /var/www/refused/old; setenforce 1"
fi
echo 'instance-id: rcl-test' >"$dir/meta-data"
cat >"$dir/user-data" <<END
#cloud-config
users:
  - name: rcl
    shell: /bin/bash
    lock_passwd: false
    sudo: ALL=(ALL) ALL
    ssh_authorized_keys:
      - $(cat "$keys/id_ed25519.pub")
chpasswd:
  expire: false
  users:
    - {name: rcl, password: '$password', type: text}
runcmd:
  - echo '54321:x:4321:4321::/:/bin/false' >>/etc/passwd
  - echo '54321:x:4321:' >>/etc/group$labels
END
cloud-localds "$dir/seed.img" "$dir/user-data" "$dir/meta-data"
rm "$dir/user-data"
qemu-system-x86_64 -machine accel=kvm:tcg -cpu max -smp 2 -m 2048 \
    -drive "file=$dir/disk.qcow2,if=virtio" \
    -drive "file=$dir/seed.img,if=virtio,format=raw" \
    -nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$port-:22" \
    -display none -serial "file:$dir/console.log" \
    -daemonize -pidfile "$dir/qemu.pid" >&2
# The machine is ready when cloud-init has set the password. Its exit code 2
# is a warning.
tries=0
until ssh -n -p "$port" -i "$keys/id_ed25519" -o BatchMode=yes -o ConnectTimeout=5 \
    -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR \
    rcl@127.0.0.1 'cloud-init status --wait --long || [ $? = 2 ]' >&2; do
    tries=$((tries + 1))
    if [ "$tries" -gt 120 ]; then
        tail -n 100 "$dir/console.log" >&2
        kill "$(cat "$dir/qemu.pid")"
        echo "the virtual machine did not start" >&2
        exit 1
    fi
    sleep 2
done
echo "RCL_TEST_SSH_PORT=$port"
echo "RCL_TEST_SSH_KEYS=$keys"
