//! Tests of `rcl-spec` with archives at `file://` addresses. No case uses
//! the network.
//!
//! The functions read environment variables, so this test is a program
//! without the test harness (`harness = false`): it sets the variables for
//! each case and runs the cases one after the other. Only the case
//! `concurrent` starts threads, and they do not change the environment.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rcl_spec::Lock;
use sha2::{Digest, Sha256};

const C1: &str = "1111111111111111111111111111111111111111";
const C2: &str = "2222222222222222222222222222222222222222";

/// The files of the archive of `C1`. Only those under `spec/`, `std/`,
/// `conformance/` and `examples/` are taken.
const FILES_1: &[(&str, &str)] = &[
    ("README.md", "the repository\n"),
    ("design/plan.md", "not taken\n"),
    ("spec/language.md", "the language\n"),
    ("spec/contracts/core.yaml", "operations: []\n"),
    ("std/README.md", "the standard modules\n"),
    ("conformance/run/a.yaml", "cases: []\n"),
    ("examples/hello.rcl", "message \"hello\"\n"),
];

/// The files of the archive of `C2`: one changed, one removed, one added.
const FILES_2: &[(&str, &str)] = &[
    ("spec/language.md", "the language, revised\n"),
    ("spec/contracts/core.yaml", "operations: []\n"),
    ("spec/values.md", "values\n"),
    ("conformance/run/a.yaml", "cases: []\n"),
    ("examples/hello.rcl", "message \"hello\"\n"),
    ("std/prelude.rcl", "\n"),
];

/// The variables that the crate reads.
const VARS: [&str; 5] = [
    "RUNCIL_SPEC_DIR",
    "RUNCIL_SPEC_CACHE",
    "RUNCIL_OFFLINE",
    "CARGO_NET_OFFLINE",
    "XDG_CACHE_HOME",
];

/// The directories of one case.
struct Case {
    base: PathBuf,
    /// The repository at a `file://` address, with `archive/<commit>.tar.gz`.
    repo: PathBuf,
    /// The root of a repository that pins the specification.
    root: PathBuf,
    cache: PathBuf,
}

impl Case {
    /// New directories for the case `name`, the archives of `C1` and `C2`,
    /// and the variables of the environment with only the cache set.
    fn new(name: &str) -> Case {
        // The space in the path tests the file URL and the arguments of
        // `tar` and `curl`.
        let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("rcl spec")
            .join(name);
        let _ = fs::remove_dir_all(&base);
        let case = Case {
            repo: base.join("repo"),
            root: base.join("root"),
            cache: base.join("cache"),
            base,
        };
        fs::create_dir_all(case.repo.join("archive")).unwrap();
        fs::create_dir_all(&case.root).unwrap();
        case.archive(C1, FILES_1);
        case.archive(C2, FILES_2);
        set(&[("RUNCIL_SPEC_CACHE", case.cache.to_str().unwrap())]);
        case
    }

    /// The `file://` address of the repository, with every byte of the path
    /// that is not a letter, a digit or one of `-._~/` percent-encoded.
    fn url(&self) -> String {
        let mut url = "file://".to_owned();
        for b in self.repo.to_str().unwrap().bytes() {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                url.push(char::from(b));
            } else {
                url += &format!("%{b:02X}");
            }
        }
        url
    }

    /// Writes the archive of `commit`, with a top directory as a forge
    /// writes it.
    fn archive(&self, commit: &str, files: &[(&str, &str)]) {
        let top = format!("rnclang-{commit}");
        let src = self.base.join("src");
        for (path, text) in files {
            let path = src.join(&top).join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let archive = self.repo.join(format!("archive/{commit}.tar.gz"));
        sh(Command::new("tar")
            .arg("-czf")
            .arg(archive)
            .arg("-C")
            .arg(&src)
            .arg(&top));
    }

    /// The lock of `commit` with the taken files of `files`.
    fn lock(&self, commit: &str, files: &[(&str, &str)]) -> Lock {
        let take = ["spec", "std", "conformance", "examples"];
        Lock {
            repository: self.url(),
            commit: commit.to_owned(),
            take: take.map(str::to_owned).to_vec(),
            files: files
                .iter()
                .filter(|(p, _)| take.iter().any(|t| p.starts_with(&format!("{t}/"))))
                .map(|(p, text)| ((*p).to_owned(), sha256(text)))
                .collect(),
        }
    }

    fn write_lock(&self, lock: &Lock) {
        fs::write(self.root.join("spec.lock"), lock.to_string()).unwrap();
    }

    fn dir(&self) -> PathBuf {
        self.root.join("rnclang")
    }

    fn cached(&self, commit: &str) -> PathBuf {
        self.cache.join(format!("{commit}.tar.gz"))
    }
}

