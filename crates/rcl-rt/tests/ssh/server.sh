#!/bin/sh
# The command of a container of Debian 12 or Alpine for the tests
# crates/rcl-rt/tests/ssh.rs and matrix: an OpenSSH server for the user rcl,
# who logs in with the keys in /keys or the password in
# RCL_TEST_SSH_PASSWORD, and may use sudo with that password. On Debian the
# shell of the scripts is dash, the login shell prints a line on each of its
# outputs before every command, and the server has two host keys, of the
# types ssh-ed25519 and ssh-rsa. On Alpine the shell and the tools are BusyBox. On
# the port 23 the server forbids forwarded connections. It sets a proxy for
# every command, and only root can read the certificate store.
set -eu
if command -v apk >/dev/null; then
    apk add -q acl attr openssh-server sudo
    adduser -D rcl
    ssh-keygen -A >/dev/null
else
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends \
        acl attr openssh-server sudo >/dev/null
    useradd -m -s /bin/bash rcl
    # bash reads this file also for a command that sshd starts.
    printf '%s\n' 'echo Welcome to the machine' 'echo mind the disk >&2' \
        >/home/rcl/.bashrc
fi
# A user whose name is a number that is not its id.
echo '54321:x:4321:4321::/:/bin/false' >>/etc/passwd
echo '54321:x:4321:' >>/etc/group
printf 'rcl:%s\n' "$RCL_TEST_SSH_PASSWORD" | chpasswd
install -d -m 700 -o rcl -g rcl /home/rcl/.ssh
cat /keys/*.pub >/home/rcl/.ssh/authorized_keys
chown rcl:rcl /home/rcl/.ssh/authorized_keys
chmod 600 /home/rcl/.ssh/authorized_keys
echo 'rcl ALL=(ALL) ALL' >/etc/sudoers.d/rcl
chmod 440 /etc/sudoers.d/rcl
# The tests open twenty first contacts at once while others log in: more
# than the 10 connections before the login that sshd takes by default. The
# driver makes one try, so a connection that sshd drops fails the test.
cat >/etc/ssh/sshd_config.d/rcl.conf <<'EOF'
PasswordAuthentication yes
KbdInteractiveAuthentication no
HostKey /etc/ssh/ssh_host_ed25519_key
HostKey /etc/ssh/ssh_host_rsa_key
MaxStartups 100:30:200
SetEnv https_proxy=http://proxy.test:1
Port 22
Port 23
Match LocalPort 23
    AllowTcpForwarding no
EOF
mkdir -p /etc/ssl/certs
echo 'the certificates of the test' >/etc/ssl/certs/ca-certificates.crt
chmod 600 /etc/ssl/certs/ca-certificates.crt
mkdir -p /run/sshd
echo "rcl: sshd starts"
exec /usr/sbin/sshd -D -e
