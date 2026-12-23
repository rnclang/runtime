#!/bin/sh
# Prepares a container for the tests sudo and matrix with a real sudo.
# Run it as root with the password of the user rcl, then run the tests as
# rcl with RCL_TEST_SUDO_PASSWORD set to that password.
#
#   rcl       runs the tests. The matrix runs commands as root with the
#             password of rcl.
#   rcl-free  rcl runs commands as it without a password; it may not use
#             sudo itself.
#   rcl-asks  rcl runs commands as it with the password of rcl; it runs
#             commands as rcl-free without a password.
#   rcl-none  rcl may not run commands as it.
set -eu
password=$1
for user in rcl rcl-free rcl-asks rcl-none; do
    useradd -m "$user"
done
# chpasswd goes through PAM, which refuses in some containers.
salt=$(od -An -N6 -tx1 /dev/urandom | tr -d ' \n')
hash=$(RCL_PW=$password RCL_SALT=$salt perl -e 'print crypt($ENV{RCL_PW}, "\$6\$$ENV{RCL_SALT}\$")')
usermod -p "$hash" rcl
# A user whose name is a number that is not its id.
echo '54321:x:4321:4321::/:/bin/false' >>/etc/passwd
echo '54321:x:4321:' >>/etc/group
# The package of sudo-rs in Debian brings no /etc/sudoers.
if [ ! -e /etc/sudoers ]; then
    printf '@includedir /etc/sudoers.d\n' >/etc/sudoers
    chmod 440 /etc/sudoers
fi
cat >/etc/sudoers.d/rcl <<'RULES'
rcl ALL=(rcl-free) NOPASSWD: ALL
rcl ALL=(rcl-asks, root) ALL
rcl-asks ALL=(rcl-free) NOPASSWD: ALL
RULES
chmod 440 /etc/sudoers.d/rcl