/// Sets the variables of the crate: the named ones to their values, the
/// others unset.
fn set(vars: &[(&str, &str)]) {
    for name in VARS {
        match vars.iter().find(|(n, _)| *n == name) {
            // SAFETY: this test is a program without the test harness
            // (`harness = false`), and no other thread runs while a case
            // sets the environment.
            Some((_, value)) => unsafe { std::env::set_var(name, value) },
            // SAFETY: as above.
            None => unsafe { std::env::remove_var(name) },
        }
    }
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sh(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The files under `dir` with their text, by path.
fn tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.file_type().unwrap().is_dir() {
                walk(&entry.path(), &rel, out);
            } else {
                out.insert(rel, fs::read_to_string(entry.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, "", &mut out);
    out
}

/// What `rnclang/` must hold for the lock of `commit` with `files`.
fn expected(commit: &str, files: &[(&str, &str)]) -> BTreeMap<String, String> {
    let take = ["spec/", "std/", "conformance/", "examples/"];
    let mut out: BTreeMap<String, String> = files
        .iter()
        .filter(|(p, _)| take.iter().any(|t| p.starts_with(t)))
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    out.insert(".pin".to_owned(), format!("{commit}\n"));
    out
}

/// A new clone: the files are downloaded into the cache and into `rnclang/`.
fn new_clone() {
    let case = Case::new("new-clone");
    case.write_lock(&case.lock(C1, FILES_1));
    let dir = rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(dir, case.dir());
    assert_eq!(tree(&dir), expected(C1, FILES_1));
    assert!(case.cached(C1).is_file());
    assert_eq!(names(&case.root), ["rnclang", "rnclang.lock", "spec.lock"]);
}

/// The names in a directory, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The inode of a directory: it changes when the directory is replaced.
fn inode(dir: &Path) -> u64 {
    fs::metadata(dir).unwrap().ino()
}

/// A second call finds the directory that the first one made complete, pin
/// and all, and needs neither the cache nor the network. It writes nothing:
/// the build script tells cargo to watch `rnclang/`, and a write would run
/// the script at every build.
fn second_call() {
    let case = Case::new("second-call");
    case.write_lock(&case.lock(C1, FILES_1));
    rcl_spec::ensure(&case.root).unwrap();
    let before = inode(&case.dir());
    let times = mtimes(&case.dir());
    fs::remove_file(case.cached(C1)).unwrap();
    fs::remove_dir_all(&case.repo).unwrap();
    set(&[
        ("RUNCIL_SPEC_CACHE", case.cache.to_str().unwrap()),
        ("RUNCIL_OFFLINE", "1"),
    ]);
    rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(inode(&case.dir()), before);
    assert_eq!(mtimes(&case.dir()), times);
    assert_eq!(tree(&case.dir()), expected(C1, FILES_1));
}

/// The time of the last change of every file and directory under `dir`.
fn mtimes(dir: &Path) -> BTreeMap<PathBuf, std::time::SystemTime> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        out.insert(d.clone(), fs::metadata(&d).unwrap().modified().unwrap());
        for entry in fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                out.insert(
                    path.clone(),
                    fs::metadata(&path).unwrap().modified().unwrap(),
                );
            }
        }
    }
    out
}

/// A filled directory with a wrong file is replaced, and nothing is left
/// next to it.
fn replace_filled() {
    let case = Case::new("replace-filled");
    case.write_lock(&case.lock(C1, FILES_1));
    rcl_spec::ensure(&case.root).unwrap();
    let before = inode(&case.dir());
    fs::write(case.dir().join("conformance/run/a.yaml"), "cases: [1]\n").unwrap();
    rcl_spec::ensure(&case.root).unwrap();
    assert_ne!(inode(&case.dir()), before);
    assert_eq!(tree(&case.dir()), expected(C1, FILES_1));
    assert_eq!(names(&case.root), ["rnclang", "rnclang.lock", "spec.lock"]);
}

