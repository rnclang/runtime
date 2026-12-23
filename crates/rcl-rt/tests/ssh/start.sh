#!/bin/sh
# Starts the SSH servers of crates/rcl-rt/tests/ssh.rs and matrix:
# rcl-ssh-jump, whose port 22 is published on 127.0.0.1 of the host of
# Docker, rcl-ssh-target, which only the first one reaches, by the name
# target, and rcl-ssh-alpine, which is published and has the shell and the
# tools of BusyBox.
# $1 is the directory of keys.sh. DOCKER is the docker command, such as
# "docker --context name". Prints the lines that the tests read from the
# environment. If it fails, it removes what it created.
set -eu
keys=$1
docker=${DOCKER:-docker}
prefix=${RCL_TEST_SSH_PREFIX:-rcl-ssh}
password=${RCL_TEST_SSH_PASSWORD:?the password of the user rcl}
here=$(cd "$(dirname "$0")" && pwd)
public=$(mktemp -d)
network=false
created=
started=false
cleanup() {
    rm -rf "$public"
    if [ "$started" = false ]; then
        for name in $created; do
            $docker rm -f "$prefix-$name" >/dev/null 2>&1 || true
        done
        if [ "$network" = true ]; then
            $docker network rm "$prefix" >/dev/null 2>&1 || true
        fi
    fi
}
trap cleanup EXIT
cp "$keys"/*.pub "$public"/
$docker network create "$prefix" >/dev/null
network=true
for name in target jump alpine; do
    if [ "$name" = target ]; then set --; else set -- -p 127.0.0.1::22; fi
    if [ "$name" = alpine ]; then image=alpine:3.22; else image=debian:12; fi
    $docker create --name "$prefix-$name" --network "$prefix" \
        --network-alias "$name" "$@" \
        -e RCL_TEST_SSH_PASSWORD="$password" \
        "$image" sh /server.sh >/dev/null
    created="$created $name"
    $docker cp "$here/server.sh" "$prefix-$name:/server.sh"
    $docker cp "$public/." "$prefix-$name:/keys"
    $docker start "$prefix-$name" >/dev/null
done
for name in target jump alpine; do
    tries=0
    until $docker logs "$prefix-$name" 2>&1 | grep -q 'Server listening'; do
        tries=$((tries + 1))
        if [ "$tries" -gt 180 ]; then
            $docker logs "$prefix-$name" >&2
            echo "the server $prefix-$name did not start" >&2
            exit 1
        fi
        sleep 1
    done
done
port() {
    published=$($docker port "$prefix-$1" 22/tcp)
    port=$(printf '%s\n' "$published" | head -n 1 | sed 's/.*://')
    case $port in
        '' | *[!0-9]*)
            echo "the port of $prefix-$1 is not known: $published" >&2
            exit 1
            ;;
    esac
    echo "$port"
}
jump=$(port jump)
alpine=$(port alpine)
started=true
echo "RCL_TEST_SSH_PORT=$jump"
echo "RCL_TEST_SSH_ALPINE_PORT=$alpine"
echo "RCL_TEST_SSH_KEYS=$keys"
# The address by which the servers reach the host of Docker.
gateway=$($docker network inspect -f '{{(index .IPAM.Config 0).Gateway}}' "$prefix")
echo "RCL_TEST_SSH_GATEWAY=$gateway"
