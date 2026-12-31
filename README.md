<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/runcil-reverse.png">
    <img alt="Runcil" width="216" src=".github/assets/runcil.png">
  </picture>
</p>

<h1 align="center">Runcil runtime</h1>
<p align="center">The engine inside every Runcil program.</p>

<p align="center">
  <img alt="Runi checks two stacked servers, each with three gold lights." width="256" src=".github/assets/runi-verify.png">
</p>

<p align="center">
  <a href="#what-it-can-do"><strong>What&nbsp;it&nbsp;can&nbsp;do</strong></a>&nbsp;·
  <a href="https://github.com/rnclang/runcil#install"><strong>Install&nbsp;Runcil</strong></a>&nbsp;·
  <a href="https://github.com/rnclang/rnclang#the-language-in-short"><strong>Language&nbsp;tour</strong></a>&nbsp;·
  <a href="#documentation"><strong>Docs</strong></a>
</p>

You describe the state of a machine in [Runcil](https://github.com/rnclang/rnclang).
The [`runcil`](https://github.com/rnclang/runcil) command compiles the
scenario and links this runtime into the result. You get one native program
for Linux or macOS. The machine that runs it needs no Runcil, no Python and
no agent.

This scenario publishes a release of a small site:

```rcl
## Publishes a release of a small site.

## The release to publish, such as 1.4.0.
param release: string

## The directory of the site.
param root: string = "site"

handler announce:
    message "The site now serves $release"

directory "$root/releases/$release"

file "$root/releases/$release/index.html":
    content: "<h1>Release $release</h1>\n"

link "$root/current":
    to: "releases/$release"
    notify: announce
```

The first run does the work. The second one compares, finds nothing to do,
and the handler stays quiet:

```console
$ runcil build -o publish release.rcl

$ ./publish --release 1.4.0
The site now serves 1.4.0
Success: 1 ok, 3 changed, 0 skipped, 0 failed in 0.0s

$ ./publish --release 1.4.0
Success: 3 ok, 0 changed, 0 skipped, 0 failed in 0.0s
```

## What it can do

The runtime has 26 operations. Each one works on the local machine, through
`sudo` and over SSH, where that makes sense.

| Area | Operations |
|---|---|
| Files | `file`, `directory`, `link`, `fs.read`, `fs.bytes`, `fs.stream`, `fs.stat`, `fs.list` |
| Programs | `exec`, `probe` |
| HTTP | `http.get`, `http.post`, `http.put`, `http.patch`, `http.delete`, `http.check` |
| Network | `net.check`, `net.download`, `net.upload` |
| People | `message`, `prompt`, `prompt.secret` |
| The rest | `random.string`, `sleep`, `fail`, `reboot` |

Packages, services, users, Git, cron, databases and more come from the
[standard library](https://github.com/rnclang/rnclang/tree/master/std). It is
written in Runcil on top of these operations, so it grows without changes to
the runtime.

### A dry run

`--dry-run` goes through the scenario and leaves the changes out. Here it
looks at the next release while 1.4.0 is online:

```console
$ ./publish --release 1.5.0 --dry-run
planned release.rcl:12:1 directory on local (changed: true)
planned release.rcl:14:1 file on local (changed: true)
  --- /dev/null
  +++ site/releases/1.5.0/index.html
  @@ -0,0 +1 @@
  +<h1>Release 1.5.0</h1>
planned release.rcl:17:1 link on local (changed: unknown)
unknown release.rcl:9:9 handler announce: may run
Dry run: 3 operations planned, 1 step unknown
Success: 0 ok, 0 changed, 0 skipped, 0 failed, 3 planned, 1 unknown in 0.0s
```

The dry run sees that the link exists, but not where it points. So it says
that the change is unknown and that the handler may run. The output of a
command that was left out is unknown in the same way, and so is every value
that depends on it. A command with `readOnly: true` runs in a dry run too,
because its author says that it only reads.

### Files

`file` writes only what differs: the content, the owner or the mode. It can
check the new content with a program and keep a copy of the old file. The new
file takes the place of the old one in one step, so a failure leaves the old
one intact.

```rcl
param port: int = 8080

file "/etc/app/app.conf":
    content: "port = $port\n"
    owner: "root"
    mode: 0o640
    validate: ["app", "--check-config"]
    backup: "/etc/app/app.conf.old"
```

Content can be text, bytes or a stream. A stream copies a large file without
loading it into memory.

### Requests and downloads

The HTTP client is a part of the program, so the machine needs no `curl`.
`net.download` skips the request if the file already has the digest.

```rcl
param release: string
param digest: string
secret token: string

net.download "https://releases.example.com/app-$release.tar.gz":
    to: "/var/cache/app-$release.tar.gz"
    sha256: digest

http.post "https://api.example.com/deploys":
    headers:
        Authorization: "Bearer $token"
    body: json({app: "shop", release: release})
    expect: 201

http.check "https://shop.example.com/health":
    policy:
        attempts: 10
        delay: 3s
```

A step can have a number of tries, a delay and a deadline. The runtime knows
which operations are safe to repeat. If the connection breaks and nobody can
tell whether a `POST` arrived, it does not send the request again.

### Other machines

A session is a connection, and sessions can stand on each other. Here `root`
works through `sudo` on a server behind a bastion:

```rcl
sessions:
    gate: ssh:
        host: "bastion.example.com"
        user: "deploy"
        agent: true
    web: ssh:
        host: "10.0.0.11"
        user: "deploy"
        agent: true
        via: gate
    root: sudo via: web

web.exec.read ["uptime"] as load

root.file "/etc/motd":
    content: "Managed by Runcil\n"
```

The server needs SSH and a POSIX shell with the usual tools. The runtime
checks the key of every host. After a lost connection it connects again.
`reboot` restarts a remote machine, waits until it is back and opens the
sessions again.

### Many machines

A program can take its hosts from an inventory file. This one updates two
servers at a time:

```rcl
param servers: Inventory

group "Update $(server.name)":
    each: server in servers.hosts
    concurrency: 2

    sessions:
        web: ssh:
            host: server.address ?? server.name
            user: "deploy"
            agent: true

    steps:
        web.exec ["deploy"]
```

To run it for the group `web` without one of its hosts:

```sh
./update --inventory hosts.yaml --limit 'web,!web03'
```

`maxFailures` says when to stop. `on failure` and `always` hold the steps for
recovery and cleanup, and tags select a part of a scenario.

### Templates and values

Templates have typed parameters, sections and tests of their own:

```rcl
type Site:
    name: string
    port: int

param sites: list[Site]

template upstreams:
    param sites: list[Site]

    section servers:
        each: site in sites
        text: "server $(site.name):$(site.port);"

    text: f|
        upstream app {
            $[servers]
        }

test "one line for each site":
    template: upstreams
    input: sites: [{name: "a", port: 1}]
    expect: f|
        upstream app {
            server a:1;
        }

file "/etc/nginx/conf.d/upstream.conf":
    content: render(upstreams, sites)
```

Expressions work with text, regular expressions, lists, maps, records, bytes,
durations and dates. There are functions for JSON, YAML, Base64, SHA-256 and
version numbers. Arithmetic reports an overflow instead of wrapping around.

### A command line for free

Parameters become options, with types, defaults and help from the comments:

```console
$ ./publish --help
Usage: ./publish [options]

Parameters:
  --release <string>  (required)
      The release to publish, such as 1.4.0.
  --root <string>  (default: "site")
      The directory of the site.
...
```

Nested values come from a YAML or JSON file. A secret is never an option,
because every user of the machine could read it there. It comes from the
environment, a file or a question on the terminal.

### Records and events

A run writes a record: who started the program, with which arguments, what it
changed and how it ended. A dry run writes none, and `--no-history` turns the
record off. `--events json` reports the steps as JSON lines
while they run. `--otlp` sends the run to an OpenTelemetry collector as spans
and log records. [Options and records](docs/program.md) has the details.

### Inside your application

`runcil` can also build a scenario as a
[shared library](https://github.com/rnclang/rnclang/blob/master/spec/library.md)
with a small C interface. A host application starts a run, receives its
events, cancels it and reads the result. This interface is experimental.

## Documentation

| Page | For |
|---|---|
| [Language tour](https://github.com/rnclang/rnclang#the-language-in-short), [operations](https://github.com/rnclang/rnclang/blob/master/spec/operations.md), [sessions](https://github.com/rnclang/rnclang/blob/master/spec/sessions.md), [network](https://github.com/rnclang/rnclang/blob/master/spec/network.md) | Writing scenarios |
| [Options and records](docs/program.md) | Running a built program |
| [How the compiler uses the runtime](docs/compiler.md) | The parts of the runtime and how they reach a program |
| [Packs](docs/pack.md) | The prepared runtime of each target |
| [The C interface](docs/abi.md), [ABI reference](docs/abi-reference.md) | Generating code that calls the runtime |
| [Testing](docs/testing.md), [Contributing](CONTRIBUTING.md) | Working on this repository |

**Status:** on the way to release 0.1. The interface between the compiler and
the runtime can still change.

Runcil has three core repositories:
[the language](https://github.com/rnclang/rnclang),
[the CLI and compiler](https://github.com/rnclang/runcil) and this runtime.