/// A process that died leaves `rnclang.new/` or `rnclang.old/`. The next
/// call removes them. If it died between the two renames, `rnclang/` is
/// missing, and the next call puts `rnclang.old/` back and verifies it, with
/// no archive and no network.
fn leftovers() {
    let case = Case::new("leftovers");
    case.write_lock(&case.lock(C1, FILES_1));
    rcl_spec::ensure(&case.root).unwrap();
    let before = inode(&case.dir());
    for dir in ["rnclang.new/spec", "rnclang.old/std"] {
        fs::create_dir_all(case.root.join(dir)).unwrap();
        fs::write(case.root.join(dir).join("half.md"), "\n").unwrap();
    }
    rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(inode(&case.dir()), before);
    assert_eq!(names(&case.root), ["rnclang", "rnclang.lock", "spec.lock"]);

    fs::rename(case.dir(), case.root.join("rnclang.old")).unwrap();
    fs::create_dir_all(case.root.join("rnclang.new/spec")).unwrap();
    fs::remove_file(case.cached(C1)).unwrap();
    set(&[
        ("RUNCIL_SPEC_CACHE", case.cache.to_str().unwrap()),
        ("RUNCIL_OFFLINE", "1"),
    ]);
    rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(inode(&case.dir()), before);
    assert_eq!(tree(&case.dir()), expected(C1, FILES_1));
    assert_eq!(names(&case.root), ["rnclang", "rnclang.lock", "spec.lock"]);
}

/// Threads that call `ensure` at the same time all end with the complete
/// directory: the lock makes the others wait.
fn concurrent() {
    let case = Case::new("concurrent");
    case.write_lock(&case.lock(C1, FILES_1));
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let root = case.root.clone();
            std::thread::spawn(move || rcl_spec::ensure(&root))
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap().unwrap(), case.dir());
    }
    assert_eq!(tree(&case.dir()), expected(C1, FILES_1));
    assert_eq!(names(&case.root), ["rnclang", "rnclang.lock", "spec.lock"]);
}

/// Without a network: a complete directory needs nothing, and an empty or
/// missing one is made from the cache.
fn offline_from_cache() {
    let case = Case::new("offline-from-cache");
    case.write_lock(&case.lock(C1, FILES_1));
    rcl_spec::ensure(&case.root).unwrap();
    fs::remove_dir_all(&case.repo).unwrap();
    set(&[
        ("RUNCIL_SPEC_CACHE", case.cache.to_str().unwrap()),
        ("RUNCIL_OFFLINE", "1"),
    ]);
    rcl_spec::ensure(&case.root).unwrap();

    fs::remove_dir_all(case.dir()).unwrap();
    fs::create_dir(case.dir()).unwrap();
    rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(tree(&case.dir()), expected(C1, FILES_1));

    fs::remove_dir_all(case.dir()).unwrap();
    rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(tree(&case.dir()), expected(C1, FILES_1));
}

/// A changed byte, a file too many and a missing file are restored.
fn restore() {
    let case = Case::new("restore");
    case.write_lock(&case.lock(C1, FILES_1));
    rcl_spec::ensure(&case.root).unwrap();

    let file = case.dir().join("spec/language.md");
    fs::write(&file, "the languagE\n").unwrap();
    rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "the language\n");

    fs::write(case.dir().join("spec/extra.md"), "\n").unwrap();
    fs::remove_file(case.dir().join("std/README.md")).unwrap();
    rcl_spec::ensure(&case.root).unwrap();
    assert_eq!(tree(&case.dir()), expected(C1, FILES_1));
}

/// A changed digest in the lock is an error that names the file, and the
/// archive leaves the cache.
fn wrong_digest() {
    let case = Case::new("wrong-digest");
    let mut lock = case.lock(C1, FILES_1);
    lock.files
        .insert("spec/language.md".to_owned(), sha256("another text\n"));
    case.write_lock(&lock);
    let err = rcl_spec::ensure(&case.root).unwrap_err().to_string();
    assert!(err.contains("spec/language.md"), "{err}");
    assert!(!case.cached(C1).exists());
    assert!(!case.dir().exists());
}

