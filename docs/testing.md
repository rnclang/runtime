# Testing

`cargo test --workspace --all-features` runs every test that CI runs. This
page lists the checks that need a host that CI does not have.

## The rules of operations.md on every machine

`crates/rcl-rt/tests/matrix` holds one test for each rule of
`spec/operations.md` about processes and files, and one for each rule of
`spec/network.md`, section 10.4, about their input. The machine is the
parameter of the test, so each rule runs on nine machines
(design/runtime.md, section 4.7):

| Machine | Where it runs |
|---|---|
| `local` | on every host |
| `dash`, `bash`, `busybox` | the scripts of `posix` through a local transport, if the host has the shell |
| `sudo` | `sudo` over `local`, with `RCL_TEST_SUDO_PASSWORD` |
| `ssh`, `ssh_sudo` | the server of `RCL_TEST_SSH_PORT`, whose `sh` is `dash`, and `sudo` over it |
| `alpine`, `alpine_sudo` | the server of `RCL_TEST_SSH_ALPINE_PORT`, whose shell and tools are BusyBox |

A test has the name `MACHINE::RULE`, and a rule starts with the number of its
section, so a failure such as `ssh_sudo::s4_2_5_a_new_file_gets_its_group_and_mode` names
both. To run one rule on every machine, or every rule on one machine:

```sh
cargo test -p rcl-rt --test matrix s4_2
cargo test -p rcl-rt --test matrix ssh_sudo::
```

A test on a machine that is not there passes and says `skipped`.
`RCL_TEST_MACHINES` lists machines that have to be there, such as
`RCL_TEST_MACHINES="ssh ssh_sudo"`; without one of them the tests fail. CI
sets it in each job: `Check` runs the machines of the runner, `sudo and
sudo-rs` runs `local` and `sudo` as a user whom `sudo` makes root, and `ssh`
runs the four machines behind a server. The sections below tell how to
start the servers by hand.

Some rules need a file that only root can make, such as a directory that the
user may not read. Such a part runs where the test can become root: on
`local` with `RCL_TEST_SUDO_PASSWORD`, and behind a server. A new rule goes
into this program, and not into a test of one machine.

## The SELinux label of what an operation makes

A file that replaces another keeps the SELinux label of that file, and what
an operation makes, a file, a directory or a link, gets the one that the
policy has for its path (operations.md, sections 4.2, 4.7, 4.8 and 5.2). Two
sets of tests cover this step:

- `crates/rcl-rt/tests/local_files.rs` uses a system that records its calls,
  so it runs on any host. It checks the order of the steps and what a failure
  does, but not that the kernel takes the label.
- `crates/rcl-rt/tests/matrix/labels.rs` holds the rules for a real system,
  and one for a file system whose files all have one label: vfat, and a mount
  with the option `context`. They say `skipped` on a machine without SELinux
  in enforcing mode, and fail there if `RCL_TEST_SELINUX` is not empty. The
  section "A real system in a virtual machine" says how to start one. The
  rules about a label that is refused need `/var/www/refused`, which `vm.sh`
  prepares with a policy module: a directory for whose paths the policy has a
  label that nobody may give to a file, and a file that got this label in
  permissive mode.

## A file system that hangs

A call on a file of `local` that waits for a file system that stopped
answering is given up at the limits of its step (design/runtime.md, section
4.2). `crates/rcl-rt/tests/hanging.rs` has two tests for it:

- One lets each step of a write wait until the test lets it go on. It runs on
  any host, and shows that a call that was given up takes no further step.
- One mounts a real file system that never answers: a FUSE mount whose server
  is a shell that reads no request. It makes every call on a file and starts
  a program there. The test needs Linux and a `sudo` that asks for no
  password, and says `skipped` unless `RCL_TEST_HANGING_FS` is set. CI sets
  it in `Check` on Linux.

```sh
RCL_TEST_HANGING_FS=1 cargo test -p rcl-rt --test hanging
```

`crates/rcl-rt/tests/signals.rs` runs a program with such a call, which has
to end although the thread of the call never does.

## The shells of `posix`

`crates/rcl-rt/tests/posix.rs` runs the scripts of the machine `posix`
through a transport that starts local processes, with each of `dash`,
`bash` and the shell of BusyBox (design/runtime.md, section 4.3). It covers
what the matrix cannot ask of every machine: a transport that breaks or
waits, a tool of the machine that hangs, and a machine without `cmp`,
`setsid` or a process group. `crates/rcl-rt/tests/kept.rs` does the same for
a process that outlives its connection (sessions.md, section 5.4): its
transport loses a call at the place in the output that the test names, or
stops to read it. A shell that the host lacks is skipped. CI on Linux
installs BusyBox and sets `RCL_TEST_SHELLS=all`, which turns a missing shell
into a failure.

On macOS, run the tests in a Linux container to cover BusyBox and
`setsid`:

```sh
apt-get install -y acl attr busybox
RCL_TEST_SHELLS=all RCL_TEST_ACL=1 RCL_TEST_MACHINES="local dash bash busybox" \
  cargo test -p rcl-rt --test posix --test matrix
```

The rules about ACLs and extended attributes are skipped on a machine that
lacks `setfacl` or `setfattr`. With `RCL_TEST_ACL=1` they fail there.

In a container whose first process does not wait for orphans, the processes
that a test ends stay as zombies; the test counts them as ended.

