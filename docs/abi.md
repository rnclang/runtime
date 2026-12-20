# The C interface, version 1

This is the interface between a module that `runcil build` generates and the
runtime. It belongs to this implementation; design/architecture.md, section
5, of the specification repository gives its rules. The code is in
`crates/rcl-rt/src/abi/`.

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
  a value or 1 for an error. The error is stored in the context, and the
  module returns the status at once.
- Strings are UTF-8 with a length. A string of the module is a constant that
  lives for the whole program.
- Tables have fields of pointer size only. A string in a table is two
  fields: its pointer and its length.

## Functions of the module

A module defines one function for each expression: a guard, a description,
an argument, an output, a default, an entry of `values`.

```text
i32 thunk(ptr ctx, ptr frame, ptr out)
```

It returns 0 with its value in `out`, 1 for an error that a runtime function
stored in `ctx`, or 2 for Unknown in a dry run. It reads variables with
`rcl_frame_get` and never writes to a frame.

`main` of the module calls `rcl_abi_1` and then `rcl_run`.

## Exported functions

| Function | Meaning |
|---|---|
| `void rcl_abi_1()` | The number of the interface. A module for another number does not link |
| `i32 rcl_run(i32 argc, ptr argv, ptr program)` | Binds the command line of the program to its parameters, runs the entry scenario on the local machine with progress on standard error, writes the output as JSON on standard output, and gives the exit status: 0, 1 or 2 |
| `void rcl_v_null(ptr out)` | Writes null |
| `void rcl_v_bool(i32 b, ptr out)` | Writes `false` for 0 and `true` for any other number |
| `void rcl_v_int(i64 n, ptr out)` | Writes an int |
| `void rcl_v_str(ptr bytes, i64 len, ptr out)` | Writes a string that points to a constant of the module and copies nothing |
| `void rcl_v_copy(ptr src, ptr out)` | Writes a copy of a value |
| `void rcl_v_drop(ptr v)` | Drops a value and leaves Missing |
| `void rcl_list_new(ptr items, i64 count, ptr out)` | Writes a list of copies of `count` values |
| `ptr rcl_frame_get(ptr frame, i64 depth, i64 slot)` | The variable at a depth and a slot. Depth 0 is the frame of the entry scenario. The pointer is only read |
| `i32 rcl_v_truth(ptr v)` | 1 for `true`, 0 otherwise, for the branches of `and`, `or` and `if` |
| `void rcl_eq(ptr a, ptr b, ptr out)` | `a == b` |
| `void rcl_ne(ptr a, ptr b, ptr out)` | `a != b` |
| `void rcl_not(ptr a, ptr out)` | `not a` |
| `i32 rcl_int_add(ptr ctx, i32 pos, ptr a, ptr b, ptr out)` | `a + b` for ints. An overflow is `RCL4001` at `pos` |
| `void rcl_str_concat(ptr a, ptr b, ptr out)` | `a + b` for strings |
| `i32 rcl_str_build(ptr ctx, i32 pos, ptr parts, i64 count, ptr out)` | A string with insertions: the text forms of the parts, joined |
| `void rcl_rec_get(ptr rec, i64 index, ptr out)` | The field at an index of a record, such as the result of a step. An absent field is Missing |

## Symbols of operations

A step names its operation by the address of a symbol. The link keeps only
the operations that a program uses.

| Symbol | Operation |
|---|---|
| `rcl_op_message` | `message` |
| `rcl_op_exec` | `exec` |

## Tables

All fields are words: a pointer or an unsigned integer of pointer size.
`str` below stands for two words, the pointer and the length. A pointer to a
function may be null where the table says so.

`rcl_position`, 4 words: `str file`, `line`, `column`.

`rcl_arg`, 4 words: `str name` (the name of the argument in the contract),
`pos` (the index of the position of the value), `thunk`.

`rcl_step`, 9 words:

| Word | Field | An entry of `values` | An invocation |
|---|---|---|---|
| 0 | `kind` | 0 | 1 |
| 1 | `op` | null | The address of `rcl_op_…` |
| 2 | `pos` | The position of the entry | The position of the head |
| 3 | `slot` | The slot of the value | The slot of the result plus 1, or 0 |
| 4 | `guard` | null | The guard, or null |
| 5 | `description` | null | The description, or null |
| 6 | `args` | null | The arguments, in the order of the source |
| 7 | `arg_count` | 0 | Their number |
| 8 | `expr` | The expression | The output, or null |

`rcl_param`, 13 words: `str name`, `str option` (without `--`), `str type`
(as the source writes it, such as `list[string]`), `str default` (as the
source writes it; null for a required parameter), `str doc` (null for none),
`primary` (0 or 1), `slot`, `default` (the function of the default; null for
a required parameter).

`rcl_program`, 8 words: `positions`, `position_count`, `params`,
`param_count`, `slots` (of the frame of the entry scenario), `steps`,
`step_count`, `output` (null for none).

A position index is an index into `positions`.

## Tests

`cargo test` checks that every field of a table is a word, and drives the
engine through a table with functions of C linkage. `cargo xtask abi-test
[--target <triple>]` builds the pack of the target (docs/pack.md) and checks
that its `abi.json` lists the functions of the table "Exported functions"
with the same types, and no other. Then it links
`crates/rcl-rt-pack/tests/abi.ll`, a module written by hand that calls every
function above, against the pack, as `runcil build` will: the triple and
the data layout of the pack and its `abi.ll` come first. If the machine can
run the program, it runs it with five command lines and compares the exit
status and the output. Without `--target` the target is the one of the
machine (musl on Linux). CI runs it for the four targets.
