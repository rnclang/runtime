# Testing

`cargo test --workspace --all-features` runs every test that CI runs. This
page lists the checks that need a host that CI does not have.

## The SELinux label of a write

`write` of the machine `local` gives a file that replaces another the
SELinux label of that file, and runs `restorecon` for a path that had no
file (design/runtime.md, section 6). The tests in
`crates/rcl-rt/tests/local_files.rs` cover this step with a system that
records its calls, so they run on any host. They check the order of the
steps and what a failure does, but not that the kernel takes the label.

Before a release, run the ignored test on a host with SELinux in enforcing
mode, such as Fedora, Rocky Linux or RHEL:

1. Check that `getenforce` prints `Enforcing`, and that `chcon`,
   `matchpathcon` and `restorecon` are installed (the package
   `policycoreutils`).
2. As a user that is not root, run:

   ```sh
   cargo test -p rcl-rt --test local_files -- --ignored selinux
   ```

The test writes in a directory under `$HOME`, because the policy has a label
for files there and none for files under `/tmp`. It passes if a file that
replaces another keeps the type `httpd_sys_content_t` that `chcon` gave the
old file, and a new file gets the label that `matchpathcon` names for its
path, without a warning.

## The shells of `posix`

`crates/rcl-rt/tests/posix.rs` runs the scripts of the machine `posix`
through a transport that starts local processes, once with each of `dash`,
`bash` and the shell of BusyBox, and with and without a process group that
the transport gives the shell (design/runtime.md, section 4.3). A shell that
the host lacks is skipped, and so is the arrangement that needs `setsid`,
which macOS lacks. CI on Linux installs BusyBox and sets
`RCL_TEST_SHELLS=all`, which turns a missing shell or `setsid` into a
failure.

On macOS, run the tests in a Linux container to cover BusyBox and
`setsid`:

```sh
apt-get install -y busybox
RCL_TEST_SHELLS=all cargo test -p rcl-rt --test posix
```

In a container whose first process does not wait for orphans, the processes
that a test ends stay as zombies; the test counts them as ended.

## sudo and sudo-rs

`crates/rcl-rt/tests/sudo.rs` tests the machine `sudo` in two parts. The
first runs on every host, with a shell script that stands in for `sudo` and
records each line that it reads as a password. The tests whose names start
with `real_` need a real `sudo`: without a password, with one, with a wrong
one, for a user that may not be used, and for a user that may not use
`sudo`. They run only when `RCL_TEST_SUDO_PASSWORD` is set.

The job `sudo and sudo-rs` of CI runs them in containers of Ubuntu 26.04,
once with `sudo` and once with `sudo-rs`. To run them by hand, build the
test program, then in a container of the same release, as root:

```sh
sh crates/rcl-rt/tests/sudo/setup.sh "$password"
runuser -u rcl -- env RCL_TEST_SUDO_PASSWORD="$password" ./rcl-sudo-test
```

`setup.sh` makes the users and the rules of sudoers that the tests expect.
On some hosts of Docker, PAM in a container of Ubuntu 25.10 or later cannot
run `unix_chkpwd`, and every `sudo` fails with "account validation failure";
that is the host, not the test.

## ssh

`crates/rcl-rt/tests/ssh.rs` tests the session type `ssh` in two parts. The
first runs on every host: a name that does not resolve, a port that refuses,
a machine that takes the connection and says nothing, the three tries of the
engine with waits of one and three seconds, a deadline, a cancellation, and
settings that cannot work. The tests whose names start with `real_` need two
OpenSSH servers and run only when `RCL_TEST_SSH_PORT` is set. They cover each
way to log in (a key, a key with a passphrase, a key in the RSA PEM format,
the agent, a password, a refused key followed by the password), a key that
is unknown, changed, revoked, hashed or given as `hostKey`, a machine that is
known by one of its two types of keys or by a type that it does not have, a
jump host, a connection cut or gone quiet during a command, a server that
starts to listen after the first try, twenty first contacts at once that add
twenty whole lines to `known_hosts`, a command whose output nobody reads
while another runs on the same connection, the same for a command that takes
64 MiB of input before its output, a copy of 64 MiB into a program
that reads nothing for some seconds (over one connection, behind one jump
host, and two in opposite directions), TCP connections from the machine and
its network settings, for a user and through `sudo`, a server with
`AllowTcpForwarding no`, `posix` and `sudo` over ssh, a
program with sessions of `ssh` and `sudo`, and a session with
`os: "darwin"` to the Linux machine of the server, which fails with
`RCL5307` before any process runs there.
A test that cuts or holds a connection goes through a TCP forwarder of its
own. The copies guard against a stall that russh 0.66 had: a channel that
nobody read stopped its whole connection.

`crates/rcl-rt/tests/stream_memory.rs` copies files of 1 GiB between two
machines and into a program, and checks that the program needs less than 64
MiB more memory for it. It looks at the resident memory of the whole program
again and again, so it is a file of its own. Its test `real_` sends the file
to the machine of the server and back. The tests need 2 GiB of free space
for temporary files.

The job `ssh` of CI starts the servers in containers of Debian 12 and runs
the tests on the runner. To run them by hand, with Docker and the OpenSSH
client tools:

```sh
password=$(head -c 12 /dev/urandom | base64 | tr -d '/+=')
sh crates/rcl-rt/tests/ssh/keys.sh /tmp/rcl-ssh-keys
RCL_TEST_SSH_PASSWORD=$password sh crates/rcl-rt/tests/ssh/start.sh /tmp/rcl-ssh-keys
RCL_TEST_SSH_PORT=<port it printed> RCL_TEST_SSH_KEYS=/tmp/rcl-ssh-keys \
  RCL_TEST_SSH_PASSWORD=$password cargo test -p rcl-rt --test ssh --test stream_memory
```

`start.sh` also prints `RCL_TEST_SSH_GATEWAY`, the address by which the
servers reach the host of Docker. With it, `--test net --test net_ops` runs
the network operations through ssh: the servers of these tests stay on the
machine of the tests, and the first ssh server connects to them. That works
only if Docker runs on the same machine, as in CI.

`keys.sh` writes throwaway keys; the servers take only their public parts.
`start.sh` publishes the port of the first server on 127.0.0.1 of the host
of Docker. With a remote host of Docker, forward that port first, for
example with `ssh -N -L 2222:127.0.0.1:<port> <host>`, and set
`RCL_TEST_SSH_PORT=2222`. `DOCKER` names the docker command, such as
`docker --context <name>`, and `RCL_TEST_SSH_PREFIX` the names of the
containers and the network (default `rcl-ssh`). If it fails, it removes
what it created; after the tests, remove the servers yourself:

```sh
docker rm -f rcl-ssh-jump rcl-ssh-target
docker network rm rcl-ssh
```

## The https client

`crates/rcl-rt/tests/net.rs` tests the module `net` on every host and needs
no other network. The tests start their servers and a proxy on 127.0.0.1 and
make their certificates with `rcgen`; `crates/rcl-rt/tests/servers/mod.rs`
holds what they share. They cover the headers and the bodies of requests,
the ends of answers, trust by the store of the machine and by `ca`, proxies,
the limits, and that a message names a server only if its URL is public.

`crates/rcl-rt/tests/net_ops.rs` runs the network operations through the
engine against servers of the same kind: the judgment of the status,
redirections and credentials, tries after a failure, the file that a
download leaves, uploads, and dry runs. `tests/world.rs` covers the calls
that the operations send to the harness in a test pack, and the requests
that open and close sessions there.
