//! The file of known hosts, in the format of OpenSSH (sessions.md, section
//! 4.2; sshd(8), section "SSH_KNOWN_HOSTS FILE FORMAT").
//!
//! A line holds an optional marker, a list of host patterns, a key type and
//! the key in base64. A pattern is a name, `[name]:port` for another port
//! than 22, a name with the wildcards `*` and `?`, a pattern after `!` that
//! excludes, or a hashed name `|1|salt|hash` with HMAC-SHA1. Names are
//! compared without case. A line with the marker `@revoked` names a key that
//! is never accepted; a line with `@cert-authority` names an authority,
//! which the runtime does not use.
//!
//! The runtime reads and writes the file itself. A new line is added with
//! one write, at the end of the file, under an exclusive lock on the file,
//! so that programs that meet new machines at the same moment each add a
//! whole line.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use data_encoding::{BASE64, BASE64_NOPAD};
use ring::{digest, hmac};

/// A public key: its type and its encoding in the SSH wire format.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Key {
    /// The type that the encoding starts with, such as `ssh-ed25519`.
    pub kind: String,
    /// The encoding, which starts with the type.
    pub blob: Vec<u8>,
}

impl Key {
    /// The key of an encoding in the SSH wire format, or `None` if it does
    /// not start with a type.
    pub fn from_blob(blob: Vec<u8>) -> Option<Key> {
        let len = u32::from_be_bytes(blob.get(..4)?.try_into().ok()?);
        let end = 4usize.checked_add(usize::try_from(len).ok()?)?;
        let kind = std::str::from_utf8(blob.get(4..end)?).ok()?.to_owned();
        if kind.is_empty() {
            return None;
        }
        Some(Key { kind, blob })
    }

    /// The key of a text such as `ssh-ed25519 AAAA... comment`: the type,
    /// the key in base64, and anything after. The type must be the one that
    /// the encoding starts with.
    pub fn parse(text: &str) -> Option<Key> {
        let mut words = text.split_whitespace();
        let kind = words.next()?;
        let blob = BASE64.decode(words.next()?.as_bytes()).ok()?;
        Key::from_blob(blob).filter(|k| k.kind == kind)
    }

    /// The fingerprint as OpenSSH shows it: `SHA256:` and the digest of the
    /// encoding in base64 without padding.
    pub fn fingerprint(&self) -> String {
        let sum = digest::digest(&digest::SHA256, &self.blob);
        format!("SHA256:{}", BASE64_NOPAD.encode(sum.as_ref()))
    }

    /// The key as the file writes it: the type and the base64.
    pub fn text(&self) -> String {
        format!("{} {}", self.kind, BASE64.encode(&self.blob))
    }
}

/// What the file says about the key of a machine.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// A line for the host has this key.
    Known,
    /// A line `@revoked` for the host has this key: the line number,
    /// counted from 1.
    Revoked(usize),
    /// Lines name the host, and none has this key: the first such line with
    /// the same type of key, or else the first line, and its key.
    Differs(usize, Key),
    /// No line names the host.
    Unknown,
}

/// The name that the file holds for a host and a port: the host in lower
/// case, in brackets with the port unless the port is 22.
pub fn name(host: &str, port: u16) -> String {
    let host = host.to_lowercase();
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

/// A line of the file that matters for a host.
struct Entry {
    number: usize,
    revoked: bool,
    key: Option<Key>,
}

/// The lines of `text` whose patterns match `name`, without the lines of
/// authorities.
fn entries(text: &str, name: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let Some(mut first) = words.next() else {
            continue;
        };
        let mut revoked = false;
        if first.starts_with('@') {
            match first {
                "@revoked" => revoked = true,
                _ => continue,
            }
            let Some(next) = words.next() else {
                continue;
            };
            first = next;
        }
        if !matches_list(first, name) {
            continue;
        }
        let rest: Vec<&str> = words.collect();
        out.push(Entry {
            number: i + 1,
            revoked,
            key: Key::parse(&rest.join(" ")),
        });
    }
    out
}

/// Whether the list of patterns `list` names `name`: one pattern names it,
/// and no pattern after `!` does.
fn matches_list(list: &str, name: &str) -> bool {
    let mut found = false;
    for pattern in list.split(',') {
        if let Some(negated) = pattern.strip_prefix('!') {
            if matches(negated, name) {
                return false;
            }
        } else if matches(pattern, name) {
            found = true;
        }
    }
    found
}

/// Whether one pattern names `name`, which is in lower case.
fn matches(pattern: &str, name: &str) -> bool {
    if let Some(hashed) = pattern.strip_prefix("|1|") {
        return hashed_matches(hashed, name);
    }
    let pattern = pattern.to_lowercase();
    wildcard(pattern.as_bytes(), name.as_bytes())
}

