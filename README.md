<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/runcil-reverse.png">
    <img alt="Runcil" width="216" src=".github/assets/runcil.png">
  </picture>
</p>

<h1 align="center">Runcil runtime</h1>
<p align="center">The Rust engine that runs each step of a compiled Runcil scenario.</p>

<p align="center">
  <img alt="Runi checks two stacked servers, each with three gold lights." width="256" src=".github/assets/runi-verify.png">
</p>

<p align="center">
  <a href="docs/pack.md"><strong>Packs</strong></a>&nbsp;·
  <a href="docs/abi.md#rules"><strong>Calling&nbsp;convention</strong></a>&nbsp;·
  <a href="#abi-1"><strong>ABI</strong></a>
</p>

Which steps reported a change? Run a compiled scenario with `--events json`
and look for `result.changed` in each step’s `finished` event. A file step
can report a change just because its permissions changed. A scenario can
also override that result with `policy.changedWhen`.

## How the compiler uses the runtime

When [`runcil`](https://github.com/rnclang/runcil) builds a
[Runcil scenario](https://github.com/rnclang/rnclang), it links the runtime
into the program. The runtime binds the arguments, executes the steps,
reports progress, and writes the scenario’s output.

A [runtime pack](docs/pack.md) contains LLVM bitcode and native objects for
one target. The [binary interface (ABI)](#abi-1) lists the symbols that
generated code can call. Some [standard functions](crates/rcl-value/src/func)
are internal to Rust until they have an ABI entry. The interface is under
development.

The runtime and the checker share [`rcl-value`](crates/rcl-value).
It supplies values, operators, conversions, standard functions and template
text without a dependency on the execution engine. Pin it to the same
revision as the packs when building a compiler.

## Inspect a run

Run a compiled scenario with `--version` to print its program name and
runtime version. Like `--help`, this skips argument binding and all steps.
With `--events json` the program writes the event stream of the
specification (`spec/events.md`) on standard error in place of the
progress, one JSON object a line. Without a terminal, the progress shows
one line each minute for a step that still runs.

Every run writes a record: a file of JSON lines that says who ran the
program with which arguments, what it changed and how it ended. It goes
into `~/.local/state/runcil/history`, or a directory of root; `--history`
or `RUNCIL_HISTORY` names another one, and `--no-history` or
`RUNCIL_HISTORY=off` turns it off. Set the variable to `off` in a test that
starts programs. The specification has the rules (`spec/tool.md`, "The
record of a run").

With `--otlp` the program also sends the run to a collector of
OpenTelemetry, as spans and log records over HTTP. The variables
`OTEL_EXPORTER_OTLP_...` name the collector (`spec/otlp.md`).

## Templates and arguments

The [template text module](crates/rcl-value/src/text.rs) evaluates guarded
sections and inserts their fragments. The caller supplies literal spans
after margin removal and folding. A section evaluates its separator after
its texts, even when empty. The frame ABI calls the generated body. Iteration and fragment
insertion still use internal Rust services.

Repeat an option to supply a list or a map of scalars. For example,
`--label env=prod --label tier=web` sets two keys in a `map[string]`.
The first `=` separates the key and value. Repeating a key is an error.
Options replace the entire value from `--args-file`. Use the file for
nested collections, records, bytes and `any`.

A parameter of the type `Inventory` takes its hosts from `--inventory`, a
file in YAML or JSON, or `-` for YAML on standard input. `--limit` selects
hosts by the names of hosts and groups, as in `--limit web,!web03`. The
specification has the rules (`spec/inventory.md`).

## Regenerate the contract

```sh
cargo xtask abi-doc
cargo xtask abi-doc --check
```

Both commands build a fresh pack for this machine with the
[pinned toolchain](rust-toolchain.toml). The first updates the marked section
of this file. The second checks it without writing the README. Edit the
groups and descriptions in [docs/abi.md](docs/abi.md). CI checks the same
contract against each target's `abi.json`.

<!-- BEGIN GENERATED ABI -->

## ABI 1

139 functions, 26 operation symbols, 3 session type symbols and 25 tables. All functions use C linkage. `ptr` denotes a pointer. A value occupies 16 bytes. Initialize output slots to Missing (all zeroes) and release them with `rcl_v_drop`. See the [calling convention](docs/abi.md#rules) for ownership and error handling.

### Program entry

| Function | Meaning |
|---|---|
| `void rcl_abi_1()` | Require ABI version 1 at link time. |
| `i32 rcl_run(i32 argc, ptr argv, ptr program)` | Bind arguments and run the entry scenario. Write progress to stderr and JSON output to stdout. Return 0 for success, 1 for failure or 2 for invalid arguments. |
| `i32 rcl_run_inventory(i32 argc, ptr argv, ptr program)` | As `rcl_run`, for an entry scenario with a parameter of the type `Inventory`: `--inventory` and `--limit` give it the hosts of a file. Only a program that calls this function holds the reader of the file. |
| `i32 rcl_run_case(i32 argc, ptr argv, ptr programs, i64 count)` | Read the case number and typed arguments from stdin and run that program of the `count` programs. Write progress to stderr and the output in the typed notation to stdout. Return 0 for success, 1 for failure or 2 for an invalid request, case or argument. |
| `i32 rcl_run_tests(ptr positions, i64 position_count, ptr tests, i64 test_count)` | Run every compiled check in a fresh context and frame. Report failed tests and evaluation errors on stderr. Return 0 if all pass or the table is empty, 1 otherwise. |

### Scenario in a library

| Function | Meaning |
|---|---|
| `void rcl_library_describe(ptr program, ptr hosts, ptr kept, ptr out)` | Write the text of `describe` to `out`. `kept` points to a word of the module that starts as null: it holds the text after the first call. |
| `ptr rcl_library_create(ptr program, ptr hosts, ptr request)` | Copy the `runcil_request` and return a run that has not started. |
| `i32 rcl_library_perform(ptr run)` | Run the scenario on a thread that blocks every signal, and return its exit status. A second call returns the status of the first. |
| `void rcl_library_cancel(ptr run)` | Cancel the run. A second call ends its cleanup. |
| `void rcl_library_result(ptr run, ptr out)` | Write the text of `result` to `out`, or an empty one before the end of the run. |
| `void rcl_library_destroy(ptr run)` | Release the run. `run` can be null. |
| `void rcl_library_hosts(ptr params)` | A value for `hosts`. A module only names it and does not call it. |

### Values and ownership

| Function | Meaning |
|---|---|
| `void rcl_v_null(ptr out)` | Write null. |
| `void rcl_v_unknown(ptr out)` | Write the unknown value of a dry run. A module writes it for an entry of `outputs` whose function returned 2, so that the other entries keep their values. |
| `void rcl_v_bool(i32 b, ptr out)` | Write `false` for zero and `true` for every other value. |
| `void rcl_v_int(i64 n, ptr out)` | Write a signed integer. |
| `void rcl_v_duration(i64 nanos, ptr out)` | Write a signed interval in nanoseconds. |
| `void rcl_v_datetime(i64 seconds, i32 nanos, ptr out)` | Write an instant from Unix seconds in years 0001 through 9999 UTC and 0 through 999,999,999 nanoseconds within that second. An invalid pair leaves the output unchanged. |
| `void rcl_v_float(i64 bits, ptr out)` | Write a finite IEEE 754 binary64 value from its bits. A non-finite bit pattern leaves the output unchanged. |
| `void rcl_v_str(ptr bytes, i64 len, ptr out)` | Borrow a UTF-8 constant for the lifetime of the program. |
| `void rcl_v_bytes(ptr bytes, i64 len, ptr out)` | Borrow a binary constant. The pointer may be null for length zero. |
| `void rcl_v_copy(ptr src, ptr out)` | Copy a value into `out`. |
| `void rcl_v_drop(ptr v)` | Release a value and leave Missing in its slot. |

### Lists and maps

| Function | Meaning |
|---|---|
| `void rcl_list_new(ptr items, i64 count, ptr out)` | Copy `count` consecutive values into a list. |
| `void rcl_list_concat(ptr lists, i64 count, ptr out)` | Join lists in order, including arguments spread into a command line. Each input must be a list. |
| `i32 rcl_map_new(ptr ctx, ptr positions, ptr entries, i64 count, ptr out)` | Copy alternating string keys and values into a map. Each key has a 32-bit position index. Report `RCL4007` at the later occurrence of a duplicate key. |
| `i32 rcl_any_field(ptr ctx, i32 pos, ptr value, ptr key, ptr out)` | Read a dynamic map by string key. A missing or null container or absent key gives Missing. A different container reports `RCL4009` at the dot or opening bracket. |
| `i32 rcl_any_index(ptr ctx, i32 pos, ptr value, ptr index, ptr out)` | Read a dynamic list by integer index. A missing or null container or an index outside the list gives Missing. A different container reports `RCL4009` at the opening bracket. |
| `i32 rcl_list_index(ptr ctx, i32 pos, ptr list, ptr index, ptr out)` | Read a zero-based integer index. Report `RCL4004` at the opening bracket if the index is negative or beyond the last element. |
| `void rcl_map_index(ptr map, ptr key, ptr out)` | Copy the value at a string key, or write Missing if the key is absent. |
| `void rcl_in_list(ptr value, ptr list, ptr out)` | Test whether any element equals the value. |
| `void rcl_in_map(ptr key, ptr map, ptr out)` | Test whether the string key exists, including a key with a null value. |
| `i32 rcl_collect(ptr ctx, i32 pos, ptr parent, ptr source, ptr when, ptr key, ptr item, ptr out)` | Filter and transform a collection in a child frame. A key callback selects a map and a null source selects one iteration. |

### Selection

| Function | Meaning |
|---|---|
| `i32 rcl_match(ptr ctx, i32 pos, ptr frame, ptr subject, ptr name, i64 name_len, ptr patterns, ptr arms, i64 count, ptr fallback, ptr out)` | Evaluate the callback for the first matching constant or the fallback. Without either, report `RCL4010` at the subject. |

### Frames and records

| Function | Meaning |
|---|---|
| `ptr rcl_frame_get(ptr frame, i64 depth, i64 slot)` | Borrow a slot for reading. Depth 0 selects this frame, depth 1 its parent. |
| `void rcl_frame_arg(ptr frame, i64 depth, i64 slot, ptr out)` | Copy the argument the caller supplied for a parameter. An omitted argument stays Missing even after binding a default. Explicit null stays null. |
| `void rcl_run_record(ptr ctx, ptr out)` | Copy the predeclared record `run` of the run: `started`, a `datetime`, `id`, a `string`, and `dryRun`, a `bool`, in this order. It is the same everywhere in one run, and a module sees the record of the run that invokes it. |
| `i32 rcl_v_known(ptr ctx, ptr value, i32 whole)` | Return 2 if a dry run reads an unknown value, and 0 otherwise. The generated function returns the 2 at once. With `whole` 1 it reads all of the value, so an unknown field, element or entry counts. With `whole` 0 it reads the value alone, as before the selection of one field or element. A run that is not dry has no unknown values and does not look. |
| `void rcl_rec_new(ptr ty, ptr fields, ptr out)` | Borrow a constant `rcl_record` type and copy its field values in declaration order. Missing marks an absent field. The pointer to the values can be null for an empty record. |
| `void rcl_rec_get(ptr rec, i64 index, ptr out)` | Read a record field by index. An absent field gives Missing. |

### Conditions and comparisons

| Function | Meaning |
|---|---|
| `i32 rcl_v_truth(ptr v)` | Return 1 for `true` and 0 otherwise so generated code can branch. |
| `void rcl_eq(ptr a, ptr b, ptr out)` | Compare two values for equality. |
| `void rcl_ne(ptr a, ptr b, ptr out)` | Compare two values for inequality. |
| `void rcl_lt(ptr a, ptr b, ptr out)` | Return whether `a < b`. Both values must have the same ordered type. |
| `void rcl_le(ptr a, ptr b, ptr out)` | Return whether `a <= b` for two values of the same ordered type. |
| `void rcl_gt(ptr a, ptr b, ptr out)` | Return whether `a > b` for two values of the same ordered type. |
| `void rcl_ge(ptr a, ptr b, ptr out)` | Return whether `a >= b` for two values of the same ordered type. |
| `void rcl_is_missing(ptr value, ptr out)` | Test for Missing. An explicit null is present. |
| `void rcl_is_null(ptr value, ptr out)` | Test for null. A missing value gives false. |
| `void rcl_is_type(ptr value, ptr ty, ptr out)` | Check the complete value against an `rcl_type`. Missing gives false. The test requires all nonoptional fields, rejects extra keys and leaves the input unchanged. |
| `void rcl_narrow(ptr value, ptr ty, ptr out)` | Use the checked layout for a read or assignment. Match record fields by name. At each `any`, expose records as maps of present fields. Missing and mismatches give Missing. Preserve scalar kinds and apply no defaults. |
| `void rcl_not(ptr a, ptr out)` | Negate a Boolean value. |

### Arithmetic and text

| Function | Meaning |
|---|---|
| `i32 rcl_int_add(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Add integers. Report `RCL4001` at `pos` on overflow. |
| `i32 rcl_int_sub(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Subtract integers. Report `RCL4001` at `pos` on overflow. |
| `i32 rcl_int_neg(ptr ctx, i32 pos, ptr a, ptr out)` | Negate an integer. The smallest integer reports `RCL4001`. |
| `i32 rcl_int_div(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Divide integers toward zero. Report `RCL4002` for a zero divisor or `RCL4001` on overflow. |
| `i32 rcl_int_rem(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Take the remainder with the sign of the dividend. Report `RCL4002` for a zero divisor. |
| `i32 rcl_int_mul(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Multiply integers. Report `RCL4001` at `pos` on overflow. |
| `i32 rcl_float_add(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Add finite binary64 numbers and check the result. |
| `i32 rcl_float_sub(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Subtract finite binary64 numbers and check the result. |
| `i32 rcl_float_mul(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Multiply finite binary64 numbers and check the result. |
| `i32 rcl_float_div(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Divide finite binary64 numbers and check the divisor and result. |
| `i32 rcl_duration_add(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Add two signed nanosecond intervals and check for overflow. |
| `i32 rcl_duration_sub(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Subtract signed nanosecond intervals and check for overflow. |
| `i32 rcl_duration_mul(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Scale a duration by an integer factor and check for overflow. |
| `i32 rcl_duration_div(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Divide a duration by an integer, rounding toward zero. |
| `i32 rcl_duration_ratio(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Divide two durations and return an integer rounded toward zero. |
| `i32 rcl_datetime_add(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Move an instant forward by a signed duration. |
| `i32 rcl_datetime_sub(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Move an instant back by a signed duration. |
| `i32 rcl_datetime_diff(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | Return the signed duration between two instants and check for overflow. |
| `i32 rcl_duration_neg(ptr ctx, i32 pos, ptr a, ptr out)` | Negate a duration. Report `RCL4001` for the minimum duration. |
| `void rcl_float_neg(ptr a, ptr out)` | Negate a finite binary64 number. |
| `void rcl_str_concat(ptr a, ptr b, ptr out)` | Concatenate two strings. |
| `i32 rcl_str_build(ptr ctx, i32 pos, ptr parts, i64 count, ptr out)` | Build a string from literal parts and the text forms of inserted values. |
| `i32 rcl_one_line(ptr ctx, i32 pos, ptr text, ptr out)` | Copy a string that a template inserts beside other text of a line. Report `RCL4014` at the dollar sign if it has a line feed or a carriage return. |

### Standard functions and text

| Function | Meaning |
|---|---|
| `i32 rcl_fn_trim(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Remove whitespace at both ends of a string. |
| `i32 rcl_fn_lower(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Convert text to lowercase. |
| `i32 rcl_fn_upper(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Convert text to uppercase. |
| `i32 rcl_fn_split(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Split a string at a nonempty separator. |
| `i32 rcl_fn_join(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Join a list of strings with the separator. |
| `i32 rcl_fn_lines(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Split a string into lines and keep their order. |
| `i32 rcl_fn_replace(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Replace each occurrence of a nonempty string. |
| `i32 rcl_fn_startsWith(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the text starts with a prefix. |
| `i32 rcl_fn_endsWith(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the text ends with a suffix. |
| `i32 rcl_fn_contains(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the text contains a substring. |

### Regular expressions

| Function | Meaning |
|---|---|
| `i32 rcl_fn_regex_matches(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether a regular expression matches the text. |
| `i32 rcl_fn_regex_find(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Find the first match or return a missing value. |
| `i32 rcl_fn_regex_findAll(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return the nonoverlapping matches in order. |
| `i32 rcl_fn_regex_replace(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Replace matches using the supplied capture references. |
| `i32 rcl_fn_regex_split(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Split text at matches of the pattern. |
| `i32 rcl_fn_regex_escape(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Quote text for literal use in a regular expression. |

### Collections

| Function | Meaning |
|---|---|
| `i32 rcl_fn_len(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Count string code points, binary octets, list elements or map entries. |
| `i32 rcl_fn_at(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Read a list index or map key and return missing if absent. |
| `i32 rcl_fn_first(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return the first list element or missing. |
| `i32 rcl_fn_last(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return the last list element or missing. |
| `i32 rcl_fn_flatten(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Flatten one level of nested lists. |
| `i32 rcl_fn_concat(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Append the elements of two or more lists in argument order. |
| `i32 rcl_fn_unique(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Keep the first occurrence of each element. |
| `i32 rcl_fn_reverse(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return the list in reverse order. |
| `i32 rcl_fn_take(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Keep the first count elements. A negative count is invalid. |
| `i32 rcl_fn_drop(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Skip the first count elements. A negative count is invalid. |
| `i32 rcl_fn_chunk(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Split a list into groups of a positive size. |
| `i32 rcl_fn_keys(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return map keys in key order. |
| `i32 rcl_fn_values(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return map values in key order. |
| `i32 rcl_fn_merge(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Merge maps in argument order. A later value replaces an earlier one. |
| `i32 rcl_fn_pick(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Keep entries whose keys are in the list. |
| `i32 rcl_fn_omit(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Remove entries whose keys are in the list. |

### Ordering and numbers

| Function | Meaning |
|---|---|
| `i32 rcl_fn_sort(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Sort a list in ascending order. |
| `i32 rcl_fn_sortBy(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Sort records stably by the named field. Pass the element type in `types`. |
| `i32 rcl_fn_min(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return the least value of a list or of the arguments. |
| `i32 rcl_fn_max(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return the greatest value of a list or of the arguments. |
| `i32 rcl_fn_floor(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Round down to an integer and check its range. |
| `i32 rcl_fn_ceil(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Round up to an integer and check its range. |
| `i32 rcl_fn_round(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Round to the nearest integer and check its range. |

### Conversion and documents

| Function | Meaning |
|---|---|
| `i32 rcl_fn_parse(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Parse one string as the scalar type in `types`. Report `RCL4006` at `pos` without exposing invalid text. |
| `i32 rcl_fn_convert(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Convert a value to the target type in `types`. |
| `i32 rcl_fn_bind(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Bind data to the target type in `types` and retain the failing data path. |
| `i32 rcl_fn_json(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Encode a value with an indentation width from 0 to 16. |
| `i32 rcl_fn_yaml(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Encode a value as YAML. |
| `i32 rcl_fn_json_decode(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Read JSON at a JSON Pointer using the target type in `types`. |
| `i32 rcl_fn_yaml_decode(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Read YAML at a JSON Pointer using the target type in `types`. |

### Quoting and escaping

| Function | Meaning |
|---|---|
| `i32 rcl_fn_quote_rcl(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Quote a string for Runcil source. |
| `i32 rcl_fn_quote_sh(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Quote a string as one shell word. Reject a NUL character. |
| `i32 rcl_fn_escape_html(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Escape a string for HTML. |
| `i32 rcl_fn_escape_xml(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Escape a string for XML. |
| `i32 rcl_fn_escape_url(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Escape a URL component. |

### Version comparison

| Function | Meaning |
|---|---|
| `i32 rcl_fn_version_lt(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the first version is less than the second. |
| `i32 rcl_fn_version_le(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the first version is less than or equal to the second. |
| `i32 rcl_fn_version_eq(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the first version is equal to the second. |
| `i32 rcl_fn_version_ge(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the first version is greater than or equal to the second. |
| `i32 rcl_fn_version_gt(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Test whether the first version is greater than the second. |

### Encoding and digests

| Function | Meaning |
|---|---|
| `i32 rcl_fn_base64_encode(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Encode bytes as base64. |
| `i32 rcl_fn_base64_decode(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Decode base64 text into bytes. |
| `i32 rcl_fn_hex_encode(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Encode bytes as hexadecimal text. |
| `i32 rcl_fn_hex_decode(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Decode hexadecimal text into bytes. |
| `i32 rcl_fn_sha256(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Return the SHA-256 digest of a string or bytes as hexadecimal text. |

### Sensitivity

| Function | Meaning |
|---|---|
| `i32 rcl_fn_expose(ptr ctx, i32 pos, ptr types, ptr args, i64 count, ptr out)` | Copy the value. The compiler tracks the exposure in source metadata. |

### Templates

| Function | Meaning |
|---|---|
| `i32 rcl_render(ptr ctx, i32 pos, ptr template, ptr args, ptr out)` | Render a template in a fresh frame. Evaluate omitted defaults and all locals before the body. Preserve the position of an error and add the call site. |
| `void rcl_block_build(ptr values, i64 count, ptr fragments, i64 fragment_count, ptr out)` | Render scalar parts and fragment lines using the indentation, line feeds and separators of the template. |

### Operations

Pass the address of the operation symbol in a step. Each result starts with `status`, `outcome`, `succeeded`, `failed`, `skipped`, `changed`, `attempts`, `duration`, `error`, `output`. Operation-specific fields follow in the order shown.

| Symbol | Operation | Arguments | Extra result fields | Meaning |
|---|---|---|---|---|
| `rcl_op_message` | `core/message` | `text` | | Print a message to the progress stream. |
| `rcl_op_exec` | `core/exec` | `cmd`, `env`, `stdin`, `workdir`, `okCodes`, `readOnly`, `creates`, `removes` | `stdout`, `stderr`, `exitCode`, `text` | Run a local program and check its exit code. Take `stdin` as a string in UTF-8, as bytes or as a stream, write its bytes unchanged, then close the pipe. An omitted input gives immediate EOF. End the program, without closing the pipe, if a stream fails before its end. Skip the command if `creates` exists or `removes` is absent. Check `creates` first and count dangling links as present. |
| `rcl_op_probe` | `core/probe` | `cmd`, `env`, `stdin`, `workdir`, `creates`, `removes` | `stdout`, `stderr`, `exitCode`, `text`, `ok` | Run a program as `exec` with `readOnly: true` and accept every exit code. `ok` is true for the exit code 0 and absent without an exit code. Events name the operation `exec`. |
| `rcl_op_sleep` | `core/sleep` | `duration` | | Wait on the clock of the run. Have no default deadline, and do not wait in a dry run. Fail with `RCL5003` at the deadline of the step and with `RCL5004` on cancellation. |
| `rcl_op_fail` | `core/fail` | `text`, `code` | | Fail with `RCL5001`, or with the code that `code` names, and the text as the message. Never try again. |
| `rcl_op_fs_read` | `core/fs.read` | `path` | | Read a regular file through links and give its text as `output`. Fail with `RCL5205` for content that is not UTF-8. |
| `rcl_op_fs_bytes` | `core/fs.bytes` | `path`, `limit` | | Read a regular file through links and give its bytes as `output`. Read at most `limit` bytes and one more, 1 MiB without the argument, and fail with `RCL5008` above the limit. |
| `rcl_op_fs_stream` | `core/fs.stream` | `path` | | Give a stream of the file as `output`: a value that names the file and the session of the step. Read nothing and open no session. The operation that takes the stream opens the file, on that session if it works on another machine. |
| `rcl_op_fs_stat` | `core/fs.stat` | `path` | | Describe a path without following a link at its end. `output` is a `FileInfo`, or null if nothing has the path. |
| `rcl_op_fs_list` | `core/fs.list` | `path`, `kind` | | Give the entries of a directory as a list of `FileInfo` in the order of their names, only those of `kind` if it is given. |
| `rcl_op_file` | `core/file` | `path`, `content`, `owner`, `group`, `mode`, `state`, `validate`, `backup` | | Make a file have the content, owner, group and mode, or remove a file or a link with `state: "absent"`. Take the content as a string in UTF-8, as bytes or as a stream. A stream is copied in pieces, gives no diff, and leaves `changed` unknown in a dry run, which does not read it. With `backup`, check `path` and `backup` with `stat` first; the write of the machine runs `validate` and makes the copy. Fail with `RCL4005` at the operation, without another try, for arguments that do not go together. Report each warning of the write as a `warning` event. |
| `rcl_op_directory` | `core/directory` | `path`, `owner`, `group`, `mode`, `state`, `fullMode` | | Make a directory exist with its owner, group and permissions, creating directories on the way, or remove an empty directory with `state: "absent"`. Use `mode` for nine bits or `fullMode` for all twelve. |
| `rcl_op_link` | `core/link` | `path`, `to` | | Make a symbolic link that holds `to`, replacing a link that points elsewhere in one step. |
| `rcl_op_prompt` | `core/prompt` | `text`, `default`, `allowEmpty` | | Ask `text` on the terminal of the program and give the line as `output`. An empty line gives `default`, the empty string with `allowEmpty`, or asks again. Without a terminal give `default`, or fail with `RCL5009` before the operation starts. Ask one prompt at a time, and have no default deadline. |
| `rcl_op_prompt_secret` | `core/prompt.secret` | `text`, `default`, `confirm` | | Ask as `prompt` with the echo of the terminal off. With `confirm`, ask twice and ask both again if the answers differ. |
| `rcl_op_random_string` | `core/random.string` | `length`, `alphabet`, `path`, `owner`, `group`, `mode` | | Give `length` characters of `alphabet` from the source of randomness of the system as `output`. With `path`, give the value of the file at the path, or create the file with the value and a line feed in one step through a new file and a hard link, with the mode `0o600` without `mode`. Fail with `RCL4005` at the operation for `owner`, `group` or `mode` without `path`. |
| `rcl_op_reboot` | `core/reboot` | | | Start the restart of the system of the target, wait until its boot id is another one, and open the sessions again that worked through the target. Try to reach the system every five seconds. Refuse the machine of the program, also through another session, with `RCL5006` before a session opens. Fail with `RCL5003` and the outcome `unknown` at the deadline, 15 minutes without a policy. |
| `rcl_op_http_get` | `net/http.get` | `url`, `headers`, `expect`, `maxBody`, `redirects`, `user`, `password`, `ca`, `connectTimeout` | `statusCode`, `headers`, `body` | Send a GET request and give the answer: its status, its headers with their names in lower case, and its body as text. Follow at most `redirects` redirections, none of them from `https` to `http` or to a URL with a login, and send `Authorization`, `Cookie`, `Host`, the login and every header whose value is not public only to the scheme, host and port of `url`. Accept a status from 200 to 299, or the one that `expect` names, and fail with `RCL5503` for another one. Fail with `RCL5008` and without the body for a body of more than `maxBody` bytes. |
| `rcl_op_http_post` | `net/http.post` | `url`, `headers`, `body`, `expect`, `maxBody`, `readOnly`, `user`, `password`, `ca`, `connectTimeout` | `statusCode`, `headers`, `body` | Send a POST request with `body`, a string in UTF-8, bytes or a stream, and give the answer as `http.get` does. A stream of a file on the machine of the step is sent with its length, and one of another machine in chunks. Follow no redirection. `changed` is null, or false with `readOnly`, which also lets a dry run send the request and a failure with an unknown outcome be tried again. |
| `rcl_op_http_put` | `net/http.put` | `url`, `headers`, `body`, `expect`, `maxBody`, `readOnly`, `user`, `password`, `ca`, `connectTimeout` | `statusCode`, `headers`, `body` | Send a PUT request as `http.post` does. A failure with an unknown outcome is tried again. |
| `rcl_op_http_patch` | `net/http.patch` | `url`, `headers`, `body`, `expect`, `maxBody`, `readOnly`, `user`, `password`, `ca`, `connectTimeout` | `statusCode`, `headers`, `body` | Send a PATCH request as `http.post` does. |
| `rcl_op_http_delete` | `net/http.delete` | `url`, `headers`, `expect`, `maxBody`, `readOnly`, `user`, `password`, `ca`, `connectTimeout` | `statusCode`, `headers`, `body` | Send a DELETE request without a body as `http.put` does. |
| `rcl_op_http_check` | `net/http.check` | `url`, `headers`, `expect`, `user`, `password`, `ca`, `connectTimeout` | `statusCode` | Send a GET request, follow no redirection, and check the status without reading the body. |
| `rcl_op_net_check` | `net/net.check` | `host`, `port`, `connectTimeout` | | Open a TCP connection to the port and close it, without sending anything. |
| `rcl_op_net_download` | `net/net.download` | `url`, `to`, `sha256`, `mode`, `headers`, `redirects`, `user`, `password`, `ca`, `connectTimeout` | | Make the file `to` have the content that `url` gives, in one step, as the write of `file` does. Send no request if the file has the digest `sha256` already. Fail with `RCL5506`, without another try, if the content has another digest. A failure leaves the old file. |
| `rcl_op_net_upload` | `net/net.upload` | `path`, `to`, `method`, `headers`, `expect`, `user`, `password`, `ca`, `connectTimeout` | `statusCode` | Send the file `path` with its length to the URL `to` with the method `PUT` or `POST`. A URL whose path ends with `/` gets the name of the file. A failure before the request, such as a file that does not exist, sends nothing. |

### Session types

Pass the address of the session type symbol in a session row. The setting under Via is the `via` field of the row, not an argument.

| Symbol | Session type | Settings | Via | Meaning |
|---|---|---|---|---|
| `rcl_session_local` | `core/local` | | | The machine of the program. It is always ready, reports no event and is never closed. The target of the entry scenario is such a session, which no table names. |
| `rcl_session_sudo` | `core/sudo` | `via`, `user`, `password`, `connectTimeout` | `via` | Runs every command of the session below as `user` through `sudo`, and tests the elevation once when it opens. Without `via` it works through the target. The machine is `user@<machine below>`. |
| `rcl_session_ssh` | `ssh/ssh` | `host`, `port`, `user`, `os`, `identity`, `passphrase`, `password`, `agent`, `verify`, `knownHosts`, `hostKey`, `via`, `connectTimeout`, `reconnectTimeout`, `keepAlive` | `via` | Connects to `host` over SSH, through the `ssh` session of `via` if it is given, checks the key of the machine, logs in with the key, the agent or the password, and reads the name of the kernel. The machine is `host`. |

### Results without an operation

These results start with the common fields. `abi.json` gives them under `results`.

| Name | Extra result fields | Meaning |
|---|---|---|
| `sequence` | `output` | The result of a group, a `match` step and a module invocation. `output` is the output of the sequence that ran, or Missing |
| `repeated` | `items`, `iterations` | The result of a step with `each`. `items` holds the outputs of the iterations that succeeded, in the order of the collection, and is Missing if the step has no output. `iterations` holds the result of every iteration that was reached |

### Tables

Each field takes one pointer-sized word. The first word has index 0. A `?` marks an optional word that can be zero. See [field definitions](docs/abi.md#tables) for their types and meanings.

| Table | Purpose | Fields in word order |
|---|---|---|
| `rcl_position` | Map a position index to a source file, line and column. | `file`, `file_len`, `line`, `column` |
| `rcl_arg` | Pass a named argument and its expression to an invocation. | `name`, `name_len`, `pos`, `thunk`, `level?`, `parts?`, `part_count?` |
| `rcl_part` | Name a part of an argument whose value is not public. | `index`, `key?`, `key_len?` |
| `rcl_prop` | Give a step one of its optional parts, such as a guard or a policy, or one of its sequences. | `key`, `pos`, `thunk?`, `seq?`, `level?`, `session?` |
| `rcl_step` | Evaluate a value, invoke an operation or a module, run a group or select a case, and store its result. | `kind`, `op?`, `pos`, `slot`, `args?`, `arg_count?`, `props?`, `prop_count?`, `expr?`, `module?`, `level?`, `sensitive?`, `sensitive_count?`, `private?` |
| `rcl_param` | Describe a parameter of the entry scenario or of a module, its type and its default. | `name`, `name_len`, `option?`, `option_len?`, `type_ref?`, `ty?`, `ty_len?`, `default_text?`, `default_len?`, `doc?`, `doc_len?`, `primary`, `slot`, `default?`, `reads?`, `read_count?`, `secret?`, `origin?`, `given?`, `given_count?` |
| `rcl_program` | Locate the entry frame, its steps, parameters, output, handlers and sessions. | `positions`, `position_count`, `params?`, `param_count?`, `slots`, `steps?`, `step_count?`, `output?`, `handlers?`, `handler_count?`, `sessions?`, `session_count?`, `entry?`, `entry_len?`, `sources?`, `source_count?`, `sel?`, `tags?`, `tag_count?`, `select?`, `select_count?`, `selection?`, `tool?`, `tool_len?` |
| `rcl_source` | Name a file of the project that the program was built from, with its digest. | `file`, `file_len`, `sha256` |
| `rcl_seq` | Hold the steps, handlers, output and sessions of a module, a group, a hook, a case or a handler. | `slots`, `steps?`, `step_count?`, `handlers?`, `handler_count?`, `output?`, `output_level?`, `sessions?`, `session_count?`, `sel?` |
| `rcl_session` | Declare a session of a sequence: managed, required or undeclared. | `kind`, `name`, `name_len`, `type?`, `via?`, `profile?`, `profile_len?`, `kernel?`, `kernel_len?` |
| `rcl_handler` | Name a handler of a sequence and its steps. | `name`, `name_len`, `pos`, `seq` |
| `rcl_module` | Name a module or an operation that is a module, with its parameters and its sequence. | `name`, `name_len`, `file`, `file_len`, `params?`, `param_count?`, `seq`, `operation?`, `timeout?`, `once?`, `manages?` |
| `rcl_manages` | Name the thing that an operation manages, the key `manages` of a manifest. | `kind`, `kind_len`, `key?`, `key_count?`, `part?` |
| `rcl_test` | Run one check of a test program. | `pos`, `name`, `name_len`, `check` |
| `rcl_tag` | Name a tag of a program with a UTF-8 constant. | `name`, `name_len` |
| `rcl_sel` | Hold the tags and the reads of one sequence, for `--tags` and `--skip-tags`. | `steps?`, `unit_tags?`, `unit_tag_count?`, `output_reads?`, `output_read_count?` |
| `rcl_sel_step` | Give the tags of a step and the names that its functions read. | `tags?`, `tag_count?`, `reads?`, `read_count?`, `read_only?` |
| `rcl_read` | Name a step or a value that a function reads. | `step`, `pos`, `output?` |
| `rcl_field` | Name a field of a record with a UTF-8 constant. | `ptr`, `len` |
| `rcl_record` | Describe a record type with a name, field array and field names that live for the whole program. | `name`, `name_len`, `fields`, `count` |
| `rcl_type` | Describe the type of a parameter or a nested value without parsing its display text. | `kind`, `inner?`, `record?`, `members?` |
| `rcl_member` | Bind a record field according to its checked type, presence rule and constant default. | `ty`, `optional`, `default_value?`, `default_len?`, `minimum?`, `maximum?` |
| `rcl_binding` | Initialize one slot of a template from a generated expression. | `slot`, `init`, `reads?`, `read_count?` |
| `rcl_template` | Describe the frame and functions of a template independently of its caller. | `param_count`, `slots`, `bindings?`, `binding_count?`, `body` |
| `rcl_fragment` | Describe one list insertion in a formatted block or external template. | `index`, `indent`, `indent_len`, `line_feed`, `separator` |

Step kinds in `rcl_step.kind` are `group = 2`, `invocation = 1`, `match = 3`, `session = 4`, `value = 0`.

Property keys in `rcl_prop.key` are `always = 11`, `case = 13`, `concurrency = 17`, `deferHandlers = 22`, `each = 16`, `else = 14`, `maxFailures = 18`, `notify = 15`, `on = 19`, `on failure = 10`, `output = 2`, `policy.allowFail = 6`, `policy.attempts = 4`, `policy.changedWhen = 7`, `policy.delay = 5`, `policy.failedWhen = 8`, `policy.timeout = 3`, `steps = 9`, `subject = 12`, `target = 20`, `title = 1`, `using = 21`, `when = 0`.

Type kinds in `rcl_type.kind` are `any = 0`, `bool = 2`, `bytes = 8`, `datetime = 6`, `duration = 5`, `float = 4`, `int = 3`, `list = 9`, `map = 10`, `nullable = 1`, `record = 11`, `string = 7`.

Parameter origins in `rcl_param.origin` are `default = 1`, `forks = 3`, `given = 2`, `maxFailures = 4`, `option = 0`, `plays = 7`, `prompt = 6`, `user = 5`.

Session kinds in `rcl_session.kind` are `managed = 0`, `required = 1`, `undeclared = 2`.

### Frames

A run of a sequence has a frame with the slots of its table: its
parameters, its entries of `values` and the results with a name after
`as`. An execution of an invocation, a group or a `match` step has a frame
of three slots, the frame of the step. Frames alternate: the frame of a
step is inside the frame of the sequence that holds the step, and the
steps of a group, a hook and a case run in a frame inside the frame of
their step. A handler runs in a frame inside the frame of the sequence
that declares it. A module and the entry scenario have a frame with no
frame around it. `abi.json` gives the slots of the frame of a step under
`step_frame`.

| Slot | Name | Holds |
|---|---|---|
| 0 | `first` | The index or the key of the iteration. Missing in a step without `each` |
| 1 | `element` | The element of the iteration. Missing in a step without `each` |
| 2 | `result` | `result`: the result of the try for `policy.failedWhen`, `policy.changedWhen` and `output`, and the result as it is published in the hooks. Missing before |

The default of a parameter, an entry of `values` and the output of a
sequence (`output` of `rcl_program` and `rcl_seq`) receive the frame of the
sequence. An argument and a property, also a subject and a pattern,
receive the frame of the step: a name of the sequence is at depth 1 there.
A repeated step has one frame of the step for its collection and its
limits, with the three slots Missing, and one for every iteration, with
`first` and `element` set.
`timeout` of `rcl_module` reads no variable.

Version 1 of the interface changed once without a new number, with groups,
`match` steps, handlers and modules: the expressions of a step receive the
frame of the step, and `result` moved there from a slot of the sequence. A
module that the older generator wrote reads its names at the wrong depth,
so build it again with a generator that knows `step_frame`
(rnclang/runcil#28).

<!-- END GENERATED ABI -->
