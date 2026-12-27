//! A scenario in a library (library.md of the specification): the functions
//! that a host calls, with a program table built by hand.
//! `cargo xtask abi-test` does the same from C, with a linked library.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use rcl_rt::abi::tables::{self, RclArg, RclParam, RclPosition, RclProgram, RclStep, Thunk};
use rcl_rt::abi::*;
use rcl_rt::engine::{Cx, Frame};
use rcl_rt::value::Value;
use serde_json::{Value as Json, json};

const FILE: &str = "main.rcl";

/// `exec ["/bin/sh", "-c", script, "sh", n]` with `token` on its input.
unsafe extern "C" fn arg_cmd(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid frame and a valid value. `script` and
    // `n` are the first slots of the scenario, one frame outward.
    unsafe {
        let script = (*rcl_frame_get(frame, 1, 0)).clone();
        let n = (*rcl_frame_get(frame, 1, 1)).as_int().unwrap();
        *out = Value::list(vec![
            Value::str("/bin/sh"),
            Value::str("-c"),
            script,
            Value::str("sh"),
            Value::str(&n.to_string()),
        ]);
    }
    0
}

unsafe extern "C" fn arg_stdin(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: as above; `token` is the third slot.
    unsafe { *out = (*rcl_frame_get(frame, 1, 2)).clone() };
    0
}

unsafe extern "C" fn default_n(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid value.
    unsafe { *out = Value::int(41) };
    0
}

/// The output of the scenario: its parameter `n`.
unsafe extern "C" fn output(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid frame and a valid value.
    unsafe { *out = (*rcl_frame_get(frame, 0, 1)).clone() };
    0
}

fn leak<T>(items: Vec<T>) -> &'static [T] {
    Box::leak(items.into_boxed_slice())
}

fn param(name: &'static str, kind: usize, slot: usize, default: Option<Thunk>) -> RclParam {
    let type_ref = Box::leak(Box::new(RclType {
        kind,
        inner: null(),
        record: null(),
        members: null(),
    }));
    let ty = if kind == 3 { "int" } else { "string" };
    RclParam {
        name: name.as_ptr(),
        name_len: name.len(),
        option: name.as_ptr(),
        option_len: name.len(),
        type_ref,
        ty: ty.as_ptr(),
        ty_len: ty.len(),
        default_text: default.map_or(null(), |_| "41".as_ptr()),
        default_len: default.map_or(0, |_| 2),
        doc: null(),
        doc_len: 0,
        primary: 0,
        slot,
        default,
        reads: null(),
        read_count: 0,
        secret: usize::from(name == "token"),
        origin: 0,
        given: null(),
        given_count: 0,
    }
}

fn arg(name: &'static str, thunk: Thunk) -> RclArg {
    RclArg {
        name: name.as_ptr(),
        name_len: name.len(),
        pos: 0,
        thunk,
        level: 0,
        parts: null(),
        part_count: 0,
    }
}

/// `param script: string`, `param n: int = 41`, `secret token: string`, one
/// step `exec`, and the output `n`.
fn table() -> &'static RclProgram {
    table_with(0)
}