/// `salt|hash` of a hashed name, both in base64: the HMAC-SHA1 of the name
/// with the salt as the key.
fn hashed_matches(hashed: &str, name: &str) -> bool {
    let Some((salt, hash)) = hashed.split_once('|') else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (
        BASE64.decode(salt.as_bytes()),
        BASE64.decode(hash.as_bytes()),
    ) else {
        return false;
    };
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt);
    hmac::verify(&key, name.as_bytes(), &hash).is_ok()
}

/// A pattern with `*` for any text and `?` for one character.
fn wildcard(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p.min(pattern.len())..].iter().all(|c| *c == b'*')
}

/// What `text`, the content of a file of known hosts, says about `key` for
/// the host with the file name `name`.
pub fn check(text: &str, name: &str, key: &Key) -> Verdict {
    let entries = entries(text, name);
    if let Some(e) = entries
        .iter()
        .find(|e| e.revoked && e.key.as_ref() == Some(key))
    {
        return Verdict::Revoked(e.number);
    }
    let plain: Vec<&Entry> = entries.iter().filter(|e| !e.revoked).collect();
    if plain.iter().any(|e| e.key.as_ref() == Some(key)) {
        return Verdict::Known;
    }
    let other = plain
        .iter()
        .find(|e| e.key.as_ref().is_some_and(|k| k.kind == key.kind))
        .or_else(|| plain.iter().find(|e| e.key.is_some()));
    match other {
        Some(Entry {
            number,
            key: Some(k),
            ..
        }) => Verdict::Differs(*number, k.clone()),
        _ => Verdict::Unknown,
    }
}

/// The types of the keys that `text` holds for `name`, in the order of
/// their first lines, without revoked keys. A client asks for these types
/// first, so that a machine shows a key that the file can confirm.
pub fn kinds(text: &str, name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in entries(text, name) {
        if let (false, Some(k)) = (e.revoked, e.key)
            && !out.contains(&k.kind)
        {
            out.push(k.kind);
        }
    }
    out
}

