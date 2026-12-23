//! The rules of operations.md, section 4.2, about the SELinux label of a
//! file, and about a file system whose files all have one label. Both need a
//! system of their own: SELinux belongs to the kernel, and a container may
//! not mount. The job `Virtual machine` of CI has one (docs/testing.md).

use rcl_rt::op::FILE;
use rcl_rt::value::Value;

use crate::on::{On, s, strs};

/// Whether the machine has SELinux in enforcing mode. Where
/// `RCL_TEST_SELINUX` is not empty, it must.
fn enforcing(on: &On) -> bool {
    let mode = on.sh("cat /sys/fs/selinux/enforce 2>/dev/null || echo none", &[]);
    let required = std::env::var("RCL_TEST_SELINUX").unwrap_or_default();
    let enforcing = mode.trim_end() == "1";
    assert!(
        enforcing || required.is_empty(),
        "RCL_TEST_SELINUX asks for SELinux in enforcing mode: {mode}"
    );
    enforcing
}

/// A directory below `/var/www`, where the policy has a label for each path:
/// `httpd_sys_content_t`, and `httpd_sys_script_exec_t` below `cgi-bin`. It
/// has none for the files below `/tmp`.
struct Site<'a> {
    on: &'a On,
    dir: String,
}

impl<'a> Site<'a> {
    /// `None` on a machine without SELinux in enforcing mode, or where the
    /// test cannot be root.
    fn new(on: &'a On) -> Option<Site<'a>> {
        if !enforcing(on) {
            eprintln!("skipped: the machine has no SELinux in enforcing mode");
            return None;
        }
        let script = "mkdir -p /var/www && restorecon /var/www && d=$(mktemp -d /var/www/rcl-XXXXXX) \
                      && chmod 755 \"$d\" && chown \"$1:$2\" \"$d\" && printf %s \"$d\"";
        let ids = [on.uid.to_string(), on.gid.to_string()];
        let dir = on.sh_as_root(script, &[&ids[0], &ids[1]]);
        if dir.is_none() {
            eprintln!("skipped: the test cannot be root on this machine");
        }
        Some(Site { on, dir: dir? })
    }

    fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.dir)
    }

    fn at(&self, name: &str) -> (&'static str, Value) {
        ("path", s(&self.path(name)))
    }

    /// Runs a script of the user in the directory.
    fn sh(&self, script: &str, args: &[&str]) -> String {
        let script = format!("cd '{}' || exit; {script}", self.dir);
        self.on.sh(&script, args).trim_end().to_owned()
    }

    fn label(&self, name: &str) -> String {
        self.sh("stat -c %C \"$1\"", &[name])
    }

    /// The label that the policy has for the path. `restorecon` leaves the
    /// user of a label as it is, so only the type counts.
    #[track_caller]
    fn has_the_label_of_the_policy(&self, row: &str, name: &str, want: &str) {
        let policy = self.sh("matchpathcon -n \"$1\"", &[&self.path(name)]);
        assert_eq!(kind(&policy), want, "{row}: the policy for {name}");
        assert_eq!(kind(&self.label(name)), want, "{row}: {name}");
    }
}

impl Drop for Site<'_> {
    fn drop(&mut self) {
        let _ = self.on.sh_as_root("rm -rf \"$1\"", &[&self.dir]);
    }
}

/// The type of a label, its third part.
fn kind(label: &str) -> &str {
    label.split(':').nth(2).unwrap_or(label)
}

fn content(text: &str) -> (&'static str, Value) {
    ("content", s(text))
}

pub fn s4_2_a_new_file_gets_the_label_of_the_policy(on: &On) {
    let Some(site) = Site::new(on) else { return };
    // A new entry gets its first label from its directory. Of these
    // directories only the first one has the label of the policy.
    site.sh(
        "mkdir plain odd cgi-bin && chcon -t etc_t odd && ln -s \"$PWD/cgi-bin/linked\" link",
        &[],
    );
    for (row, path, name, want) in [
        (
            "the label of its directory",
            "plain/file",
            "plain/file",
            "httpd_sys_content_t",
        ),
        (
            "in a directory with another label",
            "odd/file",
            "odd/file",
            "httpd_sys_content_t",
        ),
        (
            "in a directory with a default label of its own",
            "cgi-bin/file",
            "cgi-bin/file",
            "httpd_sys_script_exec_t",
        ),
        (
            "through a link to nothing",
            "link",
            "cgi-bin/linked",
            "httpd_sys_script_exec_t",
        ),
    ] {
        on.changes(row, &FILE, &[site.at(path), content("text")]);
        site.has_the_label_of_the_policy(row, name, want);
    }
}