/// The table with the origin `origin` of the secret `token`.
fn table_with(origin: usize) -> &'static RclProgram {
    let positions = leak(vec![RclPosition {
        file: FILE.as_ptr(),
        file_len: FILE.len(),
        line: 5,
        column: 1,
    }]);
    let params = leak(vec![
        param("script", 7, 0, None),
        param("n", 3, 1, Some(default_n)),
        RclParam {
            origin,
            ..param("token", 7, 2, None)
        },
    ]);
    let args = leak(vec![arg("cmd", arg_cmd), arg("stdin", arg_stdin)]);
    let steps = leak(vec![RclStep {
        kind: tables::KIND_INVOCATION,
        op: &raw const rcl_op_exec,
        pos: 0,
        slot: 3,
        args: args.as_ptr(),
        arg_count: args.len(),
        props: null(),
        prop_count: 0,
        expr: None,
        module: null(),
        level: 0,
        sensitive: null(),
        sensitive_count: 0,
        // The step gets a secret.
        private: 1,
    }]);
    Box::leak(Box::new(RclProgram {
        positions: positions.as_ptr(),
        position_count: positions.len(),
        params: params.as_ptr(),
        param_count: params.len(),
        slots: 4,
        steps: steps.as_ptr(),
        step_count: steps.len(),
        output: Some(output),
        handlers: null(),
        handler_count: 0,
        sessions: null(),
        session_count: 0,
        entry: FILE.as_ptr(),
        entry_len: FILE.len(),
        sources: null(),
        source_count: 0,
        sel: null(),
        tags: null(),
        tag_count: 0,
        select: null(),
        select_count: 0,
        selection: null(),
        tool: null(),
        tool_len: 0,
    }))
}

fn text(s: &str) -> RclText {
    RclText {
        bytes: s.as_ptr(),
        length: s.len(),
    }
}