## sudo and sudo-rs

`crates/rcl-rt/tests/sudo.rs` tests the machine `sudo` in two parts. The
first runs on every host, with a shell script that stands in for `sudo` and
records each line that it reads as a password. The tests whose names start
with `real_` need a real `sudo`: without a password, with one, with a wrong
one, for a user that may not be used, and for a user that may not use
`sudo`. They run only when `RCL_TEST_SUDO_PASSWORD` is set.

The job `sudo and sudo-rs` of CI runs them and the machines `local` and
`sudo` of the matrix in containers of Ubuntu 26.04, once with `sudo` and once
with `sudo-rs`. To run them by hand, build the test programs, then in a
container of the same release, as root:

```sh
sh crates/rcl-rt/tests/sudo/setup.sh "$password"
runuser -u rcl -- env RCL_TEST_SUDO_PASSWORD="$password" ./rcl-sudo-test
runuser -u rcl -- env RCL_TEST_SUDO_PASSWORD="$password" \
  RCL_TEST_MACHINES="local sudo" ./rcl-matrix-test local:: sudo::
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
`AllowTcpForwarding no`, twelve calls at the same time, a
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

The job `ssh` of CI starts these servers in containers of Debian 12, and a
third one for the matrix in a container of Alpine, and runs the tests on the
runner. To run them by hand, with Docker and the OpenSSH client tools:

```sh
password=$(head -c 12 /dev/urandom | base64 | tr -d '/+=')
sh crates/rcl-rt/tests/ssh/keys.sh /tmp/rcl-ssh-keys
RCL_TEST_SSH_PASSWORD=$password sh crates/rcl-rt/tests/ssh/start.sh /tmp/rcl-ssh-keys
RCL_TEST_SSH_PORT=<port it printed> RCL_TEST_SSH_ALPINE_PORT=<port it printed> \
  RCL_TEST_SSH_KEYS=/tmp/rcl-ssh-keys RCL_TEST_SSH_PASSWORD=$password \
  cargo test -p rcl-rt --test ssh --test stream_memory --test matrix
```

`start.sh` also prints `RCL_TEST_SSH_GATEWAY`, the address by which the
servers reach the host of Docker. With it, `--test net --test net_ops` runs
the network operations through ssh: the servers of these tests stay on the
machine of the tests, and the first ssh server connects to them. That works
only if Docker runs on the same machine, as in CI.

`keys.sh` writes throwaway keys; the servers take only their public parts.
`start.sh` publishes the ports of the first and of the third server on
127.0.0.1 of the host of Docker. With a remote host of Docker, forward them
first, for example with `ssh -N -L 2222:127.0.0.1:<port> <host>`, and set
`RCL_TEST_SSH_PORT=2222`. `RCL_TEST_SSH_HOST` names another address than
127.0.0.1 for the matrix. `DOCKER` names the docker command, such as
`docker --context <name>`, and `RCL_TEST_SSH_PREFIX` the names of the
containers and the network (default `rcl-ssh`). If it fails, it removes
what it created; after the tests, remove the servers yourself:

```sh
docker rm -f rcl-ssh-jump rcl-ssh-target rcl-ssh-alpine
docker network rm rcl-ssh
```

## A real system in a virtual machine

A container shares the kernel of its host. So no container can show that
`reboot` restarts a system, and none has a SELinux of its own. The workflow
`Virtual machine` (`.github/workflows/vm.yml`) starts two systems in QEMU,
each on its own runner:

| System | What it shows |
|---|---|
| Debian 13 | The machines `ssh` and `ssh_sudo` of the matrix, and `real_a_reboot_starts_the_system_again` |
| AlmaLinux 10 | The same on a Red Hat system with SELinux in enforcing mode, whose `sh` is `bash`. The machines `local` and `sudo` run there too, with a test program that is copied to the machine |

It runs every night, by hand (`gh workflow run vm.yml --ref <branch>`), and
for a pull request with the label `vm`. Give that label to a change of
`reboot`, of the scripts of `posix`, or of the label step.

To run it by hand on Linux, with the packages `qemu-system-x86`,
`qemu-utils`, `cloud-image-utils`, `curl` and the OpenSSH client:

```sh
password=$(head -c 12 /dev/urandom | base64 | tr -d '/+=')
sh crates/rcl-rt/tests/ssh/keys.sh /tmp/rcl-ssh-keys
RCL_TEST_SSH_PASSWORD=$password sh crates/rcl-rt/tests/ssh/vm.sh /tmp/rcl-ssh-keys /tmp/rcl-vm almalinux
export RCL_TEST_SSH_PORT=2222 RCL_TEST_SSH_KEYS=/tmp/rcl-ssh-keys RCL_TEST_SSH_PASSWORD=$password
RCL_TEST_SELINUX=1 cargo test -p rcl-rt --test matrix ssh
RCL_TEST_SSH_REBOOT=1 cargo test -p rcl-rt --test ssh real_a_reboot
kill "$(cat /tmp/rcl-vm/qemu.pid)"
```

With `debian` instead of `almalinux`, leave out `RCL_TEST_SELINUX`. `vm.sh`
loads the image of a fixed release and checks its digest. A user who may
open `/dev/kvm` gets a machine in about a minute; without KVM it takes some
minutes. `RCL_TEST_SSH_REBOOT` is the consent to restart the machine at the
port, so set it only for a machine that is there for this test.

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
