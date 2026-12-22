#!/bin/sh
# The command of a container of Debian 12 for crates/rcl-rt/tests/ssh.rs: an
# OpenSSH server for the user rcl, who logs in with the keys in /keys or the
# password in RCL_TEST_SSH_PASSWORD, and may use sudo with that password.
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends openssh-server sudo >/dev/null
useradd -m -s /bin/bash rcl
printf 'rcl:%s\n' "$RCL_TEST_SSH_PASSWORD" | chpasswd
install -d -m 700 -o rcl -g rcl /home/rcl/.ssh
cat /keys/*.pub >/home/rcl/.ssh/authorized_keys
chown rcl:rcl /home/rcl/.ssh/authorized_keys
chmod 600 /home/rcl/.ssh/authorized_keys
echo 'rcl ALL=(ALL) ALL' >/etc/sudoers.d/rcl
chmod 440 /etc/sudoers.d/rcl
printf 'PasswordAuthentication yes\nKbdInteractiveAuthentication no\n' \
    >/etc/ssh/sshd_config.d/rcl.conf
mkdir -p /run/sshd
echo "rcl: sshd starts"
exec /usr/sbin/sshd -D -e