fn read(text: RclText) -> String {
    if text.length == 0 {
        return String::new();
    }
    // SAFETY: the library gives a valid text.
    let bytes = unsafe { std::slice::from_raw_parts(text.bytes, text.length) };
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// What the function `event` of the host works with.
#[derive(Default)]
struct Host {
    events: Mutex<Vec<Json>>,
    /// The run that the event `started` cancels.
    cancels: AtomicPtr<RclRun>,
}

unsafe extern "C" fn event(context: *mut c_void, text: RclText) {
    // SAFETY: the context is the host of the test, which outlives the run.
    let host = unsafe { &*context.cast::<Host>() };
    let event: Json = serde_json::from_str(&read(text)).unwrap();
    let started = event["event"] == "started";
    host.events.lock().unwrap().push(event);
    let run = host.cancels.load(Ordering::SeqCst);
    if started && !run.is_null() {
        // SAFETY: the run is being performed.
        rcl_library_cancel(unsafe { &*run });
    }
}

/// A run that `create` made.
struct Created(*mut RclRun);

impl Created {
    fn new(host: &Host, arguments: &str, secrets: &[(&str, &str)], options: &[&str]) -> Created {
        let secrets: Vec<RclSecret> = secrets
            .iter()
            .map(|(name, value)| RclSecret {
                name: text(name),
                value: text(value),
            })
            .collect();
        let options: Vec<RclText> = options.iter().map(|o| text(o)).collect();
        let request = RclRequest {
            arguments: text(arguments),
            secrets: secrets.as_ptr(),
            secret_count: secrets.len(),
            options: options.as_ptr(),
            option_count: options.len(),
            event: Some(event),
            context: (&raw const *host).cast_mut().cast(),
        };
        // SAFETY: the table and the request are valid.
        Created(unsafe { rcl_library_create(table(), None, &request) })
    }

    fn run(&self) -> &RclRun {
        // SAFETY: the run lives until `drop`.
        unsafe { &*self.0 }
    }

    fn perform(&self) -> (i32, Json) {
        let status = rcl_library_perform(self.run());
        (status, serde_json::from_str(&self.result()).unwrap())
    }

    fn result(&self) -> String {
        let mut out = text("");
        // SAFETY: `out` is valid for a write.
        unsafe { rcl_library_result(self.run(), &mut out) };
        read(out)
    }
}

impl Drop for Created {
    fn drop(&mut self) {
        // SAFETY: nothing uses the run afterwards.
        unsafe { rcl_library_destroy(self.0) }
    }
}

const TOKEN: [(&str, &str); 1] = [("token", "s3cr3t-value")];

/// Performs a run of `script`.
fn perform(script: &str, options: &[&str]) -> (i32, Json, Vec<Json>) {
    let host = Host::default();
    let arguments = json!({ "script": script }).to_string();
    let (status, result) = Created::new(&host, &arguments, &TOKEN, options).perform();
    (status, result, host.events.into_inner().unwrap())
}

/// The messages of a request that is refused.
fn refused(arguments: &str, secrets: &[(&str, &str)], options: &[&str]) -> Vec<String> {
    let host = Host::default();
    let (status, result) = Created::new(&host, arguments, secrets, options).perform();
    assert_eq!(status, 2, "{result}");
    assert_eq!(result["status"], 2);
    assert!(result.get("end").is_none(), "{result}");
    assert_eq!(host.events.lock().unwrap().len(), 0);
    serde_json::from_value(result["messages"].clone()).unwrap()
}

fn kinds(events: &[Json]) -> Vec<&str> {
    events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect()
}

#[test]
fn a_run_gives_its_events_and_its_result() {
    let (status, result, events) = perform("read token; test \"$token\" = s3cr3t-value", &[]);
    assert_eq!(status, 0, "{result}");
    assert_eq!(result["output"], 41);
    assert_eq!(result["status"], 0);
    assert_eq!(result["end"], *events.last().unwrap());
    let kinds = kinds(&events);
    assert_eq!(kinds, ["started", "finished", "end"]);
}

#[test]
fn a_process_gets_the_signals_that_the_thread_of_the_run_blocks() {
    let (status, result, _) = perform("kill -TERM $$; exit 3", &[]);
    assert_eq!(status, 1);
    let message = result["end"]["error"]["message"].as_str().unwrap();
    assert!(message.contains("signal"), "{result}");
}

#[test]
fn a_failed_step_is_in_the_result_and_no_output() {
    let (status, result, _) = perform("exit 7", &[]);
    assert_eq!(status, 1);
    assert!(result.get("output").is_none(), "{result}");
    assert_eq!(result["end"]["status"], "failed");
    assert_eq!(result["end"]["error"]["code"], "RCL5101");
}

#[test]
fn no_event_holds_a_secret() {
    let (_, result, events) = perform("cat; exit 1", &["--verbose"]);
    let all = format!("{result}{events:?}");
    assert!(!all.contains("s3cr3t-value"), "{all}");
}

#[test]
fn a_dry_run_changes_nothing_and_has_no_output() {
    let (status, result, events) = perform("exit 7", &["--dry-run"]);
    assert_eq!(status, 0, "{result}");
    assert!(result.get("output").is_none(), "{result}");
    assert_eq!(events[1]["state"], "planned", "{events:?}");
    let (status, ..) = perform("exit 7", &["--dry-run", "--exit-code"]);
    assert_eq!(status, 5, "a process can change anything");
}

#[test]
fn a_wrong_request_is_refused_before_the_first_event() {
    let good = r#"{"script": "true"}"#;
    assert_eq!(
        refused("", &TOKEN, &[]),
        ["the parameter script is required"]
    );
    assert_eq!(
        refused(good, &[], &[]),
        ["the secret token is required"],
        "a missing secret"
    );
    assert_eq!(
        refused(good, &[TOKEN[0], ("other", "x"), TOKEN[0]], &[]),
        [
            "the scenario has no secret \"other\"",
            "the secret token is given twice"
        ]
    );
    assert_eq!(
        refused(r#"{"script": "true", "m": 1}"#, &TOKEN, &[]),
        ["the arguments: /m: the scenario has no parameter \"m\""]
    );
    let wrong = refused(r#"{"script": "true", "n": "x"}"#, &TOKEN, &[]);
    assert!(
        wrong[0].starts_with("the arguments: RCL6103 /n"),
        "{wrong:?}"
    );
    // A secret stands in no argument, and a message does not repeat it.
    let wrong = refused(r#"{"script": "true", "token": "abc123"}"#, &TOKEN, &[]);
    assert_eq!(
        wrong,
        ["the arguments: /token: token is a secret: give it in the secrets of the request"]
    );
    assert!(!refused("{", &TOKEN, &[]).is_empty());
}

#[test]
fn a_secret_with_a_question_is_one_that_the_host_gives() {
    let request = RclRequest {
        arguments: text(r#"{"script": "true"}"#),
        secrets: null(),
        secret_count: 0,
        options: null(),
        option_count: 0,
        event: None,
        context: null_mut(),
    };
    // 6 is `prompt` in the table of the origins (docs/abi.md).
    // SAFETY: the table and the request are valid.
    let run = Created(unsafe { rcl_library_create(table_with(6), None, &request) });
    let (status, result) = run.perform();
    assert_eq!(status, 2);
    assert_eq!(result["messages"], json!(["the secret token is required"]));
}

#[test]
fn only_the_options_of_a_library_are_known() {
    let good = r#"{"script": "true"}"#;
    assert_eq!(
        refused(
            good,
            &TOKEN,
            &[
                "--help",
                "--events=json",
                "--secret-env=token=PATH",
                "--script=false",
                "--runcil:check",
                "-v",
                "word",
                "--tags",
                "--dry-run=yes",
                "--inventory=-",
            ]
        ),
        [
            "the option --help is none of a library",
            "the option --events is none of a library",
            "the option --secret-env is none of a library",
            "the option --script is none of a library",
            "the option --runcil:check is none of a library",
            "option 6 does not start with --",
            "option 7 does not start with --",
            "the option --tags needs its value in the same text, after =",
            "the option --dry-run takes no value",
            "the option --inventory needs a file: a library has no input",
        ]
    );
}

#[test]
fn a_text_that_is_not_utf_8_is_refused() {
    let bytes = [0xff_u8, 0];
    let bad = RclText {
        bytes: bytes.as_ptr(),
        length: 2,
    };
    let request = RclRequest {
        arguments: bad,
        secrets: null(),
        secret_count: 0,
        options: &raw const bad,
        option_count: 1,
        event: None,
        context: null_mut(),
    };
    // SAFETY: the table and the request are valid.
    let run = Created(unsafe { rcl_library_create(table(), None, &request) });
    let (status, result) = run.perform();
    assert_eq!(status, 2);
    assert_eq!(
        result["messages"],
        json!([
            "the arguments are not valid UTF-8",
            "option 1 is not valid UTF-8"
        ])
    );
}

#[test]
fn a_run_is_performed_once() {
    let host = Host::default();
    let run = Created::new(&host, r#"{"script": "exit 7"}"#, &TOKEN, &[]);
    assert_eq!(run.result(), "", "no result before the run");
    let first = run.perform();
    let events = host.events.lock().unwrap().len();
    assert_eq!(run.perform(), first);
    assert_eq!(host.events.lock().unwrap().len(), events);
}

#[test]
fn an_event_can_cancel_its_run() {
    let host = Host::default();
    let run = Created::new(&host, r#"{"script": "sleep 30"}"#, &TOKEN, &[]);
    host.cancels.store(run.0, Ordering::SeqCst);
    let start = Instant::now();
    let (status, result) = run.perform();
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(status, 1);
    assert_eq!(result["end"]["error"]["code"], "RCL5004", "{result}");
}

#[test]
fn another_thread_can_cancel_a_run() {
    let host = Host::default();
    let run = Created::new(&host, r#"{"script": "sleep 30"}"#, &TOKEN, &[]);
    let start = Instant::now();
    let shared = run.run();
    let status = std::thread::scope(|scope| {
        let performed = scope.spawn(|| rcl_library_perform(shared));
        while !kinds(&host.events.lock().unwrap()).contains(&"started") {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(run.result(), "", "no result before the end");
        rcl_library_cancel(shared);
        performed.join().unwrap()
    });
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(status, 1);
}

#[test]
fn a_run_that_is_canceled_before_it_starts_makes_no_step() {
    let host = Host::default();
    let run = Created::new(&host, r#"{"script": "true"}"#, &TOKEN, &[]);
    rcl_library_cancel(run.run());
    assert_eq!(run.perform().0, 1);
    assert!(!kinds(&host.events.lock().unwrap()).contains(&"started"));
}

#[test]
fn runs_at_the_same_time_do_not_mix() {
    std::thread::scope(|scope| {
        for n in 0..8 {
            scope.spawn(move || {
                let host = Host::default();
                let arguments = json!({"script": "test \"$1\" = \"$(cat)\"", "n": n}).to_string();
                let token = [("token", &*n.to_string())];
                let (status, result) = Created::new(&host, &arguments, &token, &[]).perform();
                assert_eq!((status, &result["output"]), (0, &json!(n)), "{result}");
            });
        }
    });
}

#[test]
fn the_description_has_the_options_of_a_library() {
    let kept = AtomicPtr::new(null_mut());
    let mut out = text("");
    // SAFETY: the table is valid, and `out` is valid for a write.
    unsafe { rcl_library_describe(table(), None, &kept, &mut out) };
    let description: Json = serde_json::from_str(&read(out)).unwrap();
    let options: Vec<&str> = description["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o.as_str().unwrap())
        .collect();
    assert!(options.contains(&"--dry-run"), "{options:?}");
    assert!(!options.contains(&"--help") && !options.contains(&"--events"));
    let names: Vec<&Json> = description["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["name"])
        .collect();
    assert_eq!(names, ["script", "n"]);
    assert_eq!(description["secrets"][0]["name"], "token");
    let mut again = text("");
    // SAFETY: as above.
    unsafe { rcl_library_describe(table(), None, &kept, &mut again) };
    assert_eq!(again.bytes, out.bytes, "the text is made once");
}

/// A library filters commands without changing the environment of the host.
#[test]
fn vault_login_stays_with_the_library_host() {
    const NAME: &str = "vault_login_stays_with_the_library_host";
    if std::env::var_os("RCL_VAULT_TEST_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture"])
            .env("RCL_VAULT_TEST_CHILD", "1")
            .env("VAULT_TOKEN", "test-token")
            .env("VAULT_SECRET_ID", "test-id")
            .env("VAULT_NAMESPACE", "test-space")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let (status, result, _) = perform(
        r#"test -z "${VAULT_TOKEN+x}${VAULT_SECRET_ID+x}" && test "$VAULT_NAMESPACE" = test-space"#,
        &[],
    );
    assert_eq!(status, 0, "{result}");
    assert_eq!(std::env::var("VAULT_TOKEN").as_deref(), Ok("test-token"));
    assert_eq!(std::env::var("VAULT_SECRET_ID").as_deref(), Ok("test-id"));
}

/// The headers for the collector often hold a token. The run reads them, and
/// no process of it gets them, while the environment of the host stays.
#[test]
fn no_process_gets_the_headers_for_the_collector() {
    const NAME: &str = "no_process_gets_the_headers_for_the_collector";
    if std::env::var_os("RCL_TEST_CHILD").is_none() {
        // A test cannot change the environment of a process with threads.
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture"])
            .env("RCL_TEST_CHILD", "1")
            .env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:9")
            .env("OTEL_EXPORTER_OTLP_TIMEOUT", "100")
            .env("OTEL_EXPORTER_OTLP_HEADERS", "authorization=s3cr3t")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let shows = "test \"$OTEL_EXPORTER_OTLP_HEADERS\" = authorization=s3cr3t";
    let (status, result, _) = perform(&format!("! {shows}"), &["--otlp"]);
    assert_eq!(status, 0, "{result}");
    // Without the option the variable is one as every other.
    let (status, result, _) = perform(shows, &[]);
    assert_eq!(status, 0, "{result}");
    assert!(std::env::var_os("OTEL_EXPORTER_OTLP_HEADERS").is_some());
}
