# Options and records of a program

A program that `runcil build` makes has the options of its scenario and those
of the runtime. `--help` lists them all, and `--version` prints the name of
the program and the version of the runtime. Neither binds an argument or runs
a step. The specification has the full rules in
[tool.md](https://github.com/rnclang/rnclang/blob/master/spec/tool.md#the-command-line-of-a-scenario).

## Arguments

Repeat an option to give a list or a map of scalars. For example,
`--label env=prod --label tier=web` sets two keys of a `map[string]`. The
first `=` separates the key from the value, and a repeated key is an error.

`--args-file` reads the arguments from a YAML file, or from JSON if the name
ends in `.json`. Use it for nested collections, records, bytes and `any`. An
option replaces the entire value from the file.

A parameter of the type `Inventory` takes its hosts from `--inventory`, a file
in YAML or JSON, or `-` for YAML on standard input. `--limit` selects hosts by
the names of hosts and groups, as in `--limit 'web,!web03'`. See
[inventory.md](https://github.com/rnclang/rnclang/blob/master/spec/inventory.md).

## Progress and events

The program reports its progress on standard error and writes the output of
the scenario to standard output. Without a terminal, the progress shows one
line each minute for a step that still runs.

With `--events json` the program writes the event stream in place of the
progress, one JSON object on each line. The event `finished` of a step has its
result. To see which steps reported a change, look for `result.changed`. A
file step reports a change when it creates or removes the file, writes other
content, or sets another owner or mode. A scenario can decide it with
`policy.changedWhen`. See
[events.md](https://github.com/rnclang/rnclang/blob/master/spec/events.md).

## The record of a run

A run writes a file of JSON lines that says who ran the program with which
arguments, what it changed and how it ended. It goes into
`~/.local/state/runcil/history`. For root it is `/var/lib/runcil/history` on
Linux and `/var/db/runcil/history` on macOS.

A dry run writes no record. If the program cannot write the record, it prints
a warning and goes on.

| To | Use |
|---|---|
| Choose another directory | `--history <path>` or `RUNCIL_HISTORY=<path>` |
| Write no record | `--no-history` or `RUNCIL_HISTORY=off` |

Set the variable to `off` in a test that starts programs. The rules are in
[tool.md](https://github.com/rnclang/rnclang/blob/master/spec/tool.md#the-record-of-a-run).

## OpenTelemetry

With `--otlp` the program also sends the run to a collector, as spans and log
records over HTTP. The variables `OTEL_EXPORTER_OTLP_...` name the collector.
See [otlp.md](https://github.com/rnclang/rnclang/blob/master/spec/otlp.md).
