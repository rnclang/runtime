# The C interface, version 1

This is the interface between a module that `runcil build` generates and the
runtime. It belongs to this implementation; design/architecture.md, section
5, of the specification repository gives its rules. The code is in
`crates/rcl-rt/src/abi/`.

The interface of a shared scenario library to its host is separate.
That interface is experimental and has version 0. A local command
started by the library does not inherit `VAULT_TOKEN`, `VAULT_SECRET_ID`
or variables with the prefix `RUNCIL_SECRET_`. The library leaves
the host environment unchanged. A runtime fault can end the host
process. Run a standalone scenario in a separate process if the host
needs isolation.

## Rules

- Every function has C linkage and a name that starts with `rcl_`.
- A parameter is a pointer (`ptr`), an `i32`, an `i64` or a `double`. No
  structure is passed by value, so the signatures are the same on every
  target.
- A value is 16 bytes, a tag word and a payload word. A module keeps values
  in slots on its stack that start as Missing (all bits zero) and drops them
  with `rcl_v_drop` in its one exit block.
- A function that gives a value writes it to its last parameter, `out`.
  `out` points to a valid value, Missing at least. The old value is dropped.
- A function that can fail takes `ptr ctx, i32 pos` first and returns 0 for
  a value or 1 for an error. `rcl_map_new` takes `ptr ctx, ptr positions`
  instead, with a position for each key. The error is stored in the
  context, and the module returns the status at once.
  A callback can also return 2 for Unknown. A template passes this status through.
- In a dry run, a function of the module ends with the status 2 at the first
  read of an unknown value (dry-run.md, section 3.2). `rcl_v_known` finds
  it. The other functions expect known values, except the selections of a
  part, which can give an unknown one. An entry of `outputs` has a function
  of its own: if it returns 2, the module writes `rcl_v_unknown` in its
  place and goes on (dry-run.md, section 3.3).
- Strings are UTF-8 with a length. Binary values can contain arbitrary
  bytes. A constant passed to `rcl_v_str` or `rcl_v_bytes` must stay
  immutable for the whole program. Both lengths count octets and fit in
  48 bits. Copies borrow the same storage. Drops leave that storage intact.
- Tables have fields of pointer size only. A string in a table is two
  fields: its pointer and its length.
- The runtime is the global allocator of the program. It wipes every block
  of memory when the block is freed, so a copy of a secret does not stay in
  freed memory (design/runtime.md, section 8).

An eager call borrows `count` arguments in parameter order, including defaults and each variadic value.
Pass a null `args` for zero arguments.
The linker resolves one symbol per function.
A dot in a function name becomes an underscore.
Pass null for `types` unless a row specifies a type.
A failed call leaves `out` unchanged.
The compiler lowers lazy `default` to branches and uses `rcl_render` for templates.

## Functions of the module

A module defines one function for each expression: a guard, a title, a
policy, an argument, an output, a default, an entry of `values`, the
subject and the patterns of a `match` step, the default deadline of an
operation that is a module.

```text
i32 thunk(ptr ctx, ptr frame, ptr out)
```

It returns 0 with its value in `out`, 1 for an error that a runtime function
stored in `ctx`, or 2 for Unknown in a dry run. It reads bound values with
`rcl_frame_get` and supplied arguments with `rcl_frame_arg`. It never
writes to a frame. The section "Frames" says which frame it receives.

`main` of the module calls `rcl_abi_1` and then `rcl_run` for a scenario,
`rcl_run_inventory` for a scenario with a parameter of the type `Inventory`,
`rcl_run_tests` for a test program, or `rcl_run_case` for a program of
cases.

Each of these functions first opens `/dev/null` for each of the descriptors
0, 1 and 2 that is closed, so that no file of the program gets one of these
numbers. `main` opens nothing before the call.

With the option `--runcil:check` a program of a scenario only checks its
command line. It binds the arguments, checks the selection of `--tags` and
`--skip-tags`, reports the errors and ends with status 0 or 2. It obtains no
secret, opens no session, performs no step and writes no record. `--help`,
`--version` and `--list-tags` come first, as without the option. The option
is internal: `runcil run` uses it before it runs a command that gives a
secret, and no help names it. A program without the option reports it as an
unknown option and runs nothing.

The option `--runcil:inventory=N` is internal too. `runcil run` gives it in
the place of `--inventory` for an inventory that it converted from Ansible,
and only a program with a parameter of the type `Inventory` knows it. `N` is
the number of a descriptor above 2, of a regular file that the caller leaves
open. The program reads the file from its start, whatever its position is, so
the check of the command line and the run can get the same open file. It
holds one JSON object:

| Member | Value |
|---|---|
| `path` | The path that a person gave, for messages |
| `text` | An inventory file (inventory.md, section 2) |
| `places` | An array of `[line, file, at]`: the lines of `text` from `line` up to that of the next element come from the line `at` of `file`. An error in them has that position. Empty if `text` is the file at `path` as a person wrote it: then the positions are those of `text`, and it is JSON if `path` ends in `.json` |
| `hosts` | The names of the hosts that the plays select. `--limit` can name every host of `text`, and selects from these |
| `local` | The names of the hosts of the plays on this machine. One that `text` does not have is a host without groups and `vars` |
| `plays` | For a playbook with several plays, one object for each in their order: `hosts`, the names of its hosts, and `params`, the names of its parameters. Empty for one scenario, which runs on every host |

