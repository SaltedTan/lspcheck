# Server profiles

A profile is a TOML file you can reuse across runs. It can start the server, supply a small project
and set the options an editor would normally send. Inspect profiles before running them. They can
execute programs and copy files into [transcripts](running-checks.md#reports-and-transcripts).

## Use an example

Choose a server from the [profile catalogue](../examples/profiles/README.md) and install the tools
listed for it. You can save just the TOML file. The examples include their own project files.

**Development build.** Run `lspcheck profile list` to see the examples included in your binary.
Use the exact name without `.toml`. For example, `lspcheck profile show gopls` prints the Go
profile to stdout. Both commands work offline without starting or installing a server.
To save the example, use `lspcheck profile show gopls > gopls.toml` in an empty directory.
Shell redirection can overwrite an existing file. If your shell changes the output encoding,
save the file as UTF-8.

With `gopls` and `go` on your `PATH` and [gopls.toml](../examples/profiles/gopls.toml) in your
current directory, run K1 to ask about Go code, then repeat it against another build.

```sh
lspcheck --profile gopls.toml --only K1
lspcheck --profile gopls.toml --only K1 -- ./gopls serve
```

The command after `--` replaces the profile's command. Both runs use the same project and settings.
Remove `--only K1` to run all the default checks. The [documents scenario](running-checks.md#documents)
still uses lspcheck's own plain-text files.

## Write a profile

Save the following as `go.toml` to try it with `lspcheck --profile go.toml --only K1`.
Start with the sections you need. If you supply `[document]`, include both `path` and `language_id`.
Every `allow.skip` entry needs an `id` and a `reason`.

```toml
[server]
command = ["gopls", "serve"]   # used when no command follows `--`
startup_timeout = "30s"        # like --startup-timeout
request_timeout = "10s"        # like --timeout
exit_timeout = "5s"            # like --exit-timeout

[workspace]                    # each scenario's fresh temporary workspace gets these files
# path = "fixtures/go"         # optional directory to copy before writing the inline files

[workspace.files]
"go.mod" = "module example\n\ngo 1.22\n"
"main.go" = """
package main

func greet() string { return "hello" }

func main() {
    println(greet())
}
"""

[client]
initialization_options = { gofumpt = true }            # initializeParams.initializationOptions
configuration = { gopls = { staticcheck = false } }    # answers to workspace/configuration
remove_capabilities = ["textDocument.moniker"]         # dot-separated paths removed from client capabilities first

[client.capabilities]          # merged over lspcheck's client capabilities in every initialize
textDocument.completion.completionItem.snippetSupport = true
window.workDoneProgress = false

[allow]
# descendants = ["gopls-helper"]  # process names allowed to outlive exit (L9)
# skip = [{ id = "L7", reason = "exits 0 by design, see issue 12" }]

[document]                     # what K1 opens and asks about
path = "main.go"               # a file the workspace above provides, `/`-separated
language_id = "go"             # its didOpen languageId
positions = ["3:6", "6:13"]    # optional, at most 5: LINE:COLUMN from 1, COLUMN in characters (code points)
```

## Field reference

### Server command and timeouts

Use `[server].command` to specify the executable and arguments as separate strings. A command after
`--` overrides it. With neither, lspcheck stops with a usage error. A bare name is looked up on
`PATH`. A path in the profile, such as `bin/server`, is relative to the profile's directory.
A path after `--` is relative to the directory where you start lspcheck.

Command-line flags override profile values. Profile durations use strings such as `"500ms"`,
`"30s"`, `"2m"` and `"1h"`. The corresponding flags take whole seconds.

| Key in `[server]` | Flag | Default | What it controls |
| --- | --- | --- | --- |
| `startup_timeout` | `--startup-timeout` | 30 s | Initialisation and R3's probe after opening a large document |
| `request_timeout` | `--timeout` | 10 s | Other requests |
| `exit_timeout` | `--exit-timeout` | 5 s | Waiting for the server to exit |

L6 and L7 can wait up to twice the exit timeout if the server writes or asks something after
`exit`. They wait for a full quiet timeout with no replies owed before reporting failure.
`--only`, `--strict`, `--json`, `--transcripts` and the size limits are command-line only.

### Workspace files

Each scenario starts with a new workspace. `[workspace].path` names a directory to copy, relative
to the profile. The directory and its contents must be regular files and directories. lspcheck
rejects symbolic links, including a link to the root directory itself.

- `[workspace.files]` adds inline files after the copy. Missing directories are created. An exact name
  match replaces even a read-only file and uses default file creation permissions.
- Use relative paths with `/` between components. Absolute paths, empty components, `.`, `..`,
  backslashes, control characters, `: < > " | ? *`, trailing dots or spaces and Windows device names
  (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, even with extensions) are invalid.
- Match ASCII case across all paths. For example, `src/A.json` and `SRC/b.json` conflict, as do
  `A.json` and `a.json`. The error names both paths.
- Leave these top-level names free in any ASCII case. lspcheck writes `doc.txt`, `crlf.txt`,
  `lspcheck-utf8.txt`, `lspcheck-large.txt` and `lspcheck-k1.txt`. It also asks about `missing.txt`,
  which must stay absent.

### Client settings

In `[client]`, use the field that matches how your server reads settings.

- `initialization_options` is sent in every `initialize`, including L3's second one. See the
  [TOML-to-JSON conversion rules](design.md#profiles-optional-toml).
- `configuration` supplies answers to `workspace/configuration`. Each item's `section` is a
  dot-separated path into this table. In the example, `gopls.staticcheck` gives `false`. An unknown
  path gives `null`, and an item without a section gets the whole table. lspcheck also sends
  this table once in `workspace/didChangeConfiguration` right after `initialized`.

### Client capabilities

To test without an optional client feature, list its dot-separated path in `[client].remove_capabilities`.
An empty path, an empty part or a capability lspcheck never sends is a usage error. Removing
the last key of an object leaves the object empty.

On each `initialize`, lspcheck applies removals first, then merges `[client.capabilities]` into
its defaults using the same TOML conversion rules. Objects merge key by key. Arrays and scalars
replace the defaults. If a path appears in both settings, the profile's new value wins.

Even for removals alone, lspcheck validates the result against the LSP 3.17 `ClientCapabilities`
type. An invalid value names the key and affected scenarios. Unknown keys are sent with a warning
on stderr. A few settings affect what lspcheck can test.

- `textDocument.synchronization.dynamicRegistration = true` is rejected because lspcheck
  doesn't follow sync registrations.
- `general.positionEncodings` accepts only `utf-8`, `utf-16` and `utf-32`. L2 checks the server's
  choice against the offer in each scenario's first `initialize` and names the offer. An empty
  or absent list permits only UTF-16.
- If `workspace.workspaceFolders` is false or absent, lspcheck omits the `workspaceFolders`
  parameter. The `rootUri` still names the workspace.

### Allowed processes and skipped checks

List permitted leftover process names in `[allow].descendants` as L9 reports them. L9 lists allowed
survivors in the `PASS` detail. On Linux use the kernel's command name (at most 15 bytes). On Windows use
the file name including the extension, such as `helper.exe`. ASCII letters match regardless of case. A check in
`skip` reports `SKIP` with the reason given, and doesn't affect the exit status. The
[design reference](design.md#profiles-optional-toml) explains when skipped checks let a scenario be omitted.

### Document and positions

In `[document]`, choose the file K1 opens at version 1 with the given `language_id`. Specify up to five
`positions` as one-based `LINE:COLUMN` pairs. Count columns in Unicode code points. For the Go example,
`3:6` and `6:13` both point to the first letter of `greet`. K1 converts each position to the encoding
the server chose.

`path` must name a UTF-8 file supplied by `[workspace]` (from `path` or `files`). Each position must be
on a line the file has, at most one column past the line's last character. Without `positions`, K1
[chooses positions from the document's text](design.md#capabilities-and-robustness).
See the [mutation reference](source-mutations.md#profile-schema) for mutation seed selection.

### Mutation and recovery

`[mutation]` configures [seeded source mutation](source-mutations.md#profile-schema). The section is
validated with the rest of the profile and used only with the experimental `--mutate` option.
The [one-case example](running-checks.md#source-mutation) shows how to set the seed and case count.
Alongside M1 to M3, D1, D2, D6 and K1 judge what the server says about the mutated texts. Their
details name the scenario and case. Configure `[mutation.recovery]` using the
[recovery rules](source-mutations.md#recovery) and [profile schema](source-mutations.md#profile-schema).
See the [mutation reference](source-mutations.md#verdict-rules) for verdicts and
[implementation status](source-mutations.md) for what is implemented so far, including the
[written-bytes bound on automatic answers](source-mutations.md#bounds). The JSON `mutation.stopped`
field records why the scenario stopped early, including initialization and seed-file errors, and
`mutation.messages` counts the Error and Warning messages the server showed or logged during the cases, with the
first three, [never a verdict](source-mutations.md#reports-transcripts-and-reproduction). A `run_timeout`
that leaves less than a minute in which cases can start is [warned of](source-mutations.md#bounds) on stderr.
An observed request timeout still fails M2 if the server exits later in the same batch.
Reply windows interrupted by an unfinished client write are `ERROR`.

### Profile errors

The profile is read and checked before any server starts. An unknown section or key, a value of the wrong
type, a bad duration, a missing fixture, a symbolic link in it, an unsafe file name, an unknown check id, or a
`[document]` whose file, language id or positions don't fit is a usage error (exit status 2) naming the file and
the key, with TOML's line and column where it has them.

## Reports and transcripts

The terminal's first line names the profile. The JSON report stores its path in `"profile"` (`null` without
one). Transcripts record the profile's files, including binary contents, directories (including empty ones), and
settings, so `lspcheck replay` recreates the workspace and answers `workspace/configuration` the same way. On Unix,
transcripts also record and restore file read, write and execute permissions, so fixture helpers remain executable.
