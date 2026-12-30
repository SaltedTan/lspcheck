# Example profiles

Choose a profile and install the tools in its row. Save the **raw TOML file** in your current
directory. Each [profile](../../docs/profiles.md) includes a tiny project and positions on real
identifiers, so [K1](../../docs/design.md#capabilities-and-robustness) can ask about code the
server understands. For example, after saving `gopls.toml`, run `lspcheck --profile gopls.toml --only K1`.

With the [development build](../../CHANGELOG.md#unreleased), use `lspcheck profile list` to
find a bundled example and `lspcheck profile show gopls` to inspect its TOML offline.
See [how to save a profile](../../docs/profiles.md#use-an-example).

| Profile | Server | Needs on `PATH` |
|---|---|---|
| [gopls.toml](gopls.toml) | `gopls serve` | `gopls`, `go` |
| [rust-analyzer.toml](rust-analyzer.toml) | `rust-analyzer` | `rust-analyzer`, `cargo` |
| [lua-language-server.toml](lua-language-server.toml) | `lua-language-server` | `lua-language-server` |
| [basedpyright.toml](basedpyright.toml) | `basedpyright-langserver --stdio` | `basedpyright-langserver` |
| [clangd.toml](clangd.toml) | `clangd` | `clangd` |
| [typescript-language-server.toml](typescript-language-server.toml) | `typescript-language-server --stdio` | `typescript-language-server`, with the `typescript` package installed beside it |
| [bash-language-server.toml](bash-language-server.toml) | `bash-language-server start` | `bash-language-server` |
| [yaml-language-server.toml](yaml-language-server.toml) | `yaml-language-server --stdio` | `yaml-language-server` |
| [vscode-json-language-server.toml](vscode-json-language-server.toml) | `vscode-json-language-server --stdio` | `vscode-json-language-server` (from `vscode-langservers-extracted`) |
| [marksman.toml](marksman.toml) | `marksman server` | `marksman` |
| [ruff.toml](ruff.toml) | `ruff server` | `ruff` |
| [texlab.toml](texlab.toml) | `texlab` | `texlab` |
| [zls.toml](zls.toml) | `zls` | `zls` |
| [jedi-language-server.toml](jedi-language-server.toml) | `jedi-language-server` | `jedi-language-server` |
| [pylsp.toml](pylsp.toml) | `pylsp` | `pylsp` (from `python-lsp-server`) |
| [terraform-ls.toml](terraform-ls.toml) | `terraform-ls serve` | `terraform-ls` |
| [lemminx.toml](lemminx.toml) | `lemminx` | `lemminx` (the native binary, such as `lemminx-linux-x86_64`, under that name) |
| [taplo.toml](taplo.toml) | `taplo lsp stdio` | `taplo` (built with its `lsp` feature, as `taplo-cli` is) |
| [virgil-lsp.toml](virgil-lsp.toml) | `virgil-lsp --stdio` | `virgil-lsp` from the [release archive](https://github.com/SaltedTan/virgil-language-server/releases), with its worker and `virgil/` directory beside the executable |

Checked on 2026-11-10 with jedi-language-server 0.47.0, python-lsp-server 1.15.0, terraform-ls 0.39.1,
lemminx 0.11 (native binary) and taplo 0.10.0. Verdicts were stable across repeated runs except for taplo:
at end of input it sometimes exits between writing a frame's header and its body. This is a race in the server,
so its framing verdict can vary between runs.

From the root of a clone of this repository, use the profile's path. The second command
overrides the profile's server command to test a particular binary.

```sh
lspcheck --profile examples/profiles/gopls.toml --only K1
lspcheck --profile examples/profiles/gopls.toml -- ~/go/bin/gopls serve   # another binary
```

## Adding your first profile

The [JSON profile](vscode-json-language-server.toml) is a small one to copy. It has the three
parts every catalogue profile needs: how to start the server, a tiny project for it to open, and
the document K1 asks about. See the [profile reference](../../docs/profiles.md#field-reference)
for all supported fields.

1. **Choose the stdio command.** `[server].command` is the command that makes the server speak
   LSP over stdin and stdout, as an array with one argument per string. Check the server's own
   documentation for its stdio mode: some servers need a flag or subcommand, as in
   `command = ["vscode-json-language-server", "--stdio"]`, and some speak stdio with no argument
   at all. A bare program name is looked up on `PATH`, so install the server first and make sure
   the name in the profile is the name of the installed executable.
2. **Write one self-contained workspace file.** `[workspace.files]` writes its entries into a
   fresh temporary workspace before the server starts, so the example needs no fixture directory
   and no network. Keep it to the smallest valid file the server understands on its own. The JSON
   profile writes a single `data.json` holding one object with two keys.
3. **Point `[document]` at that file.** `path` must name a file the workspace provides, spelled
   exactly as in `[workspace.files]`, and `language_id` is the LSP language ID the server expects
   in `didOpen` for it (`"json"` here). It usually matches the file type, but it is the server's
   ID, not the file extension, so check what the server advertises for the language.
4. **Pick positions on identifiers.** `positions` holds up to five `"LINE:COLUMN"` strings, both
   counted from 1, with the column counted in characters. Aim at a name the server knows, not at
   punctuation or whitespace. In `data.json`, line 2 is `  "name": "hello",`: two spaces and the
   opening quote take columns 1 to 3, so `name` starts at `"2:4"`. The same counting gives
   `"3:4"` for `greeting` and `"3:18"` for the nested `text` key on line 3.
5. **Check it with K1.** With the server installed, run only the capability check:

   ```sh
   lspcheck --profile examples/profiles/vscode-json-language-server.toml --only K1
   ```

   K1 opens the `[document]` file and probes a subset of the methods the server advertises, at
   your positions, without judging what the results contain. Read the `K1` line in the report: the
   verdict says whether every probed method was handled, and the detail after it names anything
   that was not, such as a request answered with MethodNotFound, one left unanswered, or error
   codes from a server still loading its workspace. A MethodNotFound result can indicate a server
   bug, so do not assume it points to the profile; check the document, language ID and positions,
   and the server's own behaviour, before deciding which side is at fault. For the JSON profile the detail reads
   like `10 request(s) for 8 advertised method(s) were answered, none with MethodNotFound`; the
   counts vary with the server version, so it is the verdict and the absence of MethodNotFound
   that tell you the profile exercises the server.

Add the `.toml` file and a row to the table above. Insert the profile name without its extension
in alphabetical order in [`PROFILES`](../../src/bundled_profiles.rs).
Run `cargo test --locked --bin lspcheck bundled_profiles` to check that the binary includes every example.
Adding a server to the [stock-server matrix](../../ci/stock-servers/README.md) is a separate,
optional change. The matrix runs a subset of profiles against pinned server releases.

The 12 profiles the stock-server matrix runs also have a `[mutation]` section for the experimental
[seeded source mutation](../../docs/source-mutations.md) scenario, which is used only with `--mutate` and changes
nothing otherwise. Each spells out a lexicon for its language (comments, strings and their escapes, keywords and a few
malformed fragments) and keeps the default operators. Where the server's recovery probes answer from the text alone,
`[mutation.recovery]` states `expect = "baseline"`; elsewhere a comment says why it doesn't.
[docs/mutation-stock-servers.md](../../docs/mutation-stock-servers.md) records how they behaved.

```sh
lspcheck --profile examples/profiles/zls.toml --mutate --mutation-seed 20261115 --mutation-cases 10
```

They give generous timeouts, since a server may index the project before it answers. A server still loading its
workspace may answer with empty results or errors other than MethodNotFound; K1 accepts those and lists the error
codes in its detail. The [stock-server CI matrix](../../ci/stock-servers/README.md) documents which profiles it runs.