A program of cases holds all evaluate or run cases of a conformance file,
one entry scenario for each case (conformance/README.md, "Starting a
case"). `rcl_run_case` takes an array of `count` pointers to `rcl_program`
tables, in the order of the cases. The module passes `rcl_library_hosts`
as `hosts` if any case has a parameter of type `Inventory`. Otherwise it
passes null, so the program omits the inventory reader. The callback
only binds parameters of that type in the selected case.
The command line holds options, such as
`--events json`, or `--inventory` with `--limit` for a case with a
parameter of the type `Inventory`. Standard input holds one JSON object,
`{"case": N, "args": {...}}`, with the arguments by parameter name in the
notation of values.md, section 16. The runtime loads only table N, binds
the arguments to its parameters by their type descriptions, applies the
field rules of a record type as an argument file does, lets an option of
a parameter win over them, obtains the
secrets from `RUNCIL_SECRET_name` or the terminal (a secret is never an
argument, and `--secret-env`, `--secret-file` and `--secret-fd` are not
options of such a program), and runs it. After
a run that succeeded, standard output holds the output in the same
notation on one line, and nothing for a scenario without an output. With
`--events json`, the error of a failed run is the `error` of the event
`end`. A request that cannot be read, a case outside the table, an unknown
parameter, a missing required argument and a value that does not fit its
type give status 2 and a message on standard error, and nothing runs. The
run of a case writes a record only if the command line has `--history`.

A module for a scenario in a library ([library.md](https://github.com/rnclang/rnclang/blob/master/spec/library.md))
defines the function `<name>_library` instead of `main`. It returns a constant
table `runcil_library`: the version 0 as an `i32`, and then the addresses of
six functions. `perform`, `cancel` and `destroy` are functions of the runtime.
The module defines the other three, which give a text by value or need the
program table:

```text
{ptr, i64} describe()          calls rcl_library_describe
ptr        create(ptr request) calls rcl_library_create
{ptr, i64} result(ptr run)     calls rcl_library_result
```

A text is a pointer and a length, `{ptr, i64}`. The program table lives as long
as the library. `hosts` is null, or `rcl_library_hosts` for an entry scenario
with a parameter of the type `Inventory`: only a library that names it holds
the reader of the file. `crates/rcl-rt-pack/tests/library.ll` is such a module.

For a standard function the module supplies an array of `rcl_type` rows
in type parameter order and an array of `count` values in argument order.
`parse[T](text)` takes one type and one value. `len` and `trim` each take one
value and accept a null type pointer.

For `rcl_collect`, `source` points to a list or map evaluated once.
Visit elements in list order or ascending key order. Child slots 0 and 1 hold the index
or key and the value. With a null source both slots are Missing. Callbacks
can read the enclosing frame at depth 1. A null `when` includes every
element. Otherwise evaluate the guard first and skip the element on false.
For each included element evaluate the optional key and then the item.
An error or Unknown returns its status immediately without writing a
partial result. A repeated key gives `RCL4007` at `pos`.

For `rcl_match`, evaluate the subject once before the call. Supply its
position and a UTF-8 name for diagnostics. A null name of length zero
selects the label `subject`. Pass one scalar constant and one callback
per pattern in parallel arrays. Reuse a callback for alternatives of the
same arm. A zero count permits null array pointers. Only the matching
callback or the optional fallback runs, in the caller's frame. On an error
or Unknown, the output slot retains its previous value. With no match
and no fallback the runtime reports `RCL4010` at the subject position.

## Exported functions

### Program entry

| Function | Meaning |
|---|---|
| `void rcl_abi_1()` | Require ABI version 1 at link time. |
| `i32 rcl_run(i32 argc, ptr argv, ptr program)` | Bind arguments and run the entry scenario. Write progress to stderr and JSON output to stdout. Return 0 for success, 1 for failure or 2 for invalid arguments. |
| `i32 rcl_run_inventory(i32 argc, ptr argv, ptr program)` | As `rcl_run`, for an entry scenario with a parameter of the type `Inventory`. The options `--inventory` and `--limit` give it the hosts of a file. |
| `i32 rcl_run_case(i32 argc, ptr argv, ptr programs, i64 count, ptr hosts)` | Read the case number and typed arguments from stdin and run that program of the `count` programs. Pass `rcl_library_hosts` if any case takes an inventory, null otherwise. Write progress to stderr and the output in the typed notation to stdout. Return 0 for success, 1 for failure or 2 for an invalid request, case or argument. |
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

## Symbols of operations

A step names its operation by the address of a symbol. Generated code takes
the address and never reads the symbol. The link keeps only the operations
that a program uses. `abi.ll` of a pack declares every symbol with the type
that it has in the bitcode.

An operation is named as a plan names it: the contract and the operation,
such as `core/exec`. An argument is named by the name of the contract.

Every result of an operation has one layout, whether its step has an output
or not. It has the common fields `status`, `outcome`, `succeeded`, `failed`,
`skipped`, `changed`, `attempts`, `duration` and `error`, in this order;
then `output`; then the result fields below. `output` holds the output of
the contract, such as the text of `fs.read`, and is Missing for an
operation without one. The output of a step reads its own result with the
output of the contract in `output`, and the step then publishes a new
record with its own output in that field. A field therefore has the same index in every result of an
operation, wherever the value came from, and `abi.json` gives one list,
`result`, with all fields in their order.

`sh` has no symbol. The module performs it as the `exec` of operations.md,
section 3.7: `cmd` is `[shell, "-e", "-c", script]`, and `env` is the
result of `rcl_fn_merge` with the entries of `env` first and the variables
of the script after them.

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

## Symbols of session types

A session row names its type by the address of a symbol, as a step names
its operation. Generated code takes the address and never reads the symbol,
so a program without a session of a type holds no code of it. `abi.ll`
declares every symbol. A session type is named as a plan names it, from
the contract and the type, such as `core/sudo`. A setting is named by the
name of the contract. `abi.json` gives every type under `sessions`, with
its settings in the order of the contract and `via`, the setting that holds
a session, or null. That setting is no argument of the step of the kind
`session`: it is the field `via` of the row (section "Tables").

| Symbol | Session type | Settings | Via | Meaning |
|---|---|---|---|---|
| `rcl_session_local` | `core/local` | | | The machine of the program. It is always ready, reports no event and is never closed. The target of the entry scenario is such a session, which no table names. |
| `rcl_session_sudo` | `core/sudo` | `via`, `user`, `password`, `connectTimeout` | `via` | Runs every command of the session below as `user` through `sudo`, and tests the elevation once when it opens. Without `via` it works through the target. The machine is `user@<machine below>`. |
| `rcl_session_ssh` | `ssh/ssh` | `host`, `port`, `user`, `os`, `identity`, `passphrase`, `password`, `agent`, `verify`, `knownHosts`, `hostKey`, `via`, `connectTimeout`, `reconnectTimeout`, `keepAlive` | `via` | Connects to `host` over SSH, through the `ssh` session of `via` if it is given, checks the key of the machine, logs in with the key, the agent or the password, and reads the name of the kernel. The machine is `host`. |

## Symbol of the selection

`rcl_selection` is the code that loads the tables of the selection and makes
the program of a run with `--tags` or `--skip-tags` (section `rcl_sel`).
`rcl_program` of a program with tags holds its address in the field
`selection`. Generated code never reads the symbol, and a program without
tags does not name it, so it holds none of this code. Such a program
still takes the options: a tag is an error of the command line, and
`--list-tags` prints nothing. `abi.ll` declares the symbol.

## Results without an operation

A group, a `match` step, a module invocation and a repeated step have a
result that belongs to no operation. Each has one layout, as the result of
an operation has: the common fields, then the fields below. `abi.json`
gives every such layout under `results`, with all fields in their order.

| Name | Extra result fields | Meaning |
|---|---|---|
| `sequence` | `output` | The result of a group, a `match` step and a module invocation. `output` is the output of the sequence that ran, or Missing |
| `repeated` | `items`, `iterations` | The result of a step with `each`. `items` holds the outputs of the iterations that succeeded, in the order of the collection, and is Missing if the step has no output. `iterations` holds the result of every iteration that was reached |

## Frames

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

## Tables

All fields are words: a pointer or an unsigned integer of pointer size. A
string is two fields, the pointer and the length, such as `file` and
`file_len`.

The generator finds a field by its name: `abi.json` of a pack gives the
fields of every table in their order. An optional field may be all bits
zero, which means none or absent, so a generator that does not know it
leaves it zero. A required field that the generator does not know is an
error of the build. The rows of an array follow each other, and `abi.json`
gives the size of a row too: a new field, also an optional one, moves the
rows. So a module works only with the pack that it was generated for.
`runcil` always links that pack. Nothing refuses a module that is linked by
hand with another one. The macro `table!` of `crates/rcl-rt/src/abi/tables.rs`
declares the tables and marks the optional fields.

The loader turns the tables of a sequence into the structures of the engine
once, by the address of the table, when the program starts. It evaluates
nothing while it loads. The address of an `rcl_seq` names its sequence, so
the generator writes these tables as constants with a significant address,
without `unnamed_addr`. The loader refuses a table that the generator does
not write: a key that the kind of the step does not have or that stands
twice, a group without `steps`, an invocation with both or neither of `op`
and `module`, `concurrency` or `maxFailures` on an invocation without
`each`, a `notify` that names no handler of a sequence around the step, a
`notify` in a handler that names this handler or one before it in its
sequence, two handlers with one table. It refuses the tables of sessions
that the section `rcl_session` lists, and the tables of the selection that
the section `rcl_sel` lists.

### `rcl_position`

Map a position index to a source file, line and column.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `file` | | The file name, from the root of the project |
| 1 | `file_len` | | The file name length in bytes |
| 2 | `line` | | From 1 |
| 3 | `column` | | In code points, from 1 |

### `rcl_arg`

Pass a named argument and its expression to an invocation.

A level is a word of the tables that says whether a value can be shown
(secrets.md, section 2): 0 public, 1 marked, 2 sensitive. The engine
redacts a value that is not public in events, and an error of its
evaluation keeps its code and position but quotes nothing. A secret of a
module is bound with an argument that names it, as `using` does.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `name` | | The name of the argument in the contract, or of the parameter or secret of the module |
| 1 | `name_len` | | The name length in bytes |
| 2 | `pos` | | The index of the position of the value |
| 3 | `thunk` | | The function of the value |
| 4 | `level` | yes | The level of the value |
| 5 | `parts` | yes | For a list or a block written in place whose level is not public, the `rcl_part` rows of the parts that are not public; null to redact the whole value |
| 6 | `part_count` | yes | Their number |

### `rcl_part`

Name a part of an argument whose value is not public.

A list is redacted element by element and a map or block value by value;
the keys of a map stay. The words of a command line are the elements of
its list: a word with an insertion that is not public is one part, and a
line that also inserts a list is redacted as a whole. The parts of
`headers` also decide which headers of a network operation go on after a
redirection to another server: a part stays at the first one (network.md,
section 4.3).

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `index` | | The index of the element of a list. Ignored with a key |
| 1 | `key` | yes | The key of a value of a map or a block; null for an element of a list |
| 2 | `key_len` | yes | The key length in bytes |

### `rcl_prop`

Give a step one of its optional parts, such as a guard or a policy, or one of its sequences.

`properties` in `abi.json` gives the number of each key. A step lists its
properties in the order of the source, each key once except `case` and
`notify`. The engine evaluates the guard first and the title second, then
the policies in the order of the list, except `policy.changedWhen` and
`policy.failedWhen` (execution.md, section 2). The keys `on`, `target` and
`using` name a session row in `session` and have neither `thunk` nor
`seq`; every other key leaves `session` null. `deferHandlers` has no value
at all: the generator writes it for `true` only.

| Key | `thunk` | `seq` | When the engine evaluates it |
|---|---|---|---|
| `when` | `bool` | | First. False skips the step |
| `title` | `string` | | After the guard, once for all tries. The events of the step carry it |
| `output` | The output | | After a success and `policy.changedWhen` |
| `policy.timeout` | `duration` above `0s` | | With the policies. It replaces the default deadline of the contract |
| `policy.attempts` | `int` of at least 1 | | With the policies |
| `policy.delay` | `duration`, not negative | | With the policies. The wait before each new try |
| `policy.allowFail` | `bool` | | With the policies |
| `policy.changedWhen` | `bool` | | After a try that succeeded, before the output |
| `policy.failedWhen` | `bool` | | After each try that did its work |
| `steps` | | The steps of a group | Exactly once in a group |
| `on failure` | | The steps of the hook | After the step failed |
| `always` | | The steps of the hook | After the step ended, also after `on failure` |
| `subject` | The subject of a `match` step | | When the step starts. `RCL4010` at `pos` if no case fits and the step has no `else` |
| `case` | One pattern: a function that gives the constant | The steps of the case | After the subject, in the order of the list. One row for each pattern; the alternatives of one case name the same table |
| `else` | | The steps of the case | When no pattern fits |
| `notify` | | The table of the handler | After the step succeeded with `changed` true. One row for each handler that the step names |
| `each` | The collection, a list or a map | | First, with the frame of the step whose three slots are Missing. The step is repeated for every element |
| `concurrency` | `int` of at least 1 | | After `each`. Of the iterations; for a group without `each`, of its steps, after its policies |
| `maxFailures` | `int` of at least 1 | | With `concurrency`. After so many failures no further iteration or step starts. With `each`, an iteration whose failure `policy.allowFail` tolerates counts too |
| `sharedLimit` | `int` of at least 1 | | With `concurrency` for a step with `each`, otherwise after the guard. The execution then waits until fewer executions of this step run in the whole run (execution.md, section 5.4) |
| `on` | | | A group. The target of its steps, its handlers and its hooks: a row around the group, or a managed row of the `steps` of the group itself. At most once |
| `target` | | | An invocation. The session before the head: an operation works on it, and a module has it as the target of its sequence. At most once |
| `using` | | | A module invocation. One row for each required row of the module, in the order of those rows. A null `session` is the target of the step |
| `deferHandlers` | | | A module invocation or a group. The sequence around the step runs the handlers of the module or of the group at its own end (language.md, section 27.8) |

A policy value outside its limits fails the step with `RCL4005` at the
position of the property. `output`, `policy.changedWhen` and
`policy.failedWhen` read the result of the try in the slot `result` of the
frame of the step (section "Frames"). `pos` of a row is the position of its
value: for a sequence the first word of the block, for `case` the pattern,
for `notify` the name of the handler, for a session the name of the
session.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `key` | | The number of the key |
| 1 | `pos` | | The index of the position of the value |
| 2 | `thunk` | yes | The function of the value; null for a key without one |
| 3 | `seq` | yes | The `rcl_seq` of the key; null for a key without one |
| 4 | `level` | yes | The level of the value of `thunk`, such as a guard or an `output` that reads a secret |
| 5 | `session` | yes | The `rcl_session` row of `on`, `target` and `using`; null for the target of the scope |

### `rcl_step`

Evaluate a value, invoke an operation or a module, run a group or select a case, and store its result.

The entries in the `kind` row come from `kinds` in `abi.json`. An
invocation names exactly one of an operation and a module. A group takes
the keys `when`, `title`, `policy.timeout`, `policy.attempts`,
`policy.delay`, `policy.allowFail`, `each`, `concurrency`, `maxFailures`,
`sharedLimit`, `steps`, `on failure`, `always`, `on` and `deferHandlers`;
a `match` step takes `subject`, `case` and `else`; an invocation also takes
`target` and `using`. A module invocation takes `deferHandlers`, and all
policies but `changedWhen` and `failedWhen`. A module that is an operation takes
the policies of an operation and no `deferHandlers`. Its arguments are
named by the parameters of the module.

A step of the kind `session` binds the settings of a managed row of
`sessions` of its sequence. There is one for each managed row, in the order
of the rows, among the `value` steps before every other step. Its `args`
are the settings that the declaration gives, named by the contract, each
without `parts`; the setting that holds a session is `via` of the row. The
function of a setting receives the frame of the sequence, as an entry of
values does.

| Word | Field | Optional | `value` | `invocation` | `group` | `match` | `session` |
|---|---|---|---|---|---|---|---|
| 0 | `kind` | | 0 | 1 | 2 | 3 | 4 |
| 1 | `op` | yes | null | The address of `rcl_op_…`, or null | null | null | null |
| 2 | `pos` | | The position of the entry | The position of the head | The position of the head | The position of the head | The position of the name of the session |
| 3 | `slot` | | The slot of the value | The slot of the result plus 1, or 0 | The same | The same | The index of the managed row in `sessions` |
| 4 | `args` | yes | null | The arguments, in the order of the source | null | null | The settings |
| 5 | `arg_count` | yes | 0 | Their number | 0 | 0 | Their number |
| 6 | `props` | yes | null | The `rcl_prop` rows, in the order of the source | The same | The same | null |
| 7 | `prop_count` | yes | 0 | Their number | The same | The same | 0 |
| 8 | `expr` | yes | The expression | null | null | null | null |
| 9 | `module` | yes | null | The `rcl_module`, or null | null | null | null |
| 10 | `level` | yes | The level of the expression | 0 | 0 | 0 | 0 |
| 11 | `sensitive` | yes | null | The `rcl_field` rows of the sensitive fields of the result, or null | null | null | null |
| 12 | `sensitive_count` | yes | 0 | Their number | 0 | 0 | 0 |
| 13 | `private` | yes | 0 | 1 for `sensitive: true`, or 0 | 0 | 0 | 0 |

The sensitive fields of an invocation are those of secrets.md, section 3:
the fields that the contract or the property `sensitive` marks, and
`stdout`, `stderr` and `text` of a process that got a value that is not
public. No `output` event is reported for a sensitive `stdout` or
`stderr`, and the event `finished` redacts each sensitive field.

`sensitive: true` marks `output` too, also for an operation without result
fields. An operation or a module with a sensitive field reports no diff in a
dry run, so the row of `output` is what hides the diff of a `file` with
`sensitive: true` (operations.md, section 4.5).

`private` hides what the invocation got (secrets.md, section 7.1): every
argument in its events, the key of its iteration, also in the `path` of the
events inside it, and the values that the message of a failure would quote. For
the invocation of a module it holds for every step inside the module, at any
depth. The rows of `sensitive` are still needed: they decide which fields of the
result later steps can show.

### `rcl_param`

Describe a parameter of the entry scenario or of a module, its type and its default.

The rows stand in the order of the declarations. The engine evaluates the
default of a row after the defaults of the rows in `reads` that are not
bound, and otherwise in the order of the rows (language.md, section 13.14).
Only the command line reads `option`, `type_ref` and `ty`, so they are
zero in a module that is not the entry scenario.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `name` | | The parameter name |
| 1 | `name_len` | | The name length in bytes |
| 2 | `option` | yes | Without `--` |
| 3 | `option_len` | yes | The option name length in bytes |
| 4 | `type_ref` | yes | Pointer to the binding rules in `rcl_type` |
| 5 | `ty` | yes | Display text for help, such as `list[string]` |
| 6 | `ty_len` | yes | The type name length in bytes |
| 7 | `default_text` | yes | The default as the source writes it; null for a required parameter |
| 8 | `default_len` | yes | The default expression length in bytes |
| 9 | `doc` | yes | The documentation comment; null for none |
| 10 | `doc_len` | yes | The documentation length in bytes |
| 11 | `primary` | | 0 or 1 |
| 12 | `slot` | | The slot in the frame of the scenario or the module |
| 13 | `default` | yes | The function of the default; null for a required parameter |
| 14 | `reads` | yes | The parameters that the default reads, as indexes of rows of the same table |
| 15 | `read_count` | yes | Their number |
| 16 | `secret` | yes | 1 for a secret, 0 otherwise |
| 17 | `origin` | yes | Where the value comes from, a number of `param_origins` in `abi.json` |
| 18 | `given` | yes | For the origin `given`: the `rcl_param` rows of the scenario that the wrapper runs |
| 19 | `given_count` | yes | Their number |

A secret (secrets.md, section 1) has `type_ref` with the kind `string` or
`bytes`, `ty`, `doc` and `slot`, no option and no default, and is not
primary. The program obtains the secrets of the entry scenario from the
sources of secrets.md, section 8, in the order of the rows, before the first
step; `--help` lists them without a value. A module binds its secret from
the argument of the invocation that names it, and the event of the
invocation redacts it.

A scenario has parameters of the origin `option` only, 0: the options of
the program give the value, or `--inventory` for the type `Inventory`, or
the sources of a secret. The other origins are for the wrapper of a run
over an inventory (inventory.md, section 5), which takes the place of the
entry scenario:

| Origin | The value |
|---|---|
| `default` | The default of the parameter. The command line does not know the name |
| `given` | A map of the values that the command line gives to the parameters in the rows of `given`, by their names |
| `forks` | The option `--forks` |
| `maxFailures` | The option `--max-failures` |
| `user` | The name of the user that runs the program |
| `prompt` | For a secret: the answer on the terminal to the question in `doc`. No other source than `--secrets-fd` gives it |
| `plays` | A list with one element for each play of a playbook: the list of the names of its hosts, from `plays` of the converted inventory |

A program with a parameter of the origin `given` is a wrapper. Its first
group with a position checks the hosts of the inventory, one iteration for
each in their order, and its second group runs the scenario on the hosts
that passed. For a playbook with several plays, each play has such a group,
in the order of the plays. Each of them has an iteration for every host that
passed, and skips it for a host that the play does not have. The runtime
reports the hosts by outcome from the ends of these iterations, each host
once: when it failed, or when the last play that has it ended. It takes
every position in the file of the first group for one of the wrapper, and
never shows it as the place of an error.

### `rcl_program`

Locate the entry frame, its steps, parameters, output, handlers and sessions.

The entry scenario stays in the program table. The loader reads it like an
`rcl_seq`.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `positions` | | The table of positions. A position index is an index into it |
| 1 | `position_count` | | The number of source positions |
| 2 | `params` | yes | The parameters, in the order of their declarations |
| 3 | `param_count` | yes | The number of parameters |
| 4 | `slots` | | The number of slots of the frame of the entry scenario |
| 5 | `steps` | yes | The steps of the entry scenario in source order |
| 6 | `step_count` | yes | The number of steps |
| 7 | `output` | yes | The function of the output; null for none |
| 8 | `handlers` | yes | The handlers of the entry scenario, in the order of their declarations |
| 9 | `handler_count` | yes | Their number |
| 10 | `sessions` | yes | The `rcl_session` rows of the entry scenario. None is required |
| 11 | `session_count` | yes | Their number |
| 12 | `entry` | yes | The path of the entry file from the root of the project |
| 13 | `entry_len` | yes | The path length in bytes |
| 14 | `sources` | yes | The files that the program was built from, `rcl_source` rows in the order of their paths |
| 15 | `source_count` | yes | Their number |
| 16 | `sel` | yes | The data of the selection for the steps of the entry scenario |
| 17 | `tags` | yes | The `rcl_tag` rows of the program |
| 18 | `tag_count` | yes | Their number; 0 for a program without tags |
| 19 | `select` | yes | Pointers to the `rcl_module` tables where the selection starts, in the wrapper of a run over an inventory: the scenario, or each play. Null for the program itself. It has no effect without `tags` |
| 20 | `select_count` | yes | Their number |
| 21 | `selection` | yes | The symbol `rcl_selection` for a program with `tags`, null for any other |
| 22 | `tool` | yes | The name and the version of the tool that built the program, as in `runcil 0.3.1`, for the record of a run and for `--describe` |
| 23 | `tool_len` | yes | Its length in bytes |

The generator writes `sel`, `tags` and `selection`, and `sel` of an
`rcl_seq`, only for a program with a tag. The steps of a wrapper outside of
`select` run with every selection, and the program names the tags of its
module.

`entry` and `sources` are the field `program` of the record of a run
(tool.md, section "The record of a run"), which says which files belong to
it. The record of a program without them has no `entry` and an empty
`files`, which the schema of the record does not allow, so the generator of
a scenario writes both. For `rcl_run_case` they matter only in a run with
`--history`, the only one that has a record.

### `rcl_source`

Name a file of the project that the program was built from, with its digest.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `file` | | The path from the root of the project |
| 1 | `file_len` | | The path length in bytes |
| 2 | `sha256` | | Pointer to the 32 bytes of the SHA-256 of the file |

### `rcl_seq`

Hold the steps, handlers, output and sessions of a module, a group, a hook, a case or a handler.

The generator writes one table for each sequence of the source and one for
each module. A module invoked in ten places is one table.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `slots` | | The number of slots of the frame of the sequence |
| 1 | `steps` | yes | The steps in source order |
| 2 | `step_count` | yes | The number of steps |
| 3 | `handlers` | yes | The handlers, in the order of their declarations |
| 4 | `handler_count` | yes | Their number |
| 5 | `output` | yes | The function of the output, called with the frame of the sequence; null for none |
| 6 | `output_level` | yes | The level of the output |
| 7 | `sessions` | yes | The `rcl_session` rows of the sequence |
| 8 | `session_count` | yes | Their number |
| 9 | `sel` | yes | The data of the selection for the steps of the sequence |

### `rcl_session`

Declare a session of a sequence: managed, required or undeclared.

A run of the sequence has one session for each row, and the engine closes
them in the reverse order of the rows when the run ends. An address names a
row, so the generator writes these tables without `unnamed_addr`. The kinds
come from `session_kinds` in `abi.json`.

| Kind | In the source | `type` | Stands in the table of |
|---|---|---|---|
| `managed` | An entry of a `sessions` block | The symbol of its type | A scenario, a module, or the `steps` of a group |
| `required` | `session name: T` | null | A module |
| `undeclared` | The name of a session type that stands for a session, such as `sudo` in `sudo.exec` | The symbol of that type | A scenario, a module, the `steps` of a group, a hook or a handler |

The managed and the required rows come first, in the order of their
declarations, then the undeclared rows in the order of their first use. An
undeclared row that `via` of a managed row names stands before that row. A
case of a `match` step has no rows. The loader resolves every address of a
row once: it looks in the tables of the sequences around the place, from
the innermost outward, up to the module or the entry scenario. It refuses a
row whose kind does not fit its table, a managed or undeclared row without
`type` and a required row with one, a `via` on a type without a setting
that holds a session or one that names its own row or a later row, a
managed row without exactly one step of the kind `session`, such steps out
of the order of the rows or after a step that is neither a `value` nor a
`session`, a setting that the type does not have, an address that is no row
around the place, a number of `using` rows that is not the number of
required rows of the module, and `using` on an operation.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `kind` | | The number of the kind |
| 1 | `name` | | The name of the declaration, or of the type for an undeclared row: the field `session` of events |
| 2 | `name_len` | | The name length in bytes |
| 3 | `type` | yes | The address of `rcl_session_…`; null for a required row |
| 4 | `via` | yes | The row of the session that the setting `via` names; null if the setting is not given. Then a type that works through the target, such as `sudo`, works through the target of the sequence, or of the steps for an undeclared row |
| 5 | `profile` | yes | The name of the profile of the session, for a type whose contract names its profile with an argument, such as `ssh` |
| 6 | `profile_len` | yes | The profile length in bytes |
| 7 | `kernel` | yes | The key `kernel` of that profile, which the machine must report; null for none. After each try that gives a connection, the engine compares it with the kernel that the machine reports, and a difference fails the opening with `RCL5307`, which is never tried again |
| 8 | `kernel_len` | yes | The kernel length in bytes |

### `rcl_handler`

Name a handler of a sequence and its steps.

A step names a handler with a `notify` row whose `seq` is the table of the
handler. The loader looks for it in the sequences around the step, from the
innermost outward, up to the module or the entry scenario.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `name` | | The name of the handler, for the event `handler` |
| 1 | `name_len` | | The name length in bytes |
| 2 | `pos` | | The index of the position of the name in the declaration |
| 3 | `seq` | | The `rcl_seq` of its steps. No other handler has this table |

### `rcl_module`

Name a module or an operation that is a module, with its parameters and its sequence.

The generator writes one table for each pair of a module and a name, such
as the head of an invocation or the name of an operation of a manifest. Two
aliases of one module are two tables with the same `params` and `seq`.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `name` | | The name, the field `operation` of events |
| 1 | `name_len` | | The name length in bytes |
| 2 | `file` | | The file, the field `module` of events |
| 3 | `file_len` | | The file length in bytes |
| 4 | `params` | yes | The parameters, in the order of their declarations |
| 5 | `param_count` | yes | Their number |
| 6 | `seq` | | The steps, handlers and output of its scenario |
| 7 | `operation` | yes | 1 for an operation that is a module, 0 otherwise |
| 8 | `timeout` | yes | A function that gives the default deadline of such an operation, a duration; null for 10 minutes |
| 9 | `once` | yes | 1 for `once: session`: the connection of the session of an invocation keeps its output and `changed`, and a later invocation on the same connection gives them without running the sequence. Only an operation without parameters has it |
| 10 | `manages` | yes | The `rcl_manages` of such an operation, for the field `manages` of the event `started`; null for none |

### `rcl_manages`

Name the thing that an operation manages, the key `manages` of a manifest.

The runtime has this key for the operations of its contracts itself, so
only an operation that is a module has a table. The event shows the values
of the parameters as its field `args` does.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `kind` | | The kind, with the name of the package before a kind of a package |
| 1 | `kind_len` | | The kind length in bytes |
| 2 | `key` | yes | The parameters that name the thing: words, each the index of a parameter of the module, in the order of the key |
| 3 | `key_count` | yes | Their number; 0 for a thing that a machine has once |
| 4 | `part` | yes | 1 if other steps can manage the rest of the thing, 0 otherwise |

### `rcl_test`

Run one check of a test program.

The function evaluates the template and
expected value and compares them with `rcl_eq`. It returns a Boolean through
`out` or reports an evaluation error through the context. A test program
uses an array of these rows and a position table. Either pointer may be
null when its count is zero. It has no scenario table or argument binding.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `pos` | | Position index of the test keyword |
| 1 | `name` | | Test name as UTF-8 |
| 2 | `name_len` | | Test name length in bytes |
| 3 | `check` | | Expression function that returns the comparison |

### `rcl_tag`

Name a tag of a program with a UTF-8 constant.

The table of the program holds every symbol of the directives `@tags` and
`@unit.tags` once, in ascending order of the bytes, `always` and `never`
too. Another table names a tag by its index in it.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `name` | | The name |
| 1 | `name_len` | | The name length in bytes |

### `rcl_sel`

Hold the tags and the reads of one sequence, for `--tags` and `--skip-tags`.

A program with a tag has this table for every sequence, also for a hook and
a handler, because their reads count for the step that they follow. Before
the run the runtime marks the steps that the options leave out and makes a
copy of the sequences without them; a run without a selection has no copy
(design/runtime.md, section 13.25).

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `steps` | yes | One `rcl_sel_step` for each row of the steps of the sequence, in their order. Null only for a sequence without steps |
| 1 | `unit_tags` | yes | The indexes of the tags of `@unit.tags` of the file. Only the sequence of a scenario has them |
| 2 | `unit_tag_count` | yes | Their number |
| 3 | `output_reads` | yes | The `rcl_read` rows of the output of the sequence |
| 4 | `output_read_count` | yes | Their number |

The loader refuses this table in a program without tags, `steps` missing for
a sequence with steps, `unit_tags` outside of the sequence of a scenario, an
index that is not less than `tag_count`, tags on a row of the kind `value`
or `session`, tags of a program that are not in ascending order, `tags`
without `selection` or `selection` without `tags`, a module of `select` that
no step invokes, and a read that names no row of a sequence around its
place, a row without a slot, or a row of its own sequence that is not before
it.

### `rcl_sel_step`

Give the tags of a step and the names that its functions read.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `tags` | yes | The indexes of the tags of `@tags` before the step |
| 1 | `tag_count` | yes | Their number |
| 2 | `reads` | yes | The `rcl_read` rows of the functions of this row: arguments, `when`, `each` and the other keys, the settings of a session, the expression of a `value` |
| 3 | `read_count` | yes | Their number |
| 4 | `read_only` | yes | 1 if the argument `readOnly` of an operation that a dry run handles by its arguments (`planning: conditional`) is the constant `true`. This version of the runtime does not load it |

The reads of a hook, of the steps in a group or a case, and of a notified
handler stand in their own tables.

### `rcl_read`

Name a step or a value that a function reads.

A name counts once for each row that reads it, with the first place. The
name of a parameter, of an item of `each` or of the own result (`result`)
is not a read.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `step` | | The `rcl_step` that binds the name: a step with a name after `as`, or an entry of `values`, in a sequence around the place |
| 1 | `pos` | | The position index of the name in the expression |
| 2 | `output` | yes | 1 if a read of the row needs the output of the result: `output`, `items`, `iterations`, a result field of an operation, or the result as a whole. 0 for one that reads only `status`, `outcome`, `succeeded`, `failed`, `skipped`, `changed`, `attempts`, `duration` or `error`, and for a row of `values` |

### `rcl_field`

Name a field of a record with a UTF-8 constant.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `ptr` | | The bytes of the field name |
| 1 | `len` | | The name length in bytes |

### `rcl_record`

Describe a record type with a name, field array and field names that live for the whole program.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `name` | | The UTF-8 name of the type |
| 1 | `name_len` | | The name length in bytes |
| 2 | `fields` | | The array of `rcl_field` in declaration order. May be null for an empty record |
| 3 | `count` | | The number of fields and of values passed to `rcl_rec_new` |

### `rcl_type`

Describe the type of a parameter or a nested value without parsing its display text.

The `type_kinds` map in `abi.json` supplies the tags. A scalar uses its
tag alone. A list, map or nullable type points to the type of its element,
value or non-null form. A record points to its name table and the rules
for each field. All descriptions form a finite, acyclic graph.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `kind` | | Type tag from the pack |
| 1 | `inner` | yes | Child `rcl_type` for list, map and nullable types |
| 2 | `record` | yes | Pointer to `rcl_record` for records |
| 3 | `members` | yes | One `rcl_member` per record field in declaration order |

### `rcl_member`

Bind a record field according to its checked type, presence rule and constant default.

A default is data in the [typed value notation](https://github.com/rnclang/rnclang/blob/master/spec/values.md).
An absent pointer means no default. An explicit null in the file blocks
the default. An optional field cannot have a default.

A value outside the limits does not fit where data is decoded or bound
(values.md, section 12.3): `json.decode`, `yaml.decode`, `bind` and the
argument file report `RCL6103` with its place. `rcl_is_type` and
`rcl_narrow` do not look at the limits.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `ty` | | Pointer to the field's `rcl_type` |
| 1 | `optional` | | One for an optional field, zero otherwise |
| 2 | `default_value` | yes | Constant UTF-8 data for the field default |
| 3 | `default_len` | yes | Default length in bytes |
| 4 | `minimum` | yes | Pointer to a constant `i64`: the least value of an `int`, or of a `duration` in nanoseconds. Null for no limit, because zero is a limit too |
| 5 | `maximum` | yes | Pointer to the greatest value, in the same form |

### `rcl_binding`

Initialize one slot of a template from a generated expression.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `slot` | | Index of the parameter or local in the frame |
| 1 | `init` | | Expression function for a default, a value or a section |
| 2 | `reads` | yes | The defaults that a default reads, as indexes of rows of the same array |
| 3 | `read_count` | yes | Their number |

### `rcl_template`

Describe the frame and functions of a template independently of its caller.

The caller evaluates the supplied arguments in source order. It passes
one value per parameter in declaration order, using Missing for each
omitted argument. An explicit null is a supplied argument. With no
parameters, `args` can be null. The call site is the position of `render`
or a negative number for the implicit call in a test.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `param_count` | | The first slots of the frame hold this many arguments |
| 1 | `slots` | | The total number of parameters, values and sections |
| 2 | `bindings` | yes | Array of `rcl_binding`: the defaults in the order of their declaration, then the locals in dependency order. An omitted parameter gets its default after the omitted parameters that the default reads |
| 3 | `binding_count` | yes | The number of initializers |
| 4 | `body` | | Expression function for the result |

### `rcl_fragment`

Describe one list insertion in a formatted block or external template.

The caller supplies `count` values in source order. The fragment rows are
ordered by index. Each names a list of strings and optionally consumes
the next slot as its separator. All other slots contribute scalar text.
A missing separator means one line feed. A section evaluates its separator
once after its texts. Only a direct insertion of that section supplies it
to the block. The arrays may be null when their counts are zero.

| Word | Field | Optional | Meaning |
|---|---|---|---|
| 0 | `index` | | Index of the list in the array of values |
| 1 | `indent` | | Pointer to the indentation after removing the margin |
| 2 | `indent_len` | | Number of bytes of indentation |
| 3 | `line_feed` | | One if the fragment line ends with a line feed |
| 4 | `separator` | | One if a separator string follows the list in the array |

## Regenerating the ABI contract

Run `cargo xtask abi-doc` after changing this reference or an export.
The command builds a fresh pack and checks the signatures, operation
arguments, result fields and table layouts before it updates
[abi-reference.md](abi-reference.md). Keep a description in each function and operation
row and a short paragraph under each table heading. The generator preserves
the order of the groups and uses the field order, step kinds, type tags,
results and slots of the frame of a step in the pack.

Use `cargo xtask abi-doc --check` to report drift without editing the
page. `cargo xtask abi-test` does the same check for its target.

## Tests

`cargo test` checks that every field of a table is a word, and drives the
engine through a table with functions of C linkage. `cargo xtask abi-test
[--target <triple>]` builds the pack of the target (docs/pack.md) and checks
that its `abi.json` lists the functions of the section "Exported functions"
with the same types, the operations of "Symbols of operations" with the same
names, arguments and result fields, and the tables above with the same
fields in the same order and the same marks, the results without an
operation and the slots of the frame of a step, and nothing else. An operation
in `abi.json` has the keys `symbol`, `name`, `args` and `result` and no
other, and its `result` starts with the common fields and `output`.

With `--variant test`, the task builds the test pack, which has the same
interface, and also runs the run cases of `crates/rcl-rt-pack/tests/world.ll`
on the scripted host (docs/pack.md, section "The variant `test`").

Every function of `abi.json` must be named by one of the modules in
`crates/rcl-rt-pack/tests`, or the task fails. It links
`crates/rcl-rt-pack/tests/record.ll` to check record binding from
YAML and JSON, including a list, a field default, null and an optional field.
It links `crates/rcl-rt-pack/tests/suite.ll` to check empty, passing and
failing test programs, including an evaluation error followed by a mismatch.
It links `crates/rcl-rt-pack/tests/functions.ll`, a test program that calls
each standard function once with arguments decoded from JSON and compares
the result with an expected JSON document.
Then it links `crates/rcl-rt-pack/tests/abi.ll`, a scenario written by hand
that calls the other functions, against the pack, as `runcil build` and
`runcil run` will: the triple and the data layout of the pack and its
`abi.ll` come first. The module passes a map as `env` and a joined list as
`cmd` of `exec`, and the program prints the variable and the words. The
task links in both link modes, `merged` and `objects` (docs/pack.md). It
also links `crates/rcl-rt-pack/tests/message.ll`, which uses `message` and
not `exec`, and fails if that program holds a symbol of `exec`
(`rcl_op_exec` or an item of `rcl_rt::op::exec`), or if the program of
`abi.ll` holds none. It gives `library.ll` the digest of another layout too
(docs/pack.md, section "Files") and fails if a link mode accepts it. Only
the program of `crates/rcl-rt-pack/tests/ssh.ll` opens an ssh session, so
the task also fails if another one holds the ssh client: 16 KiB or more of
functions named after the crates `russh` and `tokio`. The https client is in
every program, because `--otlp` sends any run to a collector. The size of a
function is the distance to the next symbol. A program without the client
can show a few such names in a few hundred bytes: functions with the same
code are merged, such as two instances of a generic of the standard library,
and the one that stays can have the name of a copy in the client. The task
fails too if the program of `ssh.ll` holds less than 16 KiB of the client.
The module `ssh.ll` has an `ssh` session and a `sudo` session
through it, and its program must not have more than 4.2 MB when it is
linked as runcil links a program, with `--strip-all` for ELF and `-S -x`
for Mach-O (design/runtime.md, section 10). The task runs that program only
with `--help`, which loads its tables. The module `library.ll` is one for a
library, with a `main` that calls it as a host does, so every target runs it
as a program. The task also links shared libraries of `library.ll` and of
`inventory.ll`, the only test of a pack for glibc. Each must export its one function, and
the first may hold neither the reader of inventories nor the code with which a
program forbids core dumps and waits for signals. Then `library.c`, compiled
with the header of library.md, loads both and checks the events, the results,
`cancel`, runs at the same time, and that its process stays as it was. No run
may write a record. For musl the host is compiled with `musl-gcc`. If the machine can run the programs,
it runs the program of `net.ll` against a server that it starts on
127.0.0.1, and each program of `abi.ll` with a list of command lines, compares
the exit status and
the output, and checks that the two modes print the same. Without
`--target` the target is the one of the machine (musl on Linux). CI runs it
for the six targets.
