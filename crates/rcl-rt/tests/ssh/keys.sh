#!/bin/sh
# Writes the throwaway keys of crates/rcl-rt/tests/ssh.rs into the directory
# $1. The server authorizes every key whose public key is there.
set -eu
dir=$1
mkdir -p "$dir"
rm -f "$dir"/id_* "$dir"/unauthorized "$dir"/*.pub
ssh-keygen -q -t ed25519 -N '' -C rcl-test -f "$dir/id_ed25519"
# The passphrase is also in tests/ssh.rs.
ssh-keygen -q -t ed25519 -N 'rcl test passphrase' -C rcl-test -f "$dir/id_ed25519_pass"
# An RSA key in the PEM format, the other format that identity accepts.
ssh-keygen -q -t rsa -b 3072 -m PEM -N '' -C rcl-test -f "$dir/id_rsa"
# The key of the agent is not given to the server as identity.
ssh-keygen -q -t ecdsa -N '' -C rcl-test -f "$dir/id_agent"
ssh-keygen -q -t ed25519 -N '' -C rcl-test -f "$dir/unauthorized"
rm "$dir/unauthorized.pub"
