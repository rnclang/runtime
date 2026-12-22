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