/// The content of the file at `path`, or an empty text if it does not
/// exist.
pub fn read(path: &Path) -> io::Result<String> {
    match fs::read(path) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Adds `key` for `name` to the file at `path`, unless the file names the
/// host by now, and gives what the file said before the line was added.
///
/// The file is created with the mode `0o600` if it does not exist, and its
/// directory with `0o700`. The check and the write happen under an
/// exclusive lock on the file, and the line is one write at the end, so a
/// line that another program adds at the same time is neither lost nor
/// mixed with this one.
pub fn add(path: &Path, name: &str, key: &Key) -> io::Result<Verdict> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && !dir.exists()
    {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    file.lock()?;
    let result = add_locked(&mut file, name, key);
    let unlocked = file.unlock();
    let verdict = result?;
    unlocked?;
    Ok(verdict)
}

fn add_locked(file: &mut File, name: &str, key: &Key) -> io::Result<Verdict> {
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let verdict = check(&text, name, key);
    if verdict != Verdict::Unknown {
        return Ok(verdict);
    }
    let mut line = String::new();
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        line.push('\n');
    }
    line.push_str(name);
    line.push(' ');
    line.push_str(&key.text());
    line.push('\n');
    file.write_all(line.as_bytes())?;
    file.sync_data()?;
    Ok(Verdict::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key of the type `ssh-ed25519` whose 32 bytes all have the value
    /// `fill`.
    fn ed25519(fill: u8) -> Key {
        let mut blob = Vec::new();
        blob.extend_from_slice(&11u32.to_be_bytes());
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&32u32.to_be_bytes());
        blob.extend_from_slice(&[fill; 32]);
        Key::from_blob(blob).unwrap()
    }

    fn rsa() -> Key {
        let mut blob = Vec::new();
        blob.extend_from_slice(&7u32.to_be_bytes());
        blob.extend_from_slice(b"ssh-rsa");
        blob.extend_from_slice(&[1, 2, 3]);
        Key::from_blob(blob).unwrap()
    }

    /// The hashed form of `name` with a fixed salt, as `ssh-keygen -H`
    /// writes it.
    fn hashed(name: &str) -> String {
        let salt = [7u8; 20];
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt);
        let tag = hmac::sign(&key, name.as_bytes());
        format!(
            "|1|{}|{}",
            BASE64.encode(&salt),
            BASE64.encode(tag.as_ref())
        )
    }

    #[test]
    fn names_have_brackets_for_another_port() {
        assert_eq!(name("Web.Example", 22), "web.example");
        assert_eq!(name("10.0.0.1", 2222), "[10.0.0.1]:2222");
    }

    #[test]
    fn a_key_reads_and_writes_its_text() {
        let key = ed25519(1);
        assert_eq!(Key::parse(&key.text()), Some(key.clone()));
        assert_eq!(
            Key::parse(&format!("{} comment", key.text())),
            Some(key.clone())
        );
        let other_type = key.text().replace("ssh-ed25519", "ssh-rsa");
        assert_eq!(Key::parse(&other_type), None);
        assert_eq!(Key::parse("ssh-ed25519 !!!"), None);
        assert_eq!(Key::parse("ssh-ed25519"), None);
        assert!(key.fingerprint().starts_with("SHA256:"));
        assert!(!key.fingerprint().ends_with('='));
    }

    /// The fingerprint of OpenSSH for a known key: `ssh-keygen -lf` of the
    /// public key below prints this digest.
    #[test]
    fn fingerprints_are_those_of_openssh() {
        let key = Key::parse(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIP//GLlYmlpQB3gHKW6Uo+3QSvXfnxX+OVpzRMxd5OwK",
        )
        .unwrap();
        assert_eq!(
            key.fingerprint(),
            "SHA256:6lYzpLmy2q+Dq1gQGs+BTuiCMW5MKXA5u32CLV/qFQw"
        );
    }

    #[test]
    fn patterns() {
        let rows: [(&str, &str, bool); 14] = [
            ("web", "web", true),
            ("WEB", "web", true),
            ("web", "web2", false),
            ("web*", "web2", true),
            ("w?b", "web", true),
            ("w?b", "wb", false),
            ("*.example", "a.b.example", true),
            ("*", "anything", true),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "aXbY", false),
            ("[web]:2222", "[web]:2222", true),
            ("web", "[web]:2222", false),
            ("db,web", "web", true),
            ("*,!web", "web", false),
        ];
        for (list, host, want) in rows {
            assert_eq!(matches_list(list, host), want, "{list} for {host}");
        }
        assert!(matches_list(&hashed("[web]:2222"), "[web]:2222"));
        assert!(!matches_list(&hashed("web"), "[web]:2222"));
        assert!(!matches_list("|1|garbage", "web"));
    }

    #[test]
    fn verdicts() {
        let key = ed25519(1);
        let other = ed25519(2);
        let text = format!(
            "# a comment\n\n\
             db {db}\n\
             web,web.example {other}\n\
             @cert-authority * {key}\n\
             {hashed} {key}\n\
             @revoked * {revoked}\n\
             web {rsa}\n\
             broken line\n",
            db = key.text(),
            other = other.text(),
            key = key.text(),
            hashed = hashed("[cache]:2222"),
            revoked = ed25519(9).text(),
            rsa = rsa().text(),
        );
        assert_eq!(check(&text, "db", &key), Verdict::Known);
        assert_eq!(check(&text, "[cache]:2222", &key), Verdict::Known);
        assert_eq!(
            check(&text, "web", &key),
            Verdict::Differs(4, other.clone())
        );
        assert_eq!(check(&text, "web", &rsa()), Verdict::Known);
        assert_eq!(check(&text, "web", &ed25519(9)), Verdict::Revoked(7));
        // An authority is not a key of the host.
        assert_eq!(check(&text, "mail", &key), Verdict::Unknown);
        assert_eq!(check(&text, "[db]:2222", &key), Verdict::Unknown);
        assert_eq!(kinds(&text, "web"), ["ssh-ed25519", "ssh-rsa"]);
        assert_eq!(kinds(&text, "mail"), Vec::<String>::new());
    }

    /// A key of another type than the lines of the host differs too: the
    /// file names the host.
    #[test]
    fn another_type_differs() {
        let text = format!("web {}\n", rsa().text());
        assert_eq!(check(&text, "web", &ed25519(1)), Verdict::Differs(1, rsa()));
    }

    #[test]
    fn add_writes_one_line_and_keeps_a_known_host() {
        let dir = std::env::temp_dir().join(format!("rcl-known-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("ssh/known_hosts");
        let key = ed25519(1);
        assert_eq!(add(&path, "web", &key).unwrap(), Verdict::Unknown);
        assert_eq!(add(&path, "web", &key).unwrap(), Verdict::Known);
        assert_eq!(
            add(&path, "web", &ed25519(2)).unwrap(),
            Verdict::Differs(1, key.clone())
        );
        // A file without a line feed at its end gets one first.
        fs::write(&path, format!("web {}", key.text())).unwrap();
        assert_eq!(add(&path, "[db]:2222", &key).unwrap(), Verdict::Unknown);
        let text = read(&path).unwrap();
        assert_eq!(text, format!("web {k}\n[db]:2222 {k}\n", k = key.text()));
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        assert_eq!(read(&dir.join("none")).unwrap(), "");
        fs::remove_dir_all(&dir).unwrap();
    }
}