/// A file of the lock that the archive does not have is an error that names
/// it.
fn missing_file() {
    let case = Case::new("missing-file");
    let mut lock = case.lock(C1, FILES_1);
    lock.files
        .insert("spec/gone.md".to_owned(), sha256("gone\n"));
    case.write_lock(&lock);
    let err = rcl_spec::ensure(&case.root).unwrap_err().to_string();
    assert!(err.contains("spec/gone.md"), "{err}");
    assert!(!case.cached(C1).exists());
}

/// Offline, with nothing in the directory and in the cache, the error names
/// the commit, the address and `RUNCIL_SPEC_DIR`.
fn offline_without_cache() {
    for var in [("RUNCIL_OFFLINE", "1"), ("CARGO_NET_OFFLINE", "true")] {
        let case = Case::new("offline-without-cache");
        case.write_lock(&case.lock(C1, FILES_1));
        set(&[("RUNCIL_SPEC_CACHE", case.cache.to_str().unwrap()), var]);
        let err = rcl_spec::ensure(&case.root).unwrap_err().to_string();
        let url = format!("{}/archive/{C1}.tar.gz", case.url());
        assert!(err.contains(C1), "{err}");
        assert!(err.contains(&url), "{err}");
        assert!(err.contains("RUNCIL_SPEC_DIR"), "{err}");
        assert!(!case.dir().exists());
    }
}

/// `RUNCIL_SPEC_DIR` is used as it is, without a lock.
fn spec_dir() {
    let case = Case::new("spec-dir");
    let other = case.base.join("checkout");
    set(&[("RUNCIL_SPEC_DIR", other.to_str().unwrap())]);
    assert_eq!(rcl_spec::ensure(&case.root).unwrap(), other);
}

/// Without `RUNCIL_SPEC_CACHE`, the cache is under `XDG_CACHE_HOME`.
fn xdg_cache() {
    let case = Case::new("xdg-cache");
    case.write_lock(&case.lock(C1, FILES_1));
    let xdg = case.base.join("xdg");
    set(&[("XDG_CACHE_HOME", xdg.to_str().unwrap())]);
    rcl_spec::ensure(&case.root).unwrap();
    assert!(xdg.join(format!("rnclang/spec/{C1}.tar.gz")).is_file());
}

/// `check` passes for the lock that the archive gives and fails after a
/// hand edit.
fn check() {
    let case = Case::new("check");
    let lock = case.lock(C1, FILES_1);
    case.write_lock(&lock);
    rcl_spec::check(&case.root).unwrap();

    let mut edited = lock.clone();
    edited.files.remove("std/README.md");
    case.write_lock(&edited);
    let err = rcl_spec::check(&case.root).unwrap_err().to_string();
    assert!(err.contains("std/README.md"), "{err}");
    // A difference removes the archive from the cache, which may be the
    // wrong part.
    assert!(!case.cached(C1).exists());

    let text = lock.to_string().replace("take spec", "take  spec");
    fs::write(case.root.join("spec.lock"), &text).unwrap();
    assert!(rcl_spec::check(&case.root).is_err());

    let text = lock.to_string().replace("# The pinned", "# A pinned");
    fs::write(case.root.join("spec.lock"), &text).unwrap();
    assert!(rcl_spec::check(&case.root).is_err());
}

/// `update` to a full commit id writes the lock and fills the directory. It
/// downloads the archive again and does not use the copy in the cache, and a
/// lock file that a dead process left does not stop it.
fn update_commit() {
    let case = Case::new("update-commit");
    case.write_lock(&case.lock(C1, FILES_1));
    rcl_spec::ensure(&case.root).unwrap();
    fs::create_dir_all(&case.cache).unwrap();
    fs::copy(
        case.repo.join(format!("archive/{C1}.tar.gz")),
        case.cached(C2),
    )
    .unwrap();
    fs::write(case.root.join("spec.lock.new"), "half").unwrap();
    rcl_spec::update(&case.root, C2).unwrap();
    let text = fs::read_to_string(case.root.join("spec.lock")).unwrap();
    assert_eq!(text, case.lock(C2, FILES_2).to_string());
    assert_eq!(tree(&case.dir()), expected(C2, FILES_2));
    assert_eq!(names(&case.root), ["rnclang", "rnclang.lock", "spec.lock"]);
    rcl_spec::check(&case.root).unwrap();
}