/// The label is there when `validate` runs, because a checker may open only
/// files with the labels of its own.
pub fn s4_2_a_replaced_file_keeps_its_label(on: &On) {
    let Some(site) = Site::new(on) else { return };
    site.sh(
        "echo old >file && chcon -t httpd_log_t file && ln -s file link",
        &[],
    );
    let label = site.label("file");
    assert_eq!(kind(&label), "httpd_log_t");
    let check = "[ \"$(stat -c %C \"$2\")\" = \"$1\" ]";
    let validate = strs(&["sh", "-c", check, "check", &label]);
    for (row, path, more) in [
        ("another content", "file", vec![content("new")]),
        ("through a link", "link", vec![content("newer")]),
        (
            "checked by validate",
            "file",
            vec![content("newest"), ("validate", validate)],
        ),
        (
            "another mode in place",
            "file",
            vec![content("newest"), ("mode", Value::int(0o600))],
        ),
    ] {
        on.changes(row, &FILE, &[vec![site.at(path)], more].concat());
        assert_eq!(site.label("file"), label, "{row}");
    }
}

/// The copy is written as `file` writes a file, so the same two rules hold
/// for its own path.
pub fn s4_2_backup_gets_the_label_of_its_own_path(on: &On) {
    let Some(site) = Site::new(on) else { return };
    site.sh(
        "mkdir cgi-bin && echo v1 >file && chcon -t httpd_log_t file",
        &[],
    );
    let label = site.label("file");
    let backup = ("backup", s(&site.path("cgi-bin/copy")));
    let write = |row, text| {
        on.changes(
            row,
            &FILE,
            &[site.at("file"), content(text), backup.clone()],
        );
        assert_eq!(site.label("file"), label, "{row}");
    };
    write("a new copy", "v2");
    site.has_the_label_of_the_policy("a new copy", "cgi-bin/copy", "httpd_sys_script_exec_t");
    site.sh("chcon -t etc_t cgi-bin/copy", &[]);
    let copy = site.label("cgi-bin/copy");
    write("the next copy", "v3");
    assert_eq!(site.label("cgi-bin/copy"), copy, "the next copy");
    assert_eq!(site.sh("cat cgi-bin/copy", &[]), "v2");
}

/// A file system that is mounted at the directory `mount` of the test, for
/// as long as this lives.
struct Mount<'a>(&'a On);

impl Drop for Mount<'_> {
    fn drop(&mut self) {
        let _ = self.0.sh_as_root("umount mount", &[]);
    }
}

/// vfat stores no label, and the option `context` of a mount gives one to
/// every file: both refuse to set any. Nothing is to be set there, so
/// nothing fails and nothing warns.
pub fn s4_2_a_file_system_whose_files_have_one_label(on: &On) {
    let selinux = enforcing(on);
    on.sh("mkdir mount", &[]);
    // A container has no /dev/loop-control. The mount of BusyBox then tries a
    // million loop devices one after the other, for up to a minute.
    let vfat = "[ -c /dev/loop-control ] && truncate -s 8M image && mkfs.vfat image >/dev/null 2>&1 \
                && mount -t vfat -o \"loop,uid=$1,gid=$2\" image mount 2>/dev/null";
    let context =
        "mount -t tmpfs -o \"uid=$1,gid=$2,context=system_u:object_r:etc_t:s0\" none mount";
    let ids = [on.uid.to_string(), on.gid.to_string()];
    for (row, mount, needs_selinux) in [("vfat", vfat, false), ("context", context, true)] {
        if needs_selinux && !selinux {
            continue;
        }
        let mount = format!("{{ {mount}; }} && echo mounted || echo refused");
        let done = on.sh_as_root(&mount, &[&ids[0], &ids[1]]);
        if done.as_deref() != Some("mounted\n") {
            assert!(!selinux || done.is_none(), "{row}: {done:?}");
            eprintln!("skipped a part: the test cannot mount {row} on this machine");
            continue;
        }
        let _mount = Mount(on);
        let args = |text: &str| {
            vec![
                ("path", on.at("mount/file")),
                content(text),
                ("backup", on.at("mount/copy")),
            ]
        };
        on.changes(&format!("{row}: a new file"), &FILE, &args("v1"));
        on.changes(&format!("{row}: a new copy"), &FILE, &args("v2"));
        on.changes(&format!("{row}: the next copy"), &FILE, &args("v3"));
        assert_eq!(on.get("mount/file").text(), "v3", "{row}");
        assert_eq!(on.get("mount/copy").text(), "v2", "{row}");
        assert_eq!(on.names("mount"), ["copy", "file"], "{row}");
    }
}
