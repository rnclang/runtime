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
