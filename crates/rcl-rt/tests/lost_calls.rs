//! `changed` of an operation whose connection is lost in one of its calls
//! (language.md, section 16.3): false before the first call that can change
//! the machine, and null once that call may have been sent.

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::*;
use rcl_rt::Code;
use rcl_rt::clock::SystemClock;
use rcl_rt::engine::{Invocation, Operation, Policy};
use rcl_rt::host::Failure;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::{Channel, Event, Input, Posix, Stop, Transport};
use rcl_rt::op::{DIRECTORY, FILE, LINK, NET_DOWNLOAD, RANDOM_STRING};
use rcl_rt::value::Value;

/// A transport whose connection is lost in the call `lost`, counted from 1,
/// after the call was sent.
struct Losing {
    under: Spawn,
    lost: usize,
    started: AtomicUsize,
}

impl Transport for Losing {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        let call = self.started.fetch_add(1, Ordering::SeqCst) + 1;
        let channel = self.under.start(command, input, stop)?;
        Ok(if call == self.lost {
            Box::new(Lost(channel))
        } else {
            channel
        })
    }
}

/// A channel whose connection is lost.
struct Lost(#[allow(dead_code)] Box<dyn Channel>);

impl Channel for Lost {
    fn next(&mut self, _: Option<Duration>) -> Option<Event> {
        Some(Event::Lost("the connection ended".to_owned()))
    }
}

/// A directory with a file `app.conf` that holds `a`, and a directory `d`.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rcl-lost-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("d")).unwrap();
    fs::write(dir.join("app.conf"), "a").unwrap();
    dir.canonicalize().unwrap()
}

/// The digest of the content `a`.
const DIGEST: &str = "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb";

#[test]
fn a_lost_connection_changed_nothing_before_the_first_changing_call() {
    let path = |name| ("path", Err(name));
    let text = |name, value| (name, Ok(Value::str(value)));
    let mode = |mode| ("mode", Ok(Value::int(mode)));
    // The operation, its arguments, where `Err` names a path in the
    // directory of the row, and `changed` for a loss in each of its calls.
    type Row = (
        &'static str,
        &'static dyn Operation,
        Vec<(&'static str, Result<Value, &'static str>)>,
        &'static [&'static str],
    );
    let rows: Vec<Row> = vec![
        (
            "file with a copy: two looks for the copy, one at the target, the write",
            &FILE,
            vec![
                path("app.conf"),
                text("content", "b"),
                ("backup", Err("app.conf.bak")),
            ],
            &["false", "false", "false", "null"],
        ),
        (
            "a new file: the look and the write",
            &FILE,
            vec![path("new.conf"), text("content", "b")],
            &["false", "null"],
        ),
        (
            "the mode of a file: the look and the change",
            &FILE,
            vec![path("app.conf"), mode(0o600)],
            &["false", "null"],
        ),
        (
            "no file: one call",
            &FILE,
            vec![path("app.conf"), text("state", "absent")],
            &["null"],
        ),
        (
            "a new directory: the look and the call that makes it",
            &DIRECTORY,
            vec![path("new")],
            &["false", "null"],
        ),
        (
            "the mode of a directory: the look and the change",
            &DIRECTORY,
            vec![path("d"), mode(0o700)],
            &["false", "null"],
        ),
        (
            "no directory: one call",
            &DIRECTORY,
            vec![path("d"), text("state", "absent")],
            &["null"],
        ),
        (
            "a link: one call",
            &LINK,
            vec![path("link"), text("to", "app.conf")],
            &["null"],
        ),
        (
            "random.string: one call",
            &RANDOM_STRING,
            vec![path("secret"), ("length", Ok(Value::int(8)))],
            &["null"],
        ),
        (
            "net.download with the same content: the digest, the look and the mode",
            &NET_DOWNLOAD,
            vec![
                text("url", "https://localhost/app.conf"),
                ("to", Err("app.conf")),
                text("sha256", DIGEST),
                mode(0o600),
            ],
            &["false", "false", "null"],
        ),
    ];
    for (row, (name, op, args, wants)) in rows.into_iter().enumerate() {
        // The last run loses no call: the row counts every call.
        for lost in 1..=wants.len() + 1 {
            let dir = scratch(&format!("{row}-{lost}"));
            let mut step = Invocation::new(op, at(1))
                .policy(Policy::AllowFail, lit(at(2), Value::TRUE))
                .slot(0);
            for (arg, value) in &args {
                let value = value
                    .clone()
                    .unwrap_or_else(|name| Value::str(dir.join(name).to_str().unwrap()));
                step = step.arg(arg, lit(at(3), value)).unwrap();
            }
            let p = program(seq(1, vec![step]).output(var(at(30), 0, 0)));
            let transport = Arc::new(Losing {
                under: Spawn::new(),
                lost,
                started: AtomicUsize::new(0),
            });
            let machine = Posix::new("web", Arc::clone(&transport) as Arc<dyn Transport>);
            let (result, _) = execute_with(&p, &SystemClock::new(), &machine);
            let result = result.output.expect("the result of the step");
            let calls = transport.started.load(Ordering::SeqCst);
            let _ = fs::remove_dir_all(&dir);
            let field = |name| text_of(&result, name);
            let Some(want) = wants.get(lost - 1) else {
                assert_eq!(field("status"), "\"success\"", "{name}: {}", field("error"));
                assert_eq!(field("changed"), "true", "{name}");
                assert_eq!(calls, wants.len(), "{name}: calls");
                continue;
            };
            let name = format!("{name}: call {lost} of {}", wants.len());
            assert_eq!(calls, lost, "{name}");
            assert_eq!(
                get(get(&result, "error"), "code").as_str(),
                Some(Code::CONNECTION_LOST.to_string().as_str()),
                "{name}"
            );
            assert_eq!(field("outcome"), "\"unknown\"", "{name}");
            assert_eq!(field("changed"), *want, "{name}");
        }
    }
}

/// A field of a result in the notation of values.md, section 16.
fn text_of(result: &Value, name: &str) -> String {
    text(get(result, name))
}
