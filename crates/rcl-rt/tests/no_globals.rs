//! The runtime has no global state (AGENTS.md, design/runtime.md,
//! section 2). This test reads the sources and fails on a construct that
//! makes a mutable or lazy global.

use std::path::Path;

const FORBIDDEN: [&str; 9] = [
    "static mut",
    "LazyLock",
    "LazyCell",
    "OnceLock",
    "OnceCell",
    "lazy_static",
    "once_cell",
    "thread_local!",
    "UnsafeCell",
];

/// Types whose presence in a `static` would make it mutable.
const INTERIOR: [&str; 4] = ["Atomic", "Mutex", "RwLock", "Cell<"];

fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn the_runtime_has_no_global_state() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(!files.is_empty());
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            let bad = FORBIDDEN.iter().any(|f| code.contains(f))
                || (code.trim_start().starts_with("static ") || code.contains(" static "))
                    && INTERIOR.iter().any(|t| code.contains(t));
            if bad {
                found.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "global state:\n{}", found.join("\n"));
}