/// `update` resolves a branch, a light tag and an annotated tag with
/// `git ls-remote`.
fn update_name() {
    let case = Case::new("update-name");
    let git = |args: &[&str]| {
        sh(Command::new("git")
            .arg("-C")
            .arg(&case.repo)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args))
    };
    git(&["-c", "init.defaultBranch=main", "init", "--quiet"]);
    git(&["commit", "--quiet", "--allow-empty", "--message", "one"]);
    git(&["tag", "light"]);
    git(&["tag", "--annotate", "--message", "two", "annotated"]);
    git(&["branch", "topic"]);
    let commit = git(&["rev-parse", "HEAD"]).trim().to_owned();
    case.archive(&commit, FILES_2);
    for name in ["light", "annotated", "topic"] {
        case.write_lock(&case.lock(C1, FILES_1));
        rcl_spec::update(&case.root, name).unwrap();
        let lock = Lock::read(&case.root).unwrap();
        assert_eq!(lock.commit, commit, "{name}");
    }
    let err = rcl_spec::update(&case.root, "nothing")
        .unwrap_err()
        .to_string();
    assert!(err.contains("nothing"), "{err}");
}

/// An archive with a path that a lock cannot hold is refused by `update`.
fn update_refuses_space() {
    let case = Case::new("update-refuses-space");
    let c3 = "3333333333333333333333333333333333333333";
    let mut files = FILES_1.to_vec();
    files.push(("spec/a b.md", "\n"));
    case.archive(c3, &files);
    case.write_lock(&case.lock(C1, FILES_1));
    let err = rcl_spec::update(&case.root, c3).unwrap_err().to_string();
    assert!(err.contains("spec/a b.md"), "{err}");
    assert_eq!(Lock::read(&case.root).unwrap().commit, C1);
}

/// What the parser of a lock refuses.
fn parse_refuses() {
    let digest = sha256("");
    let head = format!("repository file:///r\ncommit {C1}\ntake spec\n");
    let rows: &[(&str, String)] = &[
        ("a space", format!("{head}file {digest} spec/a b.md\n")),
        ("`..`", format!("{head}file {digest} spec/../x.md\n")),
        (
            "an absolute path",
            format!("{head}file {digest} /spec/x.md\n"),
        ),
        ("an empty part", format!("{head}file {digest} spec//x.md\n")),
        (
            "unsorted",
            format!("{head}file {digest} spec/b\nfile {digest} spec/a\n"),
        ),
        (
            "twice",
            format!("{head}file {digest} spec/a\nfile {digest} spec/a\n"),
        ),
        ("not taken", format!("{head}file {digest} std/a\n")),
        ("a short digest", format!("{head}file abc spec/a\n")),
        (
            "a short commit",
            "repository file:///r\ncommit 1234\ntake spec\n".to_owned(),
        ),
        ("no commit", "repository file:///r\ntake spec\n".to_owned()),
        ("an unknown entry", format!("{head}files {digest} spec/a\n")),
        ("two commits", format!("{head}commit {C2}\n")),
    ];
    for (what, text) in rows {
        assert!(Lock::parse(text).is_err(), "{what} is accepted:\n{text}");
    }
    let text = format!("{head}file {digest} spec/a\nfile {digest} spec/b/c\n");
    let lock = Lock::parse(&text).unwrap();
    assert_eq!(Lock::parse(&lock.to_string()).unwrap(), lock);
}

fn main() {
    let cases: &[(&str, fn())] = &[
        ("new_clone", new_clone),
        ("second_call", second_call),
        ("replace_filled", replace_filled),
        ("leftovers", leftovers),
        ("concurrent", concurrent),
        ("offline_from_cache", offline_from_cache),
        ("restore", restore),
        ("wrong_digest", wrong_digest),
        ("missing_file", missing_file),
        ("offline_without_cache", offline_without_cache),
        ("spec_dir", spec_dir),
        ("xdg_cache", xdg_cache),
        ("check", check),
        ("update_commit", update_commit),
        ("update_name", update_name),
        ("update_refuses_space", update_refuses_space),
        ("parse_refuses", parse_refuses),
    ];
    for (name, case) in cases {
        println!("case {name}");
        case();
    }
    println!("{} cases passed", cases.len());
}
